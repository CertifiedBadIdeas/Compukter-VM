/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Within an uninterrupted scalar cycle, arithmetic and comparisons cannot
//! distinguish a NaN payload. Normalize only surviving arithmetic results.
use super::*;
use std::collections::BTreeMap;

pub(super) struct Pending(BTreeMap<u32, Type>);

impl Pending {
    pub(super) fn analyze(cycle: &Cycle<'_>, emitter: &Emitter<'_>) -> Option<Self> {
        let cache = emitter.values.as_ref()?;
        let ops = std::iter::once(cycle.body)
            .chain(cycle.test)
            .flat_map(|r| emitter.plan.ops[r.start..r.end - 1].iter().copied());
        if !ops.clone().any(|op| float_arithmetic(op.opcode).is_some()) {
            return None;
        }
        let step = |mut pending: BTreeMap<u32, Type>| {
            for op in ops.clone() {
                if op.opcode == NOP {
                    continue;
                }
                let result = match op.opcode {
                    COPY32 | COPY64 | 27 | 28 => pending.get(&op.lhs).copied(),
                    _ => {
                        // An integer use could observe the unnormalized bits.
                        let mut valid = true;
                        access::visit(op, &[], |a| {
                            if !a.write {
                                valid &= pending.get(&a.offset).is_none_or(|ty| *ty == a.ty);
                            }
                        })?;
                        if !valid {
                            return None;
                        }
                        float_arithmetic(op.opcode)
                    }
                };
                if let Some(ty) = result {
                    // Promotion rules exclude all partial overlaps, including
                    // narrower reads, writes and copies on the next iteration.
                    if !cache.promoted(op.dst, ty) {
                        return None;
                    }
                    pending.insert(op.dst, ty);
                } else {
                    pending.remove(&op.dst);
                }
            }
            Some(pending)
        };
        // A copy before its source is defined might carry raw bits on
        // the first lap and arithmetic results on later laps.
        let first = step(BTreeMap::new())?;
        let next = step(first.clone())?;
        (first == next).then_some(Self(first))
    }

    pub(super) fn normalize(&self, b: &mut FunctionBuilder<'_>, emitter: &Emitter<'_>) {
        let cache = emitter.values.as_ref();
        for (&offset, &ty) in &self.0 {
            let value = slots::read(b, emitter.base, cache, ty, offset);
            let value = canonical(b, value, ty);
            slots::write(b, emitter.base, cache, offset, value);
        }
    }
}
