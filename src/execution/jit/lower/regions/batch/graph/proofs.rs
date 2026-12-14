/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Per-iteration facts for the acyclic part of a loop. The set at a join
//! contains only addresses with an available value on every incoming edge.
//! Cranelift merges the actual payload bits with block parameters.
use super::*;
use flow::{Flow, Id};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Projection {
    Field(u32),
    Element(Id),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Address {
    owner: Id,
    kind: u32,
    projection: Projection,
}

impl Address {
    fn disjoint(self, other: Self, f: &Flow) -> bool {
        // Receiver identities that differ in SSA may still alias at run time.
        // Field descriptors can also denote the same physical field.
        match (self.projection, other.projection) {
            (Projection::Element(a), Projection::Element(b)) => f.range(a).disjoint(f.range(b)),
            (Projection::Field(_), Projection::Field(_)) => false,
            _ => true,
        }
    }
}

#[derive(Clone, Default)]
struct Incoming {
    slots: BTreeMap<u32, Id>,
    available: BTreeSet<Address>,
}

#[derive(Default)]
pub(in super::super) struct Proofs {
    header: Option<usize>,
    incoming: BTreeMap<usize, Incoming>,
    available: BTreeSet<Address>,
    pub(super) accesses: BTreeMap<usize, (Address, bool)>,
    pub(super) divisors: BTreeMap<usize, i32>,
}

impl Proofs {
    pub(in super::super) fn enter(&mut self, f: &mut Flow, id: usize) -> Option<()> {
        if self.header.is_none() {
            self.header = Some(id);
        } else {
            let input = self.incoming.remove(&id)?;
            f.slots = input.slots;
            self.available = input.available;
        }
        Some(())
    }

    pub(in super::super) fn leave(&mut self, f: &mut Flow, term: Operation) -> Option<()> {
        let outgoing = f.slots.clone();
        for target in successors(term)? {
            f.slots = outgoing.clone();
            let mut available = self.available.clone();
            if let Some(prior) = self.incoming.get(&target) {
                f.join(&prior.slots)?;
                available.retain(|key| prior.available.contains(key));
            }
            self.incoming.insert(
                target,
                Incoming {
                    slots: std::mem::take(&mut f.slots),
                    available,
                },
            );
        }
        Some(())
    }

    pub(in super::super) fn finish(&mut self, f: &mut Flow) -> Option<()> {
        // Backedge identities are only used to verify recurrences. No heap
        // value is assumed available at the start of the next iteration.
        f.slots = self.incoming.remove(&self.header?)?.slots;
        Some(())
    }

    pub(in super::super) fn access(
        &mut self,
        f: &Flow,
        pc: usize,
        op: Operation,
        owner: Id,
        index: Option<Id>,
    ) {
        if op.opcode == ARRAY_LENGTH {
            return;
        }
        let key = Address {
            owner,
            kind: heap_kind(op.opcode).unwrap(),
            projection: index.map_or(Projection::Field(op.rhs), Projection::Element),
        };
        if matches!(op.opcode,209..=212 | 225..=228) {
            self.available.retain(|prior| key.disjoint(*prior, f));
        }
        let reuse = !self.available.insert(key);
        self.accesses.insert(pc, (key, reuse));
    }

    pub(in super::super) fn divide(
        &mut self,
        pc: usize,
        op: Operation,
        f: &mut Flow,
    ) -> Option<()> {
        let rhs = f.operand(op.rhs)?;
        let k = f.range(rhs).constant()?;
        if k == 0 || (k == -1 && matches!(op.opcode, 13 | 17)) {
            return None;
        }
        self.divisors.insert(pc, k);
        Some(())
    }

    pub(super) fn variables(
        &self,
        b: &mut FunctionBuilder<'_>,
    ) -> BTreeMap<Address, cranelift_frontend::Variable> {
        let mut variables = BTreeMap::new();
        for &(key, reuse) in self.accesses.values() {
            if reuse {
                variables.entry(key).or_insert_with(|| {
                    b.declare_var(if matches!(key.kind, 2 | 4) {
                        types::I64
                    } else {
                        types::I32
                    })
                });
            }
        }
        variables
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn op(opcode: u32, dst: u32, lhs: u32, rhs: u32) -> Operation {
        Operation {
            opcode,
            dst,
            lhs,
            rhs,
        }
    }

    #[test]
    fn joining_a_mask_and_a_constant_keeps_their_union_but_not_the_divisor() {
        let mut f = Flow::default();
        let mut p = Proofs::default();
        p.enter(&mut f, 0).unwrap();
        f.step(op(IMMEDIATE32, 8, 15, 0)).unwrap();
        p.leave(&mut f, op(BRANCH, 4, 1, 2)).unwrap();
        p.enter(&mut f, 1).unwrap();
        f.step(op(121, 12, 0, 8)).unwrap();
        p.leave(&mut f, op(JUMP, 3, 0, 0)).unwrap();
        p.enter(&mut f, 2).unwrap();
        f.step(op(IMMEDIATE32, 12, 33, 0)).unwrap();
        p.leave(&mut f, op(JUMP, 3, 0, 0)).unwrap();
        p.enter(&mut f, 3).unwrap();
        let value = f.range(f.slots[&12]);
        assert_eq!(value.nonnegative_max(), Some(33));
        assert_eq!(value.constant(), None);
        assert!(p.divide(9, op(17, 16, 0, 12), &mut f).is_none());
        assert!(p.divide(10, op(17, 16, 0, 8), &mut f).is_some());
        // A definition on just one edge cannot overwrite the other edge's input.
        let mut old = Flow::default();
        let before = old.operand(0).unwrap();
        old.step(op(IMMEDIATE32, 0, 9, 0)).unwrap();
        old.join(&BTreeMap::new()).unwrap();
        assert_ne!(before, old.slots[&0]);
        assert!(old.range(old.slots[&0]).constant().is_none());
    }

    #[test]
    fn unknown_zero_and_overflowing_divisors_require_precise_execution() {
        let mut f = Flow::default();
        for code in [13, 17, 105, 109] {
            let div = op(code, 4, 0, 8);
            let mut proof = Proofs::default();
            f.forget(8);
            assert!(proof.divide(0, div, &mut f).is_none());
            f.step(op(IMMEDIATE32, 8, 0, 0)).unwrap();
            assert!(proof.divide(0, div, &mut f).is_none());
            f.step(op(IMMEDIATE32, 8, u32::MAX, 0)).unwrap();
            assert_eq!(proof.divide(0, div, &mut f).is_some(), code >= 105);
        }
    }

    #[test]
    fn forwarding_requires_a_definition_on_every_edge_and_respects_possible_aliases() {
        for (alias, offset, first, expected) in [
            (false, 0, true, true),
            (true, 0, true, false),
            (true, 1, true, true),
            (false, 0, false, false),
        ] {
            let mut f = Flow::default();
            let mut p = Proofs::default();
            p.enter(&mut f, 0).unwrap();
            let a = f.operand(0).unwrap();
            let b = f.operand(4).unwrap();
            let zero = f.step(op(IMMEDIATE32, 8, 0, 0)).unwrap();
            let other = f.step(op(IMMEDIATE32, 12, offset, 0)).unwrap();
            if first {
                p.access(&f, 0, op(ARRAY_STORE + 1, 16, 0, 8), a, Some(zero));
            }
            p.leave(&mut f, op(BRANCH, 20, 1, 2)).unwrap();
            p.enter(&mut f, 1).unwrap();
            p.access(
                &f,
                2,
                op(ARRAY_STORE + 1, 24, if alias { 4 } else { 0 }, 12),
                if alias { b } else { a },
                Some(other),
            );
            p.leave(&mut f, op(JUMP, 2, 0, 0)).unwrap();
            p.enter(&mut f, 2).unwrap();
            p.access(&f, 4, op(ARRAY_LOAD + 1, 28, 0, 8), a, Some(zero));
            assert_eq!(p.accesses[&4].1, expected);
        }
    }
}
