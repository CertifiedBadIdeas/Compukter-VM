/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Share one expression arena across straight-line calls. Argument binding
//! switches the frame's slot map, not the identity of the values it holds.
use super::*;
use flow::{Expr, Flow, Id};

pub(super) struct Chain {
    flow: Flow,
    cost: Cost,
    guards: Vec<(u32, u32)>,
    result: Option<(u32, Id)>,
}

impl Chain {
    pub(super) fn find(root: &inline::Call) -> Option<Self> {
        if root.body.calls.is_empty() || root.args.iter().any(|a| matches!(a.kind, 5 | 6)) {
            return None;
        }
        let mut chain = Self {
            flow: Flow::args(root)?,
            cost: Cost::default(),
            guards: Vec::new(),
            result: None,
        };
        chain.result = chain.visit(root)?;
        Some(chain)
    }

    fn visit(&mut self, call: &inline::Call) -> Option<Option<(u32, Id)>> {
        let [block] = call.body.region.as_slice() else {
            return None;
        };
        let [(end, ret)] = call.returns.as_slice() else {
            return None;
        };
        if *end + 1 != block.end {
            return None;
        }
        self.cost.add(block);
        for pc in block.start..*end {
            if let Some(child) = call.body.calls.iter().find(|c| c.pc == pc) {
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
                    if !self.guards.contains(&(src, expected)) {
                        self.guards.push((src, expected));
                    }
                }
                let parent = std::mem::replace(&mut self.flow.slots, slots);
                let result = self.visit(child)?;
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
        Some(match ret {
            Some(copy) if copy.width == 4 && copy.dst.is_multiple_of(4) => {
                Some((copy.dst, self.flow.operand(copy.src)?))
            }
            Some(_) => return None,
            None => None,
        })
    }

    // A successor's first call has no paid PC to resume at. Include the
    // block entry in the aggregate check and keep its PC zero on failure.
    // The remaining instructions still retire in the ordinary body loop.
    pub(super) fn include_entry(&mut self, block: &RegionBlock) {
        self.cost.fixed += i64::from(block.cost);
        self.cost.blocks += 1;
    }

    pub(super) fn emit(
        self,
        b: &mut FunctionBuilder<'_>,
        emitter: &mut Emitter<'_>,
        exit: &mut Exit,
        control: Control,
        remaining: usize,
    ) {
        // No child effects have occurred. Even a deep type miss can resume
        // at the original call without publishing any intermediate frames.
        for (src, expected) in self.guards {
            guard_receiver(b, emitter, *exit, src, expected);
        }
        exit.charge_scalar(
            b,
            self.cost,
            control.safe_limit,
            remaining as i64,
            control.block_budget,
        );
        exit.counts[0] = b.ins().iadd_imm_s(exit.counts[0], 1);
        let Some((dst, result)) = self.result else {
            return;
        };
        let mut values = Vec::new();
        for node in self.flow.nodes {
            let value = match node {
                Expr::Input(src) => load(b, emitter.base, types::I32, src),
                Expr::Const(bits) => b.ins().iconst(types::I32, i64::from(bits)),
                Expr::Binary(code, l, r) => flow::emit_binary(b, code, values[l], values[r]),
                Expr::Read(..) | Expr::Invalidated => unreachable!(),
            };
            values.push(value);
        }
        store(b, emitter.base, dst, values[result]);
    }
}
