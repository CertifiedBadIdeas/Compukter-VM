/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Guarded IntArray reductions. A successful group has no intermediate
//! observer. A failed guard leaves the frame and accounting untouched.
use super::*;

pub(super) struct Fold {
    pc: usize,
    index: u32,
    acc: u32,
    tmp: u32,
    len: u32,
    condition: u32,
    opcode: u32,
    factor: Option<u32>,
}

impl Fold {
    pub(super) fn find(plan: &Plan, body: &RegionBlock, test: &RegionBlock) -> Option<Self> {
        if !cfg!(all(
            target_endian = "little",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )) || !plan.has_heap
        {
            return None;
        }
        let [read, size, less, branch] = &plan.ops[test.start..test.end] else {
            return None;
        };
        let [prefix @ .., one, add, inc, _] = &plan.ops[body.start..body.end] else {
            return None;
        };
        let (index, tmp, len, condition, array) =
            (read.lhs, read.dst, size.dst, less.dst, size.lhs);
        let mov = |op: &Operation, dst, src| op.opcode == 25 && op.dst == dst && op.lhs == src;
        let binary = |op: &Operation, code, dst, lhs, rhs| {
            (op.opcode, op.dst, op.lhs, op.rhs) == (code, dst, lhs, rhs)
        };
        let supported = |code| matches!(code, 1 | 5 | 121 | 125 | 129);
        let (acc, pc, opcode, factor) = match prefix {
            [copy, get, combine, save]
                if mov(copy, tmp, index)
                    && binary(get, ARRAY_LOAD + 1, len, array, tmp)
                    && supported(combine.opcode)
                    && binary(combine, combine.opcode, tmp, save.dst, len)
                    && mov(save, save.dst, tmp) =>
            {
                (save.dst, body.start + 1, combine.opcode, None)
            }
            [k, mul, copy, get, combine]
                if k.opcode == IMMEDIATE32
                    && k.dst == tmp
                    && binary(mul, 9, len, combine.dst, tmp)
                    && mov(copy, combine.dst, index)
                    && binary(get, ARRAY_LOAD + 1, tmp, array, combine.dst)
                    && supported(combine.opcode)
                    && binary(combine, combine.opcode, combine.dst, len, tmp) =>
            {
                (combine.dst, body.start + 3, combine.opcode, Some(k.lhs))
            }
            _ => return None,
        };
        let offsets = [index, acc, tmp, len, condition, array];
        for (i, &x) in offsets.iter().enumerate() {
            if offsets[..i].iter().any(|&y| x.abs_diff(y) < 4) {
                return None;
            }
        }
        // Prove both the reduction and every scratch write. The final
        // comparison overwrites the two temporary cells on each lap.
        if one.opcode != IMMEDIATE32
            || one.dst != tmp
            || one.lhs != 1
            || !binary(add, 1, len, index, tmp)
            || !mov(inc, index, len)
            || !mov(read, tmp, index)
            || size.opcode != ARRAY_LENGTH
            || !binary(less, 37, condition, tmp, len)
            || branch.opcode != BRANCH
            || branch.dst != condition
            || branch.lhs as usize != body.id
        {
            return None;
        }
        Some(Self {
            pc,
            index,
            acc,
            tmp,
            len,
            condition,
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

    pub(super) fn emit(&self, b: &mut FunctionBuilder<'_>, emitter: &mut Emitter<'_>, slow: Block) {
        const {
            assert!(BATCH == 8);
        }
        let base = emitter.base;
        let index = load(b, base, types::I32, self.index);
        let (addr, next, length) = reads::int_window(b, emitter, self.pc, index, BATCH, slow);
        let acc = load(b, base, types::I32, self.acc);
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
        store(b, base, self.acc, value);
        store(b, base, self.index, next);
        store(b, base, self.tmp, next);
        store(b, base, self.len, length);
        let repeat = b.ins().icmp(IntCC::SignedLessThan, next, length);
        let flag = b.ins().uextend(types::I32, repeat);
        store(b, base, self.condition, flag);
    }
}
