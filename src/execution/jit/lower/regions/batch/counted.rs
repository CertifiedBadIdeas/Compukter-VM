/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
use super::*;

// Follow the counter through the complete body and test. Match the
// recurrence itself, independent of copies and temporary register names.
pub(super) fn induction(
    cycle: &Cycle<'_>,
    emitter: &Emitter<'_>,
    packed: Option<&packed::Packed>,
) -> Option<(u32, i32)> {
    let (cond, true, _) = cycle.branch? else {
        return None;
    };
    let test = cycle.test?;
    let ops = &emitter.plan.ops;
    let skip = packed.map_or(0, |group| group.operations());
    let body = ops.get(cycle.body.start + skip..cycle.body.end - 1)?;
    if body.len() > 11 {
        return None;
    }
    let mut values = flow::Flow::default();
    for &op in body.iter().chain(&ops[test.start..test.end - 1]) {
        values.step(op)?;
    }
    let (index, bound) = values.induction(cond)?;
    let limit = values.range(bound).constant()?;
    if !emitter.values.as_ref()?.promoted(index, types::I32)
        || (packed.is_none() && limit < BATCH as i32)
    {
        return None;
    }
    Some((index, limit))
}

// A proven constant and wrapping arithmetic allow x * (2^k ± 1)
// to use a shift and add/subtract on a dependent integer chain.
pub(super) fn multiply(
    b: &mut FunctionBuilder<'_>,
    emitter: &Emitter<'_>,
    start: usize,
    pc: usize,
) -> bool {
    let op = emitter.plan.ops[pc];
    let mut values = flow::Flow::default();
    for &step in &emitter.plan.ops[start..pc] {
        if values.step(step).is_none() {
            values = flow::Flow::default();
        }
    }
    let Some((src, k)) = [(op.lhs, op.rhs), (op.rhs, op.lhs)]
        .into_iter()
        .find_map(|(src, off)| Some((src, values.range(*values.slots.get(&off)?).constant()?)))
    else {
        return false;
    };
    let cache = emitter.values.as_ref();
    let x = slots::read(b, emitter.base, cache, types::I32, src);
    let value = times_constant(b, x, k as u32);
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
