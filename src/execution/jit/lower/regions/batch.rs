/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Rotate a loop so the only branch is at the end of a complete iteration.
//! Its initial condition, paid entries and interrupted tails keep the normal path.
use super::*;
mod counted;
mod floats;
mod fold;
mod graph;
pub(super) use graph::Graph;
mod memory;
mod packed;

// Small groups also fit short grants. Each rotation covers at most two
// complete blocks, so even the maximum combined u32 costs fit in an i64.
pub(super) const BATCH: i64 = 8;
const MAX_BODY: usize = 32;

pub(super) struct Cycle<'a> {
    body: &'a RegionBlock,
    fold: Option<fold::Fold>,
    memory: Option<memory::Memory>,
    test: Option<&'a RegionBlock>,
    // Condition register, repeat polarity and the exit block.
    branch: Option<(u32, bool, usize)>,
}

impl<'a> Cycle<'a> {
    pub(super) fn find(plan: &'a Plan, body: &'a RegionBlock) -> Option<Self> {
        if body.first_instruction != 0 {
            return None;
        }
        let last = plan.ops[body.end - 1];
        let test = match last.opcode {
            JUMP if last.dst as usize != body.id => Some(
                plan.region
                    .iter()
                    .find(|r| r.id == last.dst as usize && r.first_instruction == 0)?,
            ),
            JUMP | BRANCH => None,
            _ => return None,
        };
        let fold = test.and_then(|t| fold::Fold::find(plan, body, t));
        let mut size = 0;
        let mut scalar = true;
        for r in std::iter::once(body).chain(test) {
            size += r.end - r.start;
            // An inlined call is represented by a NOP in the parent plan.
            if size > MAX_BODY || plan.calls.iter().any(|c| (r.start..r.end).contains(&c.pc)) {
                return None;
            }
            scalar &= plan.ops[r.start..r.end - 1]
                .iter()
                .all(|op| pure_scalar(op.opcode));
        }
        let memory = if !scalar && fold.is_none() {
            Some(memory::Memory::find(plan, body, test)?)
        } else {
            None
        };
        let tail = test.unwrap_or(body);
        let op = plan.ops[tail.end - 1];
        let branch = match op.opcode {
            JUMP if test.is_none() => None,
            BRANCH if tail.end - tail.start >= 2 => {
                // A direct comparison or a proven Boolean value (including
                // copies) permits eliding the ordinary invalid-Bool trap.
                let cmp = plan.ops[tail.end - 2];
                if !(29..=74).contains(&cmp.opcode) || cmp.dst != op.dst {
                    let mut values = flow::Flow::default();
                    for &step in &plan.ops[tail.start..tail.end - 1] {
                        values.step(step)?;
                    }
                    if !values.range(*values.slots.get(&op.dst)?).boolean() {
                        return None;
                    }
                }
                let yes = op.lhs as usize;
                let no = op.rhs as usize;
                if yes == no || (yes != body.id && no != body.id) {
                    return None;
                }
                Some((
                    op.dst,
                    yes == body.id,
                    if yes == body.id { no } else { yes },
                ))
            }
            _ => return None,
        };
        Some(Self {
            body,
            test,
            branch,
            fold,
            memory,
        })
    }

    /// The original block is still unpaid. Check all four limits before
    /// touching any Guest state. On failure continue with exact block checks.
    pub(super) fn emit(
        self,
        b: &mut FunctionBuilder<'_>,
        emitter: &mut Emitter<'_>,
        control: Control,
        exit: &mut Exit,
        targets: &[(usize, Block)],
        outside: &mut Vec<(Block, Exit)>,
    ) {
        let slots = self
            .memory
            .as_ref()
            .map_or(usize::from(self.fold.is_some()), memory::Memory::len);
        if *emitter.next_slot + slots > reads::SLOTS
            || (self.memory.is_some()
                && (emitter.memo.is_some_and(|m| m.caches_values()) || emitter.values.is_some()))
        {
            return;
        }
        let pending = floats::Pending::analyze(&self, emitter);
        let packed = pending
            .as_ref()
            .and_then(|_| packed::Packed::start(&self, b, emitter));
        // Initial entry may contain raw NaN payloads. Only a backedge from
        // a completed group owes normalization on the path to exact checks.
        let dirty = pending.as_ref().map(|_| {
            let header = b.create_block();
            for _ in exit.counts {
                b.append_block_param(header, types::I64);
            }
            let flag = b.declare_var(types::I8);
            let clean = b.ins().iconst(types::I8, 0);
            b.def_var(flag, clean);
            b.ins().jump(header, &arguments(exit.counts));
            b.switch_to_block(header);
            exit.counts = std::array::from_fn(|i| b.block_params(header)[i]);
            flag
        });
        let mut spans = Vec::new();
        let mut invariants = Vec::new();
        let resume = if slots != 0 {
            let valid = if let Some(memory) = &self.memory {
                let (prepared, valid) = memory.prepare(b, emitter);
                spans = prepared;
                valid
            } else {
                let fold = self.fold.as_ref().unwrap();
                let receiver = load(b, emitter.base, types::I32, fold.receiver);
                spans.push(reads::Span::prepare(b, emitter, fold.pc, receiver));
                spans[0].valid
            };
            let ready = b.create_block();
            let header = b.create_block();
            let resume = b.create_block();
            for _ in exit.counts {
                b.append_block_param(header, types::I64);
                b.append_block_param(resume, types::I64);
            }
            b.ins()
                .brif(valid, ready, &[], resume, &arguments(exit.counts));
            b.switch_to_block(ready);
            if let Some(memory) = &self.memory {
                invariants = memory.hoist(b, &spans);
            }
            b.ins().jump(header, &arguments(exit.counts));
            b.switch_to_block(header);
            exit.counts = std::array::from_fn(|i| b.block_params(header)[i]);
            Some(resume)
        } else {
            None
        };
        let entry = b.current_block().unwrap();
        let slow = b.create_block();
        let (ops, cost, blocks) = guard_budget(
            b,
            control.safe_limit,
            exit.counts,
            std::iter::once(self.body).chain(self.test),
            slow,
        );
        let [attempts, remaining, fixed, entered] = exit.counts;
        if let Some(memory) = &self.memory {
            memory.guard(b, emitter.base, &spans, slow);
        }
        let (repeat, done, stride) = if let Some(fold) = &self.fold {
            fold.emit(b, emitter, &spans[0], slow);
            (None, b.ins().iconst(types::I64, BATCH), BATCH)
        } else if let Some((index, bound)) = counted::induction(&self, emitter, packed.as_ref()) {
            // The first BATCH-1 comparisons must all continue. Widen before
            // comparing so a signed bound near MIN cannot wrap. Equality
            // permits the final test to leave via its normal edge.
            let i = slots::read(b, emitter.base, emitter.values.as_ref(), types::I32, index);
            let wide = b.ins().sextend(types::I64, i);
            let short =
                b.ins()
                    .icmp_imm_s(IntCC::SignedGreaterThan, wide, i64::from(bound) - BATCH);
            let next = b.create_block();
            b.ins().brif(short, slow, &[], next, &[]);
            b.switch_to_block(next);
            (None, b.ins().iconst(types::I64, BATCH), BATCH)
        } else {
            let repeat = b.create_block();
            b.append_block_param(repeat, types::I64);
            let zero = b.ins().iconst(types::I64, 0);
            b.ins().jump(repeat, &[zero.into()]);
            b.switch_to_block(repeat);
            let completed = b.block_params(repeat)[0];
            (Some(repeat), b.ins().iadd_imm_s(completed, 1), 1)
        };
        let skip = packed.as_ref().map_or(0, packed::Packed::operations);
        if self.fold.is_none() {
            for _ in 0..stride {
                if let Some(group) = &packed {
                    group.step(b);
                }
                for r in std::iter::once(self.body).chain(self.test) {
                    let start = if r.id == self.body.id {
                        r.start + skip
                    } else {
                        r.start
                    };
                    for pc in start..r.end - 1 {
                        let op = emitter.plan.ops[pc];
                        if heap_kind(op.opcode).is_some() {
                            self.memory.as_ref().unwrap().emit(
                                b,
                                emitter.base,
                                pc,
                                op,
                                &spans,
                                &invariants,
                            );
                            continue;
                        }
                        if op.opcode == 9
                            && pc > r.start
                            && counted::multiply(b, emitter, r.start, pc)
                        {
                            continue;
                        }
                        if let (Some(_), Some(ty)) = (&pending, float_arithmetic(op.opcode)) {
                            let cache = emitter.values.as_ref();
                            let raw = raw_number(b, emitter.base, op, pc, ty, None, cache);
                            slots::write(b, emitter.base, cache, op.dst, raw);
                        } else {
                            assert!(!emitter.operation(b, op, pc, None));
                        }
                    }
                }
            }
        }
        #[cfg(test)]
        {
            if exit.site == 0 {
                for r in std::iter::once(self.body).chain(self.test) {
                    for pc in r.start..r.end - 1 {
                        mark_write(b, control.state, pc);
                    }
                }
            }
            if packed.is_some() {
                let at = std::mem::offset_of!(RunState, packed_stride) as u32;
                let width = b.ins().iconst(types::I64, stride);
                store(b, control.state, at, width);
            }
            let at = std::mem::offset_of!(RunState, batched) as u32;
            let n = load(b, control.state, types::I64, at);
            let n = b.ins().iadd_imm_s(n, stride);
            store(b, control.state, at, n);
            if pending.is_some() {
                let at = std::mem::offset_of!(RunState, deferred_nan) as u32;
                store(b, control.state, at, n);
            }
        }

        if let Some((condition, when_true, target)) = self.branch {
            let value = slots::read(
                b,
                emitter.base,
                emitter.values.as_ref(),
                types::I32,
                condition,
            );
            let again = b.create_block();
            let leave = b.create_block();
            let (yes, no) = if when_true {
                (again, leave)
            } else {
                (leave, again)
            };
            b.ins().brif(value, yes, &[], no, &[]);
            b.switch_to_block(leave);
            // The final comparison ran, but no work in the next block has
            // been paid. Publish the exact completed prefix to its normal edge.
            if let Some(values) = &pending {
                if let Some(p) = &packed {
                    p.finish(b, emitter);
                }
                values.normalize(b, emitter);
            }
            let destination = edge(b, target, *exit, targets, outside);
            let retired = b.ins().imul_imm_s(done, ops);
            let spent = b.ins().imul_imm_s(done, cost);
            let count = b.ins().imul_imm_s(done, blocks);
            let totals = [
                b.ins().iadd(attempts, retired),
                b.ins().isub(remaining, spent),
                b.ins().iadd(fixed, spent),
                b.ins().iadd(entered, count),
            ];
            b.ins().jump(destination, &arguments(totals));
            b.switch_to_block(again);
        }
        if let Some(repeat) = repeat {
            let full = b.create_block();
            let more = b.ins().icmp_imm_s(IntCC::UnsignedLessThan, done, BATCH);
            b.ins().brif(more, repeat, &[done.into()], full, &[]);
            b.switch_to_block(full);
        }
        let totals = [
            b.ins().iadd_imm_s(attempts, BATCH * ops),
            b.ins().iadd_imm_s(remaining, -BATCH * cost),
            b.ins().iadd_imm_s(fixed, BATCH * cost),
            b.ins().iadd_imm_s(entered, BATCH * blocks),
        ];
        if let Some(flag) = dirty {
            let one = b.ins().iconst(types::I8, 1);
            b.def_var(flag, one);
        }
        b.ins().jump(entry, &arguments(totals));
        b.switch_to_block(slow);
        if let Some(resume) = resume {
            b.ins().jump(resume, &arguments(exit.counts));
            b.switch_to_block(resume);
            exit.counts = std::array::from_fn(|i| b.block_params(resume)[i]);
        }
        if let (Some(values), Some(flag)) = (pending, dirty) {
            let fix = b.create_block();
            let ready = b.create_block();
            let owed = b.use_var(flag);
            b.ins().brif(owed, fix, &[], ready, &[]);
            b.switch_to_block(fix);
            if let Some(p) = &packed {
                p.finish(b, emitter);
            }
            values.normalize(b, emitter);
            b.ins().jump(ready, &[]);
            b.switch_to_block(ready);
        }
    }
}

// Each block runs at most once per iteration. Summing both arms bounds
// the group without requiring equal path lengths or costs.
fn guard_budget<'a>(
    b: &mut FunctionBuilder<'_>,
    safe_limit: Value,
    counts: [Value; 4],
    path: impl Iterator<Item = &'a RegionBlock>,
    slow: Block,
) -> (i64, i64, i64) {
    let mut ops = 0;
    let mut cost = 0;
    let mut blocks = 0;
    for r in path {
        ops += (r.end - r.start) as i64;
        cost += i64::from(r.cost);
        blocks += 1;
    }
    let [attempts, remaining, fixed, entered] = counts;
    let left = b.ins().isub(safe_limit, attempts);
    for (x, cc, threshold) in [
        (left, IntCC::UnsignedLessThan, BATCH * ops),
        (remaining, IntCC::UnsignedLessThan, BATCH * cost),
        (fixed, IntCC::UnsignedGreaterThan, !(BATCH * cost)),
        (entered, IntCC::UnsignedGreaterThan, !(BATCH * blocks)),
    ] {
        let next = b.create_block();
        let short = b.ins().icmp_imm_s(cc, x, threshold);
        b.ins().brif(short, slow, &[], next, &[]);
        b.switch_to_block(next);
    }
    (ops, cost, blocks)
}
