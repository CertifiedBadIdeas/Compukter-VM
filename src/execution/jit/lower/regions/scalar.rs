/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Share one expression arena across acyclic calls. Argument binding
//! switches the frame's slot map, not the identity of the values it holds.
use super::*;
mod graph;
use flow::{Expr, Flow, Id};

pub(super) struct Chain {
    arms: Vec<Arm>,
}

#[derive(Clone, Copy)]
struct Fork {
    receiver: u32,
    count: usize,
    expected: u32,
}

struct Arm {
    fork: Option<Fork>,
    flow: Flow,
    cost: Cost,
    conditional: Vec<(Id, Cost)>,
    guards: Vec<(u32, u32)>,
    result: Option<(u32, Id)>,
}

impl Chain {
    pub(super) fn find(root: &inline::Call) -> Option<Self> {
        if (root.body.calls.is_empty() && root.body.region.len() == 1)
            || root.args.iter().any(|a| matches!(a.kind, 5 | 6))
        {
            return None;
        }
        let first = Arm::build(root, 0)?;
        let count = first.fork.map_or(1, |fork| fork.count);
        let mut arms = vec![first];
        for i in 1..count {
            arms.push(Arm::build(root, i)?);
        }
        Some(Self { arms })
    }

    pub(super) fn include_entry(&mut self, block: &RegionBlock) {
        for arm in &mut self.arms {
            arm.cost.fixed += i64::from(block.cost);
            arm.cost.blocks += 1;
        }
    }

    pub(super) fn emit(
        self,
        b: &mut FunctionBuilder<'_>,
        emitter: &mut Emitter<'_>,
        exit: &mut Exit,
        control: Control,
        remaining: usize,
    ) {
        if let Some(fork) = self.arms[0].fork {
            let types: Vec<_> = self
                .arms
                .iter()
                .map(|arm| arm.fork.unwrap().expected)
                .collect();
            let choice = dispatch::select(b, emitter, *exit, fork.receiver, &types);
            dispatch::split(b, exit, choice, self.arms.len(), |b, path, i| {
                self.arms[i].emit(b, emitter, path, control, remaining);
            });
        } else {
            self.arms[0].emit(b, emitter, exit, control, remaining);
        }
    }
}

impl Arm {
    fn build(root: &inline::Call, index: usize) -> Option<Self> {
        let mut arm = Self {
            fork: None,
            flow: Flow::args(root)?,
            cost: Cost::default(),
            conditional: Vec::new(),
            guards: Vec::new(),
            result: None,
        };
        arm.result = arm.visit(root, index, None)?;
        Some(arm)
    }

    fn visit(
        &mut self,
        call: &inline::Call,
        index: usize,
        taken: Option<Id>,
    ) -> Option<Option<(u32, Id)>> {
        let [block] = call.body.region.as_slice() else {
            return self.graph(call, index, taken);
        };
        let [(end, ret)] = call.returns.as_slice() else {
            return None;
        };
        if *end + 1 != block.end {
            return None;
        }
        self.block(call, index, block, taken)?;
        self.return_value(ret)
    }

    fn block(
        &mut self,
        call: &inline::Call,
        index: usize,
        block: &RegionBlock,
        taken: Option<Id>,
    ) -> Option<()> {
        self.cost.add(block);
        if let Some(path) = taken {
            if self.cost.attempts > 64 || self.conditional.len() >= 16 {
                return None;
            }
            if self.flow.range(path).constant() != Some(1) {
                let mut cost = Cost::default();
                cost.add(block);
                self.account_path(path, cost);
            }
        }
        for pc in block.start..block.end - 1 {
            if let Some(child) = call.body.calls.iter().find(|c| c.pc == pc) {
                // Specialize at most one nested dispatch per chain. Multiple
                // forks use the ordinary inlined CFG, never a Cartesian product.
                let count = child.alternatives.len() + 1;
                let child = if count > 1 {
                    if self.fork.is_some() {
                        return None;
                    }
                    child.targets().nth(index)?
                } else {
                    child
                };
                let mut slots = std::collections::BTreeMap::new();
                for arg in &child.args {
                    // Narrow arguments have an observable validation step.
                    if arg.width != 4 || matches!(arg.kind, 5 | 6) || !arg.dst.is_multiple_of(4) {
                        return None;
                    }
                    slots.insert(arg.dst, self.flow.operand(arg.src)?);
                }
                if let Some(expected) = child.receiver_type {
                    let receiver = self.flow.operand(child.args.first()?.src)?;
                    let Expr::Input(src) = self.flow.nodes[receiver] else {
                        return None;
                    };
                    if count > 1 {
                        self.fork = Some(Fork {
                            receiver: src,
                            count,
                            expected,
                        });
                    } else if !self.guards.contains(&(src, expected)) {
                        self.guards.push((src, expected));
                    }
                }
                let parent = std::mem::replace(&mut self.flow.slots, slots);
                let result = self.visit(child, index, taken)?;
                self.flow.slots = parent;
                if let Some((dst, id)) = result {
                    self.flow.slots.insert(dst, id);
                }
            } else {
                let op = call.body.ops[pc];
                if op.opcode != NOP {
                    if !pure_scalar(op.opcode) {
                        return None;
                    }
                    self.flow.step(op)?;
                }
            }
        }
        Some(())
    }

    fn return_value(&mut self, ret: &Option<Copy>) -> Option<Option<(u32, Id)>> {
        Some(match ret {
            Some(copy) if copy.width == 4 && copy.dst.is_multiple_of(4) => {
                Some((copy.dst, self.flow.operand(copy.src)?))
            }
            Some(_) => return None,
            None => None,
        })
    }

    fn emit(
        &self,
        b: &mut FunctionBuilder<'_>,
        emitter: &mut Emitter<'_>,
        exit: &mut Exit,
        control: Control,
        remaining: usize,
    ) {
        // No child effects have occurred. Even a deep type miss can resume
        // at the original call without publishing any intermediate frames.
        for &(src, expected) in &self.guards {
            guard_receiver(b, emitter, *exit, src, expected);
        }
        exit.charge_scalar(
            b,
            self.cost.clone(),
            control.safe_limit,
            remaining as i64,
            control.block_budget,
        );
        exit.counts[0] = b.ins().iadd_imm_s(exit.counts[0], 1);

        let mut values = Vec::new();
        for &node in &self.flow.nodes {
            let value = match node {
                Expr::Input(src) => emitter.operands().read(b, types::I32, src),
                Expr::Const(bits) => b.ins().iconst(types::I32, i64::from(bits)),
                Expr::Binary(code, l, r) => flow::emit_binary(b, code, values[l], values[r]),
                Expr::Select(cond, yes, no) => {
                    b.ins().select(values[cond], values[yes], values[no])
                }
                Expr::Read(..) | Expr::Invalidated => unreachable!(),
            };
            values.push(value);
        }
        // The guard admitted an upper bound on the cost. Only the executed
        // path may be visible to the caller, including for a Unit return.
        for (predicate, cost) in &self.conditional {
            for (counter, delta) in
                exit.counts
                    .iter_mut()
                    .zip([-cost.attempts, cost.fixed, -cost.fixed, -cost.blocks])
            {
                let skipped = b.ins().iadd_imm_s(*counter, delta);
                *counter = b.ins().select(values[*predicate], *counter, skipped);
            }
        }
        if let Some((dst, result)) = self.result {
            emitter.operands().write(b, dst, values[result]);
        }
    }
}
