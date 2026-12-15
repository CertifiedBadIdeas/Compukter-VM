/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Facts from successful operations on a single native path.
use super::*;
use std::collections::BTreeSet;

#[derive(Clone, Default)]
struct State {
    flow: Flow,
    non_null: BTreeSet<Id>,
    casts: BTreeSet<(Id, u32)>,
    bounds: BTreeSet<(Id, Id)>,
    // The last full-width scalar field store, until a possible alias writes.
    stored: Option<(Id, u32, u32, Id)>,
}

impl State {
    fn branch(&mut self, offset: u32, yes: bool) {
        let Some(&cond) = self.flow.slots.get(&offset) else {
            return;
        };
        match self.flow.nodes[cond] {
            Expr::Read(IS_TYPE, owner, ty) if yes => {
                self.casts.insert((owner, ty as u32));
                self.non_null.insert(owner);
            }
            Expr::Binary(code, a, b) => {
                // Ref equality and Int equality compare identical 32-bit bits.
                if (code == 29 && !yes) || (code == 33 && yes) {
                    for (x, y) in [(a, b), (b, a)] {
                        if self.flow.range(x).constant() == Some(0) {
                            self.non_null.insert(y);
                        }
                    }
                }
                let strict = match (code, yes) {
                    (37, true) | (49, false) => Some((a, b)),
                    (45, true) | (41, false) => Some((b, a)),
                    _ => None,
                };
                if let Some((index, bound)) = strict {
                    if let Expr::Read(ARRAY_LENGTH, owner, _) = self.flow.nodes[bound] {
                        if self.flow.range(index).nonnegative_max().is_some() {
                            self.bounds.insert((owner, index));
                        }
                    }
                }
            }
            _ => {}
        }
        self.flow.assume(cond, yes);
    }

    fn step(
        &mut self,
        op: &mut Operation,
        pc: usize,
        checked: &mut Vec<usize>,
        layouts: &memo::Layouts,
    ) -> Option<()> {
        let code = op.opcode;
        let kind = code & 0xffff;
        if !op.dst.is_multiple_of(4) {
            return None;
        }
        if heap_kind(code).is_none() {
            if matches!(code, 29 | 33) {
                let a = self.flow.operand(op.lhs)?;
                let b = self.flow.operand(op.rhs)?;
                if [(a, b), (b, a)].into_iter().any(|(x, y)| {
                    self.non_null.contains(&x) && self.flow.range(y).constant() == Some(0)
                }) {
                    *op = Operation {
                        opcode: IMMEDIATE32,
                        dst: op.dst,
                        lhs: u32::from(code == 33),
                        rhs: 0,
                    };
                }
            }
            return self.flow.step(*op).map(|_| ());
        }
        let owner = self.flow.operand(op.lhs)?;
        if matches!(kind, 217..=231) {
            let index = self.flow.operand(op.rhs)?;
            // Writes may invalidate contents, but cannot resize an array.
            if !self.bounds.insert((owner, index)) {
                checked.push(pc);
            }
        }
        if matches!(kind, 209..=215 | 225..=231) {
            self.flow.invalidate(*op, layouts);
            self.non_null.insert(owner);
            if kind < ARRAY_LOAD {
                self.stored = match kind {
                    209 | 211 => Some((
                        owner,
                        op.rhs,
                        kind - FIELD_SET + FIELD_GET,
                        self.flow.operand(op.dst)?,
                    )),
                    _ => None,
                };
            }
            return Some(());
        }
        if matches!(kind, CAST | CAST_NONNULL) {
            let strict = kind == CAST_NONNULL;
            if self.casts.contains(&(owner, op.rhs)) && (!strict || self.non_null.contains(&owner))
            {
                op.opcode = COPY32;
                op.rhs = 0;
            } else {
                self.casts.insert((owner, op.rhs));
                if strict {
                    self.non_null.insert(owner);
                }
            }
            self.flow.slots.insert(op.dst, owner);
            return Some(());
        }
        let id = if kind == IS_TYPE {
            if self.casts.contains(&(owner, op.rhs)) && self.non_null.contains(&owner) {
                *op = Operation {
                    opcode: IMMEDIATE32,
                    dst: op.dst,
                    lhs: 1,
                    rhs: 0,
                };
                self.flow.step(*op)?;
                return Some(());
            }
            let id = self
                .flow
                .intern(Expr::Read(IS_TYPE, owner, op.rhs as usize));
            self.flow.slots.insert(op.dst, id);
            id
        } else {
            self.non_null.insert(owner);
            if let Some((receiver, field, load, value)) = self.stored {
                if (receiver, field, load) == (owner, op.rhs, code) && self.copy_live(op, value) {
                    self.flow.slots.insert(op.dst, value);
                    return Some(());
                }
            }
            self.flow.step(*op)?
        };
        if code & NON_NULL != 0 && kind == ARRAY_LOAD + 7 {
            self.non_null.insert(id);
        }
        self.copy_live(op, id);
        Some(())
    }

    fn copy_live(&self, op: &mut Operation, id: Id) -> bool {
        let Some((&src, _)) = self
            .flow
            .slots
            .iter()
            .find(|&(o, v)| *o != op.dst && *v == id)
        else {
            return false;
        };
        *op = Operation {
            opcode: COPY32,
            dst: op.dst,
            lhs: src,
            rhs: 0,
        };
        true
    }
}

pub(in super::super) fn reuse_reads(plan: &mut Plan) {
    let layouts = std::mem::take(&mut plan.layouts);
    analyze(plan, &layouts);
    plan.layouts = layouts;
}

fn analyze(plan: &mut Plan, layouts: &memo::Layouts) {
    for call in &mut plan.calls {
        analyze(&mut call.body, layouts);
        for variant in &mut call.alternatives {
            analyze(&mut variant.body, layouts);
        }
    }
    if !plan.has_heap || plan.region.is_empty() {
        return;
    }
    // A native invocation always starts with an empty proof at region[0].
    // Only single-predecessor forward edges inherit the successful prefix.
    let edges = plan.successors();
    let mut predecessors = vec![0; edges.len()];
    for &next in edges.iter().flatten().flatten() {
        predecessors[next] += 1;
    }
    let mut incoming = vec![None; edges.len()];
    for (i, block) in plan.region.iter().enumerate() {
        let mut state: State = incoming[i].take().unwrap_or_default();
        for pc in block.start..block.end {
            let op = &mut plan.ops[pc];
            if matches!(op.opcode, JUMP | BRANCH) {
                break;
            }
            if heap_kind(op.opcode).is_some()
                && state
                    .flow
                    .slots
                    .get(&op.lhs)
                    .is_some_and(|id| state.non_null.contains(id))
            {
                plan.non_null_receivers.push(pc);
            }
            // Includes calls, wide and unaligned writes and unknown effects.
            if state
                .step(op, pc, &mut plan.checked_indices, layouts)
                .is_none()
            {
                state = State::default();
            }
        }
        let last = plan.ops[block.end - 1];
        for (arm, &next) in edges[i].iter().enumerate() {
            if let Some(next) = next.filter(|&n| n > i && predecessors[n] == 1) {
                let mut out = state.clone();
                if last.opcode == BRANCH {
                    out.branch(last.dst, arm == 0);
                }
                incoming[next] = Some(out);
            }
        }
    }
    if !layouts.is_empty() {
        field_sources(plan, layouts, &edges);
    }
}

// Map each live (frame slot, declaring type) to a dominating checked
// access. Unlike scalar values, payload offsets survive aliased stores.
fn field_sources(plan: &mut Plan, layouts: &memo::Layouts, edges: &[Vec<Option<usize>>]) {
    type Sources = BTreeMap<(u32, u32), usize>;
    let mut incoming: Vec<Option<Sources>> = vec![None; edges.len()];
    let mut reset = vec![false; edges.len()];
    for (i, targets) in edges.iter().enumerate() {
        for &next in targets.iter().flatten() {
            reset[next] |= next <= i;
        }
    }
    // A batched loop can jump straight to its exit without executing
    // individual field sites in the normal body.
    let local = plan.has_batch();
    for (i, block) in plan.region.iter().enumerate() {
        let mut live = incoming[i].take().unwrap_or_default();
        for pc in block.start..block.end {
            let op = plan.ops[pc];
            if op.opcode == NOP {
                // Inlined calls may replace a receiver in their caller.
                live.clear();
                continue;
            }
            // The checked cast can supply a span for fields of its target.
            // Copies below propagate the proof to the destination as well.
            if matches!(op.opcode, CAST | CAST_NONNULL)
                && memo::shared_cast_bytes(layouts, op.rhs).is_some()
            {
                live.entry((op.lhs, op.rhs)).or_insert(pc);
            }
            if let Some(ty) = memo::declaring_type(layouts, op) {
                let source = *live.entry((op.lhs, ty)).or_insert(pc);
                // Reference stores always require a separate assignment proof.
                if pc != source && op.opcode != FIELD_SET + 7 {
                    plan.field_sources.insert(pc, source);
                    plan.field_sources.insert(source, source);
                }
            }
            let copy = matches!(op.opcode, COPY32 | 25 | CAST | CAST_NONNULL).then(|| {
                live.iter()
                    .filter_map(|(&(slot, ty), &src)| {
                        (slot == op.lhs).then_some(((op.dst, ty), src))
                    })
                    .collect::<Vec<_>>()
            });
            if access::visit(op, &plan.copies, |a| {
                if a.write {
                    live.retain(|&(slot, _), _| {
                        slot.saturating_add(4) <= a.offset
                            || a.offset.saturating_add(a.ty.bytes()) <= slot
                    });
                }
            })
            .is_none()
            {
                live.clear();
            } else if let Some(copy) = copy {
                live.extend(copy);
            }
        }
        if local {
            continue;
        }
        for &next in edges[i].iter().flatten() {
            if reset[next] {
                continue;
            }
            if let Some(other) = &mut incoming[next] {
                // A join only keeps a proof that reaches it unchanged on every arm.
                other.retain(|key, src| live.get(key) == Some(src));
            } else {
                incoming[next] = Some(live.clone());
            }
        }
    }
}
