/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Version a numeric loop with a checked preheader and a scalar fallback.
//! Only the addresses are stable across stores. Keep potentially aliasing
//! loads and stores in Guest order, including across different receiver slots.
use super::*;
use flow::{Expr, Flow, Id};

pub(super) struct Memory(Vec<Site>);

struct Site {
    pc: usize,
    receiver: u32,
    index: Option<Index>,
    ty: Type,
    store: bool,
    hoist: bool,
}

enum Index {
    Bounded { max: i32, constant: Option<i32> },
    Linear { slot: u32, offset: i64, step: i64 },
}

fn affine(f: &Flow, id: Id) -> Option<(u32, i64)> {
    match f.nodes[id] {
        Expr::Input(slot) => Some((slot, 0)),
        Expr::Binary(code @ (1 | 5), a, b) => {
            let sub = code == 5;
            match (f.nodes[a], f.nodes[b]) {
                (Expr::Input(slot), Expr::Const(n)) => {
                    let k = i64::from(n as i32);
                    Some((slot, if sub { -k } else { k }))
                }
                (Expr::Const(n), Expr::Input(slot)) if !sub => Some((slot, i64::from(n as i32))),
                _ => None,
            }
        }
        _ => None,
    }
}

impl Index {
    fn prove(f: &Flow, id: Id) -> Option<Self> {
        let range = f.range(id);
        if let Some(max) = range.nonnegative_max() {
            return Some(Self::Bounded {
                max,
                constant: range.constant(),
            });
        }
        let (slot, offset) = affine(f, id)?;
        let (next, step) = affine(f, *f.slots.get(&slot)?)?;
        (next == slot).then_some(Self::Linear { slot, offset, step })
    }
}

impl Memory {
    pub(super) fn find(
        plan: &Plan,
        body: &RegionBlock,
        test: Option<&RegionBlock>,
    ) -> Option<Self> {
        Self::analyze(plan, std::iter::once(body).chain(test), None)
    }

    // Visit each block once in topological order, with backedges cut
    // at the header. Every store contributes to loop-wide invalidation.
    pub(super) fn analyze<'p>(
        plan: &Plan,
        blocks: impl Iterator<Item = &'p RegionBlock>,
        mut graph: Option<&mut super::graph::Proofs>,
    ) -> Option<Self> {
        if !cfg!(all(target_endian = "little", target_pointer_width = "64")) {
            return None;
        }
        let mut f = Flow::default();
        let mut accesses = Vec::new();
        let mut writes_fields = false;
        let mut writes_arrays = Vec::new();
        for r in blocks {
            if let Some(proofs) = graph.as_deref_mut() {
                proofs.enter(&mut f, r.id)?;
            }
            for pc in r.start..r.end - 1 {
                let op = plan.ops[pc];
                // Flow models aligned 32-bit cells. A wider write kills both
                // halves, even when only one half participates in an address.
                let mut aligned = true;
                let mut width = 0;
                access::visit(op, &[], |a| {
                    aligned &= a.offset.is_multiple_of(4);
                    if a.write {
                        width = a.ty.bytes();
                    }
                })?;
                if !aligned {
                    return None;
                }
                match op.opcode {
                    201..=204 | 209..=212 | 217..=220 | 225..=228 | ARRAY_LENGTH => {
                        if matches!(op.opcode, 217 | 225) && plan.packed_arrays.contains(&op.lhs) {
                            return None;
                        }
                        let owner = f.operand(op.lhs)?;
                        let index = if matches!(op.opcode,217..=220 | 225..=228) {
                            Some(f.operand(op.rhs)?)
                        } else {
                            None
                        };
                        writes_fields |= matches!(op.opcode, 209..=212);
                        if matches!(op.opcode, 225..=228) {
                            writes_arrays.push(f.range(index?));
                        }
                        if let Some(proofs) = graph.as_deref_mut() {
                            proofs.access(&f, pc, op, owner, index);
                        }
                        accesses.push((pc, owner, index));
                    }
                    13 | 17 | 105 | 109 => graph.as_mut()?.divide(pc, op, &mut f)?,
                    BOOL_EQ | BOOL_NE | COPY_BOOL if graph.is_some() => {
                        let x = f.operand(op.lhs)?;
                        if !f.range(x).boolean() {
                            return None;
                        }
                        if op.opcode != COPY_BOOL {
                            let y = f.operand(op.rhs)?;
                            if !f.range(y).boolean() {
                                return None;
                            }
                        }
                        f.step(Operation {
                            opcode: super::graph::scalar_opcode(op.opcode),
                            ..op
                        })?;
                        continue;
                    }
                    code if pure_scalar(code) && flow::supported(code) => {
                        f.step(op)?;
                        continue;
                    }
                    code if pure_scalar(code)
                        || matches!(
                            code,
                            I32_TO_F32
                                | U32_TO_F32
                                | I32_TO_F64
                                | U32_TO_F64
                                | F32_TO_I32
                                | F64_TO_I32
                        ) => {}
                    _ => return None,
                }
                // Heap results may change between any two iterations.
                for part in (0..width).step_by(4) {
                    f.forget(op.dst + part);
                }
            }
            if let Some(proofs) = graph.as_deref_mut() {
                let term = plan.ops[r.end - 1];
                if term.opcode == BRANCH
                    && !f
                        .slots
                        .get(&term.dst)
                        .is_some_and(|&id| f.range(id).boolean())
                {
                    // Non-integer comparisons also produce a canonical Bool.
                    if r.end - r.start < 2 {
                        return None;
                    }
                    let cmp = plan.ops[r.end - 2];
                    if !(29..=74).contains(&cmp.opcode) || cmp.dst != term.dst {
                        return None;
                    }
                }
                proofs.leave(&mut f, term)?;
            }
        }
        if let Some(proofs) = graph {
            proofs.finish(&mut f)?;
        } else if accesses.is_empty() {
            return None;
        }
        let mut sites = Vec::new();
        for (pc, owner, subscript) in accesses {
            let Expr::Input(receiver) = f.nodes[owner] else {
                return None;
            };
            if f.operand(receiver)? != owner {
                return None;
            }
            let op = plan.ops[pc];
            let index = match subscript {
                Some(id) => Some(Index::prove(&f, id)?),
                None => None,
            };
            let ty = match heap_kind(op.opcode)? {
                1 | 3 => types::I32,
                2 | 4 => types::I64,
                _ => return None,
            };
            // Different references may still alias. Only disjoint element
            // ranges or a different storage domain prove a load invariant.
            let hoist = match subscript {
                None => !writes_fields && op.opcode != ARRAY_LENGTH,
                Some(id) => {
                    let range = f.range(id);
                    range.constant().is_some()
                        && writes_arrays.iter().all(|other| other.disjoint(range))
                }
            };
            sites.push(Site {
                pc,
                receiver,
                index,
                ty,
                store: matches!(op.opcode,209..=212 | 225..=228),
                hoist,
            });
        }
        Some(Self(sites))
    }

    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    pub(super) fn prepare(
        &self,
        b: &mut FunctionBuilder<'_>,
        emitter: &mut Emitter<'_>,
    ) -> (Vec<reads::Span>, Value) {
        let mut spans = Vec::new();
        let mut valid = b.ins().iconst(types::I8, 1);
        for site in &self.0 {
            let receiver = emitter.operands().read(b, types::I32, site.receiver);
            let span = reads::Span::prepare(b, emitter, site.pc, receiver);
            valid = b.ins().band(valid, span.valid);
            if let Some(Index::Bounded { max, .. }) = site.index {
                let inside =
                    b.ins()
                        .icmp_imm_s(IntCC::UnsignedGreaterThan, span.length, i64::from(max));
                valid = b.ins().band(valid, inside);
            }
            spans.push(span);
        }
        (spans, valid)
    }

    // Only called on the successful edge. Never dereference a cold slot.
    pub(super) fn hoist(
        &self,
        b: &mut FunctionBuilder<'_>,
        spans: &[reads::Span],
    ) -> Vec<Option<Value>> {
        self.0
            .iter()
            .zip(spans)
            .map(|(site, span)| {
                if !site.hoist {
                    return None;
                }
                let mut addr = span.data;
                if let Some(Index::Bounded {
                    constant: Some(i), ..
                }) = site.index
                {
                    addr = b
                        .ins()
                        .iadd_imm_s(addr, i64::from(i) * i64::from(site.ty.bytes()));
                }
                Some(load(b, addr, site.ty, 0))
            })
            .collect()
    }

    pub(super) fn guard(
        &self,
        b: &mut FunctionBuilder<'_>,
        frame: slots::Operands<'_>,
        spans: &[reads::Span],
        slow: Block,
    ) {
        for (site, span) in self.0.iter().zip(spans) {
            let Some(Index::Linear { slot, offset, step }) = site.index else {
                continue;
            };
            // All intermediate subscripts lie between the endpoints. Widen
            // first so wrapping arithmetic cannot make a bad window fit.
            let i = frame.read(b, types::I32, slot);
            let wide = b.ins().sextend(types::I64, i);
            let delta = step * (BATCH - 1);
            let lo = b.ins().iadd_imm_s(wide, offset + delta.min(0));
            let hi = b.ins().iadd_imm_s(wide, offset + delta.max(0));
            let bound = b.ins().sextend(types::I64, span.length);
            let positive = b.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, lo, 0);
            let inside = b.ins().icmp(IntCC::SignedLessThan, hi, bound);
            let ok = b.ins().band(positive, inside);
            let next = b.create_block();
            b.ins().brif(ok, next, &[], slow, &[]);
            b.switch_to_block(next);
        }
    }

    pub(super) fn emit(
        &self,
        b: &mut FunctionBuilder<'_>,
        frame: slots::Operands<'_>,
        pc: usize,
        op: Operation,
        spans: &[reads::Span],
        invariants: &[Option<Value>],
    ) -> Value {
        let n = self.0.iter().position(|site| site.pc == pc).unwrap();
        let site = &self.0[n];
        let span = &spans[n];
        if op.opcode == ARRAY_LENGTH {
            frame.write(b, op.dst, span.length);
            span.length
        } else if let Some(value) = invariants[n] {
            frame.write(b, op.dst, value);
            value
        } else {
            let mut addr = span.data;
            if site.index.is_some() {
                let i = frame.read(b, types::I32, op.rhs);
                let wide = b.ins().uextend(types::I64, i);
                let offset = b.ins().imul_imm_s(wide, i64::from(site.ty.bytes()));
                addr = b.ins().iadd(addr, offset);
            }
            if site.store {
                let value = frame.read(b, site.ty, op.dst);
                store(b, addr, 0, value);
                value
            } else {
                let value = load(b, addr, site.ty, 0);
                frame.write(b, op.dst, value);
                value
            }
        }
    }
}

#[test]
#[cfg(all(target_endian = "little", target_pointer_width = "64"))]
fn a_heap_write_requires_disjoint_indices_and_intact_receiver_bits() {
    let op = |opcode, dst, lhs, rhs| Operation {
        opcode,
        dst,
        lhs,
        rhs,
    };
    let mut plan = Plan {
        ops: vec![
            op(IMMEDIATE32, 16, 15, 0),
            op(121, 20, 12, 16),
            op(ARRAY_STORE + 1, 24, 0, 20),
            op(IMMEDIATE32, 28, 16, 0),
            op(ARRAY_LOAD + 1, 32, 4, 28),
            op(JUMP, 0, 0, 0),
        ],
        ..Plan::default()
    };
    let block = RegionBlock {
        id: 0,
        first_instruction: 0,
        start: 0,
        end: plan.ops.len(),
        cost: 1,
    };
    let proof = |p: &Plan| Memory::find(p, &block, None).map(|m| m.0[1].hoist);
    assert_eq!(proof(&plan), Some(true));
    plan.ops[3].lhs = 15;
    assert_eq!(proof(&plan), Some(false));
    plan.packed_arrays.push(4);
    assert_eq!(proof(&plan), None);
    plan.packed_arrays.clear();
    // A wide write overlaps the next iteration's receiver at offset 4.
    plan.ops.insert(5, op(COPY64, 0, 32, 0));
    let block = RegionBlock {
        end: plan.ops.len(),
        ..block
    };
    assert!(Memory::find(&plan, &block, None).is_none());
}
