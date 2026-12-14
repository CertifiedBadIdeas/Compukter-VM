/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! If-convert small acyclic callees. Only pure, non-trapping operations
//! may execute speculatively. Edge predicates select both values and costs.
use super::*;
use std::collections::BTreeMap;

// The two outgoing predicates of a branch partition its input. Matching
// SSA indices proves both the condition and the enclosing path agree.
fn partition(f: &Flow, a: Id, b: Id) -> Option<Id> {
    let (Expr::Select(x, l, r), Expr::Select(y, s, t)) = (f.nodes[a], f.nodes[b]) else {
        return None;
    };
    if x != y || l != t || r != s {
        return None;
    }
    if f.range(l).constant() == Some(0) {
        Some(r)
    } else if f.range(r).constant() == Some(0) {
        Some(l)
    } else {
        None
    }
}

struct Edge {
    taken: Id,
    slots: BTreeMap<u32, Id>,
}

impl Edge {
    fn merge(&mut self, f: &mut Flow, taken: Id) {
        // A missing binding cannot supply a value on every incoming edge.
        self.slots.retain(|offset, id| {
            let Some(other) = f.slots.get(offset).copied() else {
                return false;
            };
            *id = f.select(taken, other, *id);
            true
        });
        self.taken = partition(f, self.taken, taken).unwrap_or_else(|| {
            let one = f.constant(1);
            f.select(taken, one, self.taken)
        });
    }
}

fn order<'a>(
    call: &'a inline::Call,
    id: usize,
    seen: &mut Vec<usize>,
    post: &mut Vec<&'a RegionBlock>,
) -> Option<()> {
    if seen.contains(&id) {
        return post.iter().any(|b| b.id == id).then_some(());
    }
    let block = call.body.region.iter().find(|r| r.id == id)?;
    seen.push(id);
    let pc = block.end - 1;
    let op = call.body.ops[pc];
    match op.opcode {
        JUMP => order(call, op.dst as usize, seen, post)?,
        BRANCH => {
            order(call, op.lhs as usize, seen, post)?;
            order(call, op.rhs as usize, seen, post)?;
        }
        _ if call.returns.iter().any(|(at, _)| *at == pc) => {}
        _ => return None,
    }
    post.push(block);
    Some(())
}

impl Arm {
    pub(super) fn account_path(&mut self, mut path: Id, cost: Cost) {
        // Equal charges on complementary paths are paid once on their
        // parent. This also removes the predicate at an unconditional join.
        while self.flow.range(path).constant() != Some(1) {
            let pair = self
                .conditional
                .iter()
                .enumerate()
                .find_map(|(i, (other, charge))| {
                    if charge != &cost {
                        return None;
                    }
                    partition(&self.flow, path, *other).map(|parent| (i, parent))
                });
            let Some((i, parent)) = pair else {
                self.conditional.push((path, cost));
                return;
            };
            self.conditional.swap_remove(i);
            self.cost.attempts -= cost.attempts;
            self.cost.fixed -= cost.fixed;
            self.cost.blocks -= cost.blocks;
            path = parent;
        }
    }

    pub(super) fn graph(
        &mut self,
        call: &inline::Call,
        index: usize,
        parent: Option<Id>,
    ) -> Option<Option<(u32, Id)>> {
        let mut post = Vec::new();
        order(call, call.frame.block, &mut Vec::new(), &mut post)?;
        let mut incoming = BTreeMap::new();
        let taken = parent.unwrap_or_else(|| self.flow.constant(1));
        incoming.insert(
            call.frame.block,
            Edge {
                taken,
                slots: std::mem::take(&mut self.flow.slots),
            },
        );
        let mut result: Option<(u32, Id)> = None;
        for block in post.into_iter().rev() {
            let Edge { taken, slots } = incoming.remove(&block.id)?;
            self.flow.slots = slots;
            self.block(call, index, block, Some(taken))?;
            let pc = block.end - 1;
            let op = call.body.ops[pc];
            let mut push = |target: u32, predicate: Id, f: &mut Flow| {
                incoming
                    .entry(target as usize)
                    .and_modify(|edge| edge.merge(f, predicate))
                    .or_insert_with(|| Edge {
                        taken: predicate,
                        slots: f.slots.clone(),
                    });
            };
            match op.opcode {
                JUMP => push(op.dst, taken, &mut self.flow),
                BRANCH => {
                    let cond = self.flow.operand(op.dst)?;
                    if !self.flow.range(cond).boolean() {
                        return None;
                    }
                    let zero = self.flow.constant(0);
                    let yes = self.flow.select(cond, taken, zero);
                    let no = self.flow.select(cond, zero, taken);
                    push(op.lhs, yes, &mut self.flow);
                    push(op.rhs, no, &mut self.flow);
                }
                _ => {
                    let (_, ret) = call.returns.iter().find(|(at, _)| *at == pc)?;
                    if let Some((dst, id)) = self.return_value(ret)? {
                        result = Some(match result {
                            Some((prev, old)) if prev == dst => {
                                (dst, self.flow.select(taken, id, old))
                            }
                            Some(_) => return None,
                            None => (dst, id),
                        });
                    }
                }
            }
        }
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_charges_fold_across_nested_partitions_only() {
        let mut arm = Arm {
            fork: None,
            flow: Flow::default(),
            cost: Cost::default(),
            conditional: Vec::new(),
            guards: Vec::new(),
            result: None,
        };
        let f = &mut arm.flow;
        let x = f.operand(0).unwrap();
        let y = f.operand(4).unwrap();
        let one = f.constant(1);
        let zero = f.constant(0);
        let a = f.select(x, one, zero);
        let b = f.select(x, zero, one);
        let c = f.select(y, b, zero);
        let d = f.select(y, zero, b);
        assert_eq!(partition(f, a, d), None);
        let pay = |arm: &mut Arm, path, fixed| {
            arm.cost.fixed += fixed;
            arm.cost.blocks += 1;
            arm.account_path(
                path,
                Cost {
                    fixed,
                    blocks: 1,
                    attempts: 0,
                },
            );
        };
        for path in [a, c, d] {
            pay(&mut arm, path, 4);
        }
        assert!(arm.conditional.is_empty());
        assert_eq!((arm.cost.fixed, arm.cost.blocks), (4, 1));
        pay(&mut arm, a, 1);
        pay(&mut arm, b, 2);
        assert_eq!(arm.conditional.len(), 2);
    }
}
