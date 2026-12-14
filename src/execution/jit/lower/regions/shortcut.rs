/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Speculate a bounded read-only control flow graph in SSA. No Guest state is
//! modified until every read, condition and accounting check succeeds.
use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Default)]
struct Cost {
    attempts: i64,
    fixed: i64,
    blocks: i64,
}
impl Cost {
    fn add(&mut self, block: &RegionBlock) {
        self.attempts += (block.end - block.start) as i64;
        self.fixed += i64::from(block.cost);
        self.blocks += 1;
    }
}

// Evaluate a void Boolean callee on a constant input. Only paths made of
// copies, Boolean operations, branches and a normal return can be elided.
fn empty_return(call: &inline::Call, input: u32) -> Option<Cost> {
    let [arg] = call.args.as_slice() else {
        return None;
    };
    if arg.kind != 5
        || arg.width != 4
        || !arg.dst.is_multiple_of(4)
        || call.receiver_type.is_some()
        || !call.body.calls.is_empty()
    {
        return None;
    }
    let mut values = BTreeMap::from([(arg.dst, input)]);
    let mut cost = Cost::default();
    let mut next = call.frame.block;
    for _ in 0..call.body.region.len() {
        let r = call.body.region.iter().find(|r| r.id == next)?;
        cost.add(r);
        for pc in r.start..r.end {
            let op = call.body.ops[pc];
            if pc + 1 == r.end {
                next = match op.opcode {
                    NOP if call
                        .returns
                        .iter()
                        .any(|(at, result)| *at == pc && result.is_none()) =>
                    {
                        return Some(cost)
                    }
                    JUMP => op.dst as usize,
                    BRANCH => match values.get(&op.dst)? {
                        0 => op.rhs as usize,
                        1 => op.lhs as usize,
                        _ => return None,
                    },
                    _ => return None,
                };
                break;
            }
            if !op.dst.is_multiple_of(4) {
                return None;
            }
            let value = match op.opcode {
                IMMEDIATE32 => op.lhs,
                COPY32 => *values.get(&op.lhs)?,
                BOOL_EQ | BOOL_NE => {
                    let (&a, &b) = (values.get(&op.lhs)?, values.get(&op.rhs)?);
                    if a > 1 || b > 1 {
                        return None;
                    }
                    u32::from((a == b) == (op.opcode == BOOL_EQ))
                }
                _ => return None,
            };
            values.insert(op.dst, value);
        }
    }
    None
}

// Keep code growth bounded even for diamonds sharing a long tail. Stores
// in the caller invalidate ReadSlots at the write barrier. We only consume
// live slots, and reject effects along the entire speculative path.
pub(super) fn eligible(call: &inline::Call) -> bool {
    let plan = &call.body;
    plan.has_heap
        && plan.region.len() <= 8
        && plan.ops.len() <= 32
        && plan
            .ops
            .iter()
            .all(|op| matches!(op.opcode, NOP | JUMP | BRANCH) || flow::supported(op.opcode))
        && call
            .returns
            .iter()
            .all(|(_, r)| r.as_ref().is_some_and(|r| r.width == 4))
}

#[derive(Clone)]
struct State {
    flow: flow::Flow,
    values: Vec<Value>,
    cost: Cost,
    visited: u16,
}

pub(super) struct Path<'a> {
    pub call: &'a inline::Call,
    pub caller: Value,
    pub control: Control,
    pub counts: [Value; 4],
    pub fallback: Block,
    pub resume: Block,
}

impl Path<'_> {
    fn reject(&self, b: &mut FunctionBuilder<'_>, bad: Value) {
        let ok = b.create_block();
        b.ins().brif(bad, self.fallback, &[], ok, &[]);
        b.switch_to_block(ok);
    }
    pub(super) fn emit(&self, b: &mut FunctionBuilder<'_>, child: &Emitter<'_>) -> Option<()> {
        if child.read_sites.is_empty() {
            return None;
        }
        let flow = flow::Flow::args(self.call)?;
        let values = flow
            .nodes
            .iter()
            .map(|arg| {
                let flow::Expr::Input(src) = *arg else {
                    unreachable!()
                };
                load(b, self.caller, types::I32, src)
            })
            .collect();
        let state = State {
            flow,
            values,
            cost: Cost {
                attempts: 1,
                ..Default::default()
            },
            visited: 0,
        };
        let mut budget = 48;
        self.block(b, child, self.call.frame.block, state, &mut budget)
    }

    // Each edge inherits the dominating SSA definitions and interval facts
    // of its predecessor. Joins are path-split up to a shared expansion cap.
    // The result and all counters join at the existing resume block.
    fn block(
        &self,
        b: &mut FunctionBuilder<'_>,
        child: &Emitter<'_>,
        target: usize,
        mut state: State,
        budget: &mut usize,
    ) -> Option<()> {
        let call = self.call;
        let (index, block) = call
            .body
            .region
            .iter()
            .enumerate()
            .find(|(_, r)| r.id == target)?;
        if state.visited & (1 << index) != 0 {
            return None;
        }
        state.visited |= 1 << index;
        *budget = budget.checked_sub(block.end - block.start)?;
        state.cost.add(block);
        let end = block.end - 1;
        for pc in block.start..end {
            let op = call.body.ops[pc];
            if let Some(inner) = call.body.calls.iter().find(|c| c.pc == pc) {
                let (expected, extra) = [1, 0]
                    .into_iter()
                    .find_map(|x| empty_return(inner, x).map(|c| (x, c)))?;
                let id = *state.flow.slots.get(&inner.args[0].src)?;
                let bad =
                    b.ins()
                        .icmp_imm_s(IntCC::NotEqual, state.values[id], i64::from(expected));
                self.reject(b, bad);
                state.flow.assume(id, expected != 0);
                state.cost.attempts += extra.attempts;
                state.cost.fixed += extra.fixed;
                state.cost.blocks += extra.blocks;
                continue;
            }
            let id = state.flow.step(op)?;
            if id < state.values.len() {
                continue;
            }
            let value = if let Some(c) = state.flow.range(id).constant() {
                b.ins().iconst(types::I32, i64::from(c))
            } else {
                match state.flow.nodes[id] {
                    flow::Expr::Binary(code, l, r) => {
                        let (a, c) = (state.values[l], state.values[r]);
                        match code {
                            1 => b.ins().iadd(a, c),
                            5 => b.ins().isub(a, c),
                            9 => b.ins().imul(a, c),
                            121 => b.ins().band(a, c),
                            125 => b.ins().bor(a, c),
                            129 => b.ins().bxor(a, c),
                            _ => {
                                let flag = b.ins().icmp(integer_condition(code), a, c);
                                b.ins().uextend(types::I32, flag)
                            }
                        }
                    }
                    flow::Expr::Read(code, receiver, key) => {
                        let &(_, site) = child.read_sites.iter().find(|&&(site, _)| site == pc)?;
                        let index = flow::is_indexed(code).then(|| state.values[key]);
                        let read = reads::Read {
                            id: site,
                            op,
                            ty: types::I32,
                        };
                        read.hit(
                            b,
                            child.opaque,
                            state.values[receiver],
                            index,
                            self.fallback,
                        )
                    }
                    _ => return None,
                }
            };
            state.values.push(value);
        }
        let op = call.body.ops[end];
        match op.opcode {
            JUMP => self.block(b, child, op.dst as usize, state, budget),
            BRANCH => {
                let id = *state.flow.slots.get(&op.dst)?;
                let range = state.flow.range(id);
                if let Some(bit) = range.constant() {
                    let next = match bit {
                        0 => op.rhs,
                        1 => op.lhs,
                        _ => return None,
                    };
                    return self.block(b, child, next as usize, state, budget);
                }
                let cond = state.values[id];
                if !range.boolean() {
                    let bad = b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, cond, 1);
                    self.reject(b, bad);
                }
                let yes = b.create_block();
                let no = b.create_block();
                b.ins().brif(cond, yes, &[], no, &[]);
                for (edge, taken, dst) in [(yes, true, op.lhs), (no, false, op.rhs)] {
                    b.switch_to_block(edge);
                    let mut branch = state.clone();
                    branch.flow.assume(id, taken);
                    if self.block(b, child, dst as usize, branch, budget).is_none() {
                        b.ins().jump(self.fallback, &[]);
                    }
                }
                Some(())
            }
            NOP => {
                let (_, Some(result)) = call.returns.iter().find(|(pc, _)| *pc == end)? else {
                    return None;
                };
                let value = state.values[*state.flow.slots.get(&result.src)?];
                self.commit(b, state.cost, result.dst, value);
                Some(())
            }
            _ => None,
        }
    }

    fn commit(&self, b: &mut FunctionBuilder<'_>, cost: Cost, dst: u32, value: Value) {
        let [attempts, remaining, fixed, entered] = self.counts;
        let left = b.ins().isub(self.control.safe_limit, attempts);
        for (x, cc, n) in [
            (left, IntCC::UnsignedLessThan, cost.attempts),
            (remaining, IntCC::UnsignedLessThan, cost.fixed),
            (fixed, IntCC::UnsignedGreaterThan, !cost.fixed),
            (entered, IntCC::UnsignedGreaterThan, !cost.blocks),
        ] {
            let bad = b.ins().icmp_imm_s(cc, x, n);
            self.reject(b, bad);
        }
        store(b, self.caller, dst, value);
        let totals = [
            b.ins().iadd_imm_s(attempts, cost.attempts),
            b.ins().iadd_imm_s(remaining, -cost.fixed),
            b.ins().iadd_imm_s(fixed, cost.fixed),
            b.ins().iadd_imm_s(entered, cost.blocks),
        ];
        b.ins().jump(self.resume, &arguments(totals));
    }
}
