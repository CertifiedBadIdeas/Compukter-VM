/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Guarded IntArray reductions. A successful group has no intermediate
//! observer. A failed guard leaves the frame and accounting untouched.
use super::*;

pub(super) struct Fold {
    pub(super) pc: usize,
    index: u32,
    acc: u32,
    limit: Option<Limit>,
    pub(super) receiver: u32,
    writes: Vec<(u32, Output)>,
    opcode: u32,
    factor: Option<u32>,
}

enum Limit {
    Slot(u32),
    Constant(u32),
}

// Each distinct live-out slot must be reconstructible after the last lap.
// Never discard scratch values: they are visible in checkpoint bytes.
enum Output {
    Acc,
    Next,
    Index,
    Bound,
    Condition,
    Element,
    Constant(u32),
}

impl Fold {
    pub(super) fn find(plan: &Plan, body: &RegionBlock, test: &RegionBlock) -> Option<Self> {
        use flow::Expr::*;
        if !cfg!(all(
            target_endian = "little",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )) || !plan.has_heap
        {
            return None;
        }
        let branch = plan.ops[test.end - 1];
        if branch.opcode != BRANCH || branch.lhs as usize != body.id {
            return None;
        }
        let mut f = flow::Flow::default();
        let mut load_site = None;
        let mut length = None;
        for pc in (body.start..body.end - 1).chain(test.start..test.end - 1) {
            let op = plan.ops[pc];
            let id = f.step(op)?;
            if heap_kind(op.opcode).is_some() {
                match op.opcode {
                    217 if (body.start..body.end).contains(&pc) && load_site.is_none() => {
                        load_site = Some((pc, id))
                    }
                    ARRAY_LENGTH if length.is_none() => length = Some(id),
                    _ => return None,
                }
            }
        }
        let (index, bound) = f.induction(branch.dst)?;
        let (pc, element) = load_site?;
        let Read(_, array, subscript) = f.nodes[element] else {
            return None;
        };
        let Input(receiver) = f.nodes[array] else {
            return None;
        };
        if f.nodes[subscript] != Input(index) || f.slots[&receiver] != array {
            return None;
        }
        // A logical limit may be smaller than the backing array. Accept only
        // a loop invariant or this array's length, never another load.
        let limit = match (length, f.nodes[bound]) {
            (Some(id), Read(ARRAY_LENGTH, owner, _)) if id == bound && owner == array => None,
            (None, Input(slot)) if f.slots.get(&slot) == Some(&bound) => Some(Limit::Slot(slot)),
            (None, Const(bits)) => Some(Limit::Constant(bits)),
            _ => return None,
        };
        let (acc, sum, opcode, factor) = f.slots.iter().find_map(|(dst, &id)| {
            let Binary(code, a, b) = f.nodes[id] else {
                return None;
            };
            if !matches!(code, 1 | 5 | 121 | 125 | 129) {
                return None;
            }
            let prior = if b == element {
                a
            } else if code != 5 && a == element {
                b
            } else {
                return None;
            };
            let factor = match f.nodes[prior] {
                Input(x) if x == *dst => None,
                Binary(9, x, y) => match (f.nodes[x], f.nodes[y]) {
                    (Input(v), Const(k)) | (Const(k), Input(v)) if v == *dst => Some(k),
                    _ => return None,
                },
                _ => return None,
            };
            Some((*dst, id, code, factor))
        })?;
        let mut writes = Vec::new();
        for (&slot, &id) in &f.slots {
            let out = if id == sum {
                Output::Acc
            } else if id == f.slots[&index] {
                Output::Next
            } else if id == f.slots[&branch.dst] {
                Output::Condition
            } else if id == bound {
                Output::Bound
            } else if id == element {
                Output::Element
            } else {
                match f.nodes[id] {
                    Input(x) if x == slot => continue,
                    Input(x) if x == index => Output::Index,
                    Const(k) => Output::Constant(k),
                    _ => return None,
                }
            };
            writes.push((slot, out));
        }
        Some(Self {
            pc,
            index,
            acc,
            limit,
            receiver,
            writes,
            opcode,
            factor,
        })
    }

    fn merge(&self, b: &mut FunctionBuilder<'_>, a: Value, c: Value) -> Value {
        match self.opcode {
            1 | 5 => b.ins().iadd(a, c),
            121 => b.ins().band(a, c),
            125 => b.ins().bor(a, c),
            129 => b.ins().bxor(a, c),
            _ => unreachable!(),
        }
    }

    pub(super) fn emit(
        &self,
        b: &mut FunctionBuilder<'_>,
        emitter: &mut Emitter<'_>,
        span: &reads::Span,
        slow: Block,
    ) {
        const {
            assert!(BATCH == 8);
        }
        let frame = emitter.operands();
        let index = frame.read(b, types::I32, self.index);
        let limit = self.limit.as_ref().map(|limit| match *limit {
            Limit::Slot(slot) => frame.read(b, types::I32, slot),
            Limit::Constant(bits) => b.ins().iconst(types::I32, i64::from(bits)),
        });
        let (addr, next, bound) = span.window(b, index, BATCH, limit, slow);
        let acc = frame.read(b, types::I32, self.acc);
        let value = if let Some(factor) = self.factor {
            // Multiplication between loads makes the order observable.
            let mut value = acc;
            for i in 0..BATCH {
                let x = load(b, addr, types::I32, i as u32 * 4);
                let product = counted::times_constant(b, value, factor);
                value = if self.opcode == 5 {
                    b.ins().isub(product, x)
                } else {
                    self.merge(b, product, x)
                };
            }
            value
        } else {
            // Integer addition wraps, so grouping is exact. Repeated subtraction
            // subtracts the wrapped sum once. No floating-point reassociation.
            let a = load(b, addr, types::I32X4, 0);
            let c = load(b, addr, types::I32X4, 16);
            let lanes = self.merge(b, a, c);
            let mut sum = b.ins().extractlane(lanes, 0);
            for lane in 1..4 {
                let x = b.ins().extractlane(lanes, lane);
                sum = self.merge(b, sum, x);
            }

            if self.opcode == 5 {
                b.ins().isub(acc, sum)
            } else {
                self.merge(b, acc, sum)
            }
        };
        let repeat = b.ins().icmp(IntCC::SignedLessThan, next, bound);
        let flag = b.ins().uextend(types::I32, repeat);
        for &(dst, ref out) in &self.writes {
            let bits = match out {
                Output::Acc => value,
                Output::Next => next,
                Output::Bound => bound,
                Output::Condition => flag,
                Output::Constant(k) => b.ins().iconst(types::I32, i64::from(*k)),
                Output::Index => b.ins().iadd_imm_s(next, -1),
                Output::Element => load(b, addr, types::I32, 4 * (BATCH as u32 - 1)),
            };
            frame.write(b, dst, bits);
        }
    }
}

#[test]
#[cfg(all(
    target_endian = "little",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn constant_length_still_selects_the_guarded_reduction() {
    use crate::execution::fixtures;
    let image = ExecutionImage::admit(
        fixtures::jit_integer_reduction_artifact(true, false),
        fixtures::profile(),
    )
    .unwrap();
    let mut plan = Plan::region(&image, 3).unwrap();
    let body = &plan.region[0];
    let test = plan.region.iter().find(|r| r.id == 2).unwrap();
    assert!(Fold::find(&plan, body, test).is_some());
    let length = &mut plan.ops[test.start + 1];
    assert_eq!(length.opcode, ARRAY_LENGTH);
    length.opcode = IMMEDIATE32;
    length.lhs = 19;
    assert!(Fold::find(&plan, body, test).is_some());
}
