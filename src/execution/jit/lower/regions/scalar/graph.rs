/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! If-convert small acyclic callees. Only pure, non-trapping operations
//! may execute speculatively. Edge predicates select both values and costs.
use super::*;
use std::collections::BTreeMap;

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
        let one = f.constant(1);
        self.taken = f.select(taken, one, self.taken);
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
