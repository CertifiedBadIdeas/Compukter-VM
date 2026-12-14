/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Speculate a straight-line, read-only call in SSA. No Guest state is
//! modified until every read, condition and accounting check succeeds.
use super::*;
use std::collections::BTreeMap;

#[derive(Default)]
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
        let call = self.call;
        let [block] = call.body.region.as_slice() else {
            return None;
        };
        let [(end, Some(result))] = call.returns.as_slice() else {
            return None;
        };
        if *end + 1 != block.end || result.width != 4 || child.read_sites.is_empty() {
            return None;
        }
        let mut cost = Cost {
            attempts: 1,
            ..Default::default()
        };
        cost.add(block);
        let mut values = BTreeMap::new();
        for arg in &call.args {
            if arg.width != 4 || !arg.dst.is_multiple_of(4) {
                return None;
            }
            values.insert(arg.dst, load(b, self.caller, types::I32, arg.src));
        }
        for pc in block.start..*end {
            let op = call.body.ops[pc];
            if let Some(inner) = call.body.calls.iter().find(|c| c.pc == pc) {
                let (expected, extra) = [1, 0]
                    .into_iter()
                    .find_map(|x| empty_return(inner, x).map(|c| (x, c)))?;
                let arg = *values.get(&inner.args[0].src)?;
                let bad = b
                    .ins()
                    .icmp_imm_s(IntCC::NotEqual, arg, i64::from(expected));
                self.reject(b, bad);
                cost.attempts += extra.attempts;
                cost.fixed += extra.fixed;
                cost.blocks += extra.blocks;
                continue;
            }
            if !op.dst.is_multiple_of(4) {
                return None;
            }
            let value = match op.opcode {
                IMMEDIATE32 => b.ins().iconst(types::I32, i64::from(op.lhs)),
                COPY32 | 25 => *values.get(&op.lhs)?,
                37 | 61 => {
                    let cc = if op.opcode == 37 {
                        IntCC::SignedLessThan
                    } else {
                        IntCC::UnsignedLessThan
                    };
                    let cmp = b
                        .ins()
                        .icmp(cc, *values.get(&op.lhs)?, *values.get(&op.rhs)?);
                    b.ins().uextend(types::I32, cmp)
                }
                code if reads::read_type(code) == Some(types::I32) => {
                    let &(_, id) = child.read_sites.iter().find(|&&(site, _)| site == pc)?;
                    let index = if (ARRAY_LOAD + 1..ARRAY_STORE).contains(&(code & 0xffff)) {
                        Some(*values.get(&op.rhs)?)
                    } else {
                        None
                    };
                    let read = reads::Read {
                        id,
                        op,
                        ty: types::I32,
                    };
                    read.hit(b, child.opaque, *values.get(&op.lhs)?, index, self.fallback)
                }
                _ => return None,
            };
            values.insert(op.dst, value);
        }
        let value = *values.get(&result.src)?;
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
        store(b, self.caller, result.dst, value);
        let totals = [
            b.ins().iadd_imm_s(attempts, cost.attempts),
            b.ins().iadd_imm_s(remaining, -cost.fixed),
            b.ins().iadd_imm_s(fixed, cost.fixed),
            b.ins().iadd_imm_s(entered, cost.blocks),
        ];
        b.ins().jump(self.resume, &arguments(totals));
        Some(())
    }
}
