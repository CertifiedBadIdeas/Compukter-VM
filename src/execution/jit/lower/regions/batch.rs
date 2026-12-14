/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Rotate a loop so the only branch is at the end of a complete iteration.
//! Its initial condition, paid entries and interrupted tails keep the normal path.
use super::*;

// Small groups also fit short grants. Each rotation covers at most two
// complete blocks, so even the maximum combined u32 costs fit in an i64.
pub(super) const BATCH: i64 = 8;
const MAX_BODY: usize = 32;

pub(super) struct Cycle<'a> {
    body: &'a RegionBlock,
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
        let mut size = 0;
        for r in std::iter::once(body).chain(test) {
            size += r.end - r.start;
            // An inlined call is represented by a NOP in the parent plan.
            if size > MAX_BODY
                || plan.calls.iter().any(|c| (r.start..r.end).contains(&c.pc))
                || !plan.ops[r.start..r.end - 1]
                    .iter()
                    .all(|op| pure_scalar(op.opcode))
            {
                return None;
            }
        }
        let tail = test.unwrap_or(body);
        let op = plan.ops[tail.end - 1];
        let branch = match op.opcode {
            JUMP if test.is_none() => None,
            BRANCH if tail.end - tail.start >= 2 => {
                // Only a comparison immediately producing the condition can
                // omit the ordinary branch's invalid-Bool trap.
                let cmp = plan.ops[tail.end - 2];
                if !(29..=74).contains(&cmp.opcode) || cmp.dst != op.dst {
                    return None;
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
        Some(Self { body, test, branch })
    }

    /// The original block is still unpaid. Check all four limits before
    /// touching any Guest state. On failure continue with exact block checks.
    pub(super) fn emit(
        self,
        b: &mut FunctionBuilder<'_>,
        emitter: &mut Emitter<'_>,
        control: Control,
        exit: Exit,
        targets: &[(usize, Block)],
        outside: &mut Vec<(Block, Exit)>,
    ) {
        let entry = b.current_block().unwrap();
        let slow = b.create_block();
        let mut ops = 0;
        let mut cost = 0;
        let mut blocks = 0;
        for r in std::iter::once(self.body).chain(self.test) {
            ops += (r.end - r.start) as i64;
            cost += i64::from(r.cost);
            blocks += 1;
        }
        let [attempts, remaining, fixed, entered] = exit.counts;
        let left = b.ins().isub(control.safe_limit, attempts);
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
        let repeat = b.create_block();
        b.append_block_param(repeat, types::I64);
        let zero = b.ins().iconst(types::I64, 0);
        b.ins().jump(repeat, &[zero.into()]);
        b.switch_to_block(repeat);
        let completed = b.block_params(repeat)[0];
        let done = b.ins().iadd_imm_s(completed, 1);
        for r in std::iter::once(self.body).chain(self.test) {
            for pc in r.start..r.end - 1 {
                assert!(!emitter.operation(b, emitter.plan.ops[pc], pc, None));
                #[cfg(test)]
                if exit.site == 0 {
                    mark_write(b, control.state, pc);
                }
            }
        }
        #[cfg(test)]
        {
            let at = std::mem::offset_of!(RunState, batched) as u32;
            let n = load(b, control.state, types::I64, at);
            let n = b.ins().iadd_imm_s(n, 1);
            store(b, control.state, at, n);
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
            let destination = edge(b, target, exit, targets, outside);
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
        let full = b.create_block();
        let more = b.ins().icmp_imm_s(IntCC::UnsignedLessThan, done, BATCH);
        b.ins().brif(more, repeat, &[done.into()], full, &[]);
        b.switch_to_block(full);
        let totals = [
            b.ins().iadd_imm_s(attempts, BATCH * ops),
            b.ins().iadd_imm_s(remaining, -BATCH * cost),
            b.ins().iadd_imm_s(fixed, BATCH * cost),
            b.ins().iadd_imm_s(entered, BATCH * blocks),
        ];
        b.ins().jump(entry, &arguments(totals));
        b.switch_to_block(slow);
    }
}
