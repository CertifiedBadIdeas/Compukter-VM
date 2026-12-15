/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Guard the receiver before committing any target-specific effect. Slot
//! identities only survive the current invocation, which cannot allocate.
use super::*;

pub(super) fn select(
    b: &mut FunctionBuilder<'_>,
    emitter: &mut Emitter<'_>,
    exit: Exit,
    src: u32,
    types: &[u32],
) -> Value {
    let receiver = emitter.operands().read(b, types::I32, src);
    let selected = b.create_block();
    b.append_block_param(selected, types::I32);
    let zero = b.ins().iconst(types::I32, 0);
    let valid = b.ins().icmp_imm_s(IntCC::NotEqual, receiver, 0);
    let mut arms = Vec::with_capacity(types.len());
    // Probe ALL cached identities before entering a helper. Alternating
    // objects of different classes should both hit after the first lap.
    for (i, &ty) in types.iter().enumerate() {
        let index = b.ins().iconst(types::I32, i as i64);
        let offset = reads::TypeGuard::reserve(emitter.next_slot);
        if let Some(at) = offset {
            let known = load(b, emitter.opaque, types::I32, at);
            let same = b.ins().icmp(IntCC::Equal, receiver, known);
            let hit = b.ins().band(same, valid);
            let next = b.create_block();
            b.ins().brif(hit, selected, &[index.into()], next, &[]);
            b.switch_to_block(next);
        }
        arms.push((ty, index, offset));
    }
    let guard = emitter
        .module
        .declare_func_in_func(emitter.helpers[&RECEIVER_GUARD], b.func);
    for (ty, index, offset) in arms {
        let expected = b.ins().iconst(types::I32, i64::from(ty));
        let check = b.ins().call(
            guard,
            &[emitter.opaque, receiver, expected, zero, zero, zero],
        );
        let miss = b.inst_results(check)[0];
        let next = b.create_block();
        let accept = b.create_block();
        b.ins().brif(miss, next, &[], accept, &[]);
        b.switch_to_block(accept);
        if let Some(at) = offset {
            store(b, emitter.opaque, at, receiver);
        }
        b.ins().jump(selected, &[index.into()]);
        b.switch_to_block(next);
    }
    exit.finish(b);
    b.switch_to_block(selected);
    b.block_params(selected)[0]
}

pub(super) fn guard(
    b: &mut FunctionBuilder<'_>,
    emitter: &mut Emitter<'_>,
    exit: Exit,
    call: &inline::Call,
) -> Option<Value> {
    let expected = call.receiver_type?;
    if call.alternatives.is_empty() {
        guard_receiver(b, emitter, exit, call.args[0].src, expected);
        None
    } else {
        let types: Vec<_> = call.targets().map(|t| t.receiver_type.unwrap()).collect();
        Some(select(b, emitter, exit, call.args[0].src, &types))
    }
}

// Join only the actual arm's counters. A failing arm keeps its own
// continuation site and never reaches the join.
pub(super) fn split(
    b: &mut FunctionBuilder<'_>,
    exit: &mut Exit,
    choice: Value,
    count: usize,
    mut emit: impl FnMut(&mut FunctionBuilder<'_>, &mut Exit, usize),
) {
    let join = b.create_block();
    for _ in exit.counts {
        b.append_block_param(join, types::I64);
    }
    for i in 0..count {
        let next = if i + 1 < count {
            let arm = b.create_block();
            let next = b.create_block();
            let take = b.ins().icmp_imm_s(IntCC::Equal, choice, i as i64);
            b.ins().brif(take, arm, &[], next, &[]);
            b.switch_to_block(arm);
            Some(next)
        } else {
            None
        };
        let mut current = *exit;
        emit(b, &mut current, i);
        b.ins().jump(join, &arguments(current.counts));
        if let Some(next) = next {
            b.switch_to_block(next);
        }
    }
    b.switch_to_block(join);
    exit.counts = std::array::from_fn(|i| b.block_params(join)[i]);
}
