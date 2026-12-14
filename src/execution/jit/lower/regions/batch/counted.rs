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
    packed: &packed::Packed,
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
        // Bound code growth to the packed updates and six scalar operations.
        // Independence from the index was established by the packer.
        || prefix.len() != packed.operations()
    {
        return None;
    }
    Some((index, bound.lhs as i32))
}
