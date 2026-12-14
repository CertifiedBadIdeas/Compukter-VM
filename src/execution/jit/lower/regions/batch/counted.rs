/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
use super::*;

// Recognize the signed i++ / i < constant form. Match data flow as well
// as opcodes. Only a promoted, non-overlapping induction slot is safe.
pub(super) fn induction(
    cycle: &Cycle<'_>,
    emitter: &Emitter<'_>,
    packed: Option<&packed::Packed>,
) -> Option<(u32, i32)> {
    let cache = emitter.values.as_ref()?;
    let ops = &emitter.plan.ops;
    let test = cycle.test?;
    let [prefix @ .., one, add, write, _] = &ops[cycle.body.start..cycle.body.end] else {
        return None;
    };
    let [read, bound, cmp, _] = &ops[test.start..test.end] else {
        return None;
    };
    let index = write.dst;
    if !cycle.branch?.1
        || one.opcode != IMMEDIATE32
        || one.lhs != 1
        || add.opcode != 1
        || add.lhs != index
        || add.rhs != one.dst
        || write.opcode != 25
        || write.lhs != add.dst
        || read.opcode != 25
        || read.lhs != index
        || bound.opcode != IMMEDIATE32
        || cmp.opcode != 37
        || cmp.lhs != read.dst
        || cmp.rhs != bound.dst
        || !cache.promoted(index, types::I32)
        || !cache.promoted(read.dst, types::I32)
        || read.dst == bound.dst
        || [one.dst, bound.dst, cmp.dst].contains(&index)
    {
        return None;
    }
    if let Some(group) = packed {
        if prefix.len() != group.operations() {
            return None;
        }
    } else {
        // Keep small constant bounds on the ordinary rotated loop.
        // Partial aliases of the counter cannot be promoted. Allow reads,
        // never a second write to the induction variable.
        if (bound.lhs as i32) < BATCH as i32
            || prefix.len() > 8
            || prefix.iter().any(|op| {
                op.dst == index
                    || !matches!(op.opcode, IMMEDIATE32 | IMMEDIATE64 | COPY32 | COPY64)
                        && !numeric_type(op.opcode).is_some_and(|ty| ty.is_int())
            })
        {
            return None;
        }
    }
    Some((index, bound.lhs as i32))
}

// A dominating immediate and wrapping arithmetic allow x * (2^k ± 1)
// to use a shift and add/subtract on a dependent integer chain.
pub(super) fn multiply(b: &mut FunctionBuilder<'_>, emitter: &Emitter<'_>, pc: usize) -> bool {
    let k = emitter.plan.ops[pc - 1];
    let op = emitter.plan.ops[pc];
    if k.opcode != IMMEDIATE32 || k.dst != op.rhs {
        return false;
    }
    let cache = emitter.values.as_ref();
    let x = slots::read(b, emitter.base, cache, types::I32, op.lhs);
    let value = times_constant(b, x, k.lhs);
    slots::write(b, emitter.base, cache, op.dst, value);
    true
}

pub(super) fn times_constant(b: &mut FunctionBuilder<'_>, x: Value, k: u32) -> Value {
    // Smaller positive addends already fit a single scaled LEA on x86.
    let factor = k.wrapping_add(1);
    let addend = k.wrapping_sub(1);
    if factor.is_power_of_two() && factor >= 8 {
        let shifted = b.ins().ishl_imm_s(x, i64::from(factor.trailing_zeros()));
        b.ins().isub(shifted, x)
    } else if addend.is_power_of_two() && addend >= 16 {
        let shifted = b.ins().ishl_imm_s(x, i64::from(addend.trailing_zeros()));
        b.ins().iadd(shifted, x)
    } else {
        b.ins().imul_imm_s(x, i64::from(k as i32))
    }
}
