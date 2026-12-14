/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Guarded reads of spans previously validated at the same static site.
use super::*;
use cranelift_codegen::ir::Block;
use std::mem::{offset_of, size_of};

pub(super) const SLOTS: usize = 8;

/// Emit a fast branch to `done`, leaving the builder in the checked slow path.
/// Each site has one immutable opcode, width and (for fields) field ID. The
/// slot counter is shared by the whole graph, including nested inline calls.
pub(super) fn emit(
    b: &mut FunctionBuilder<'_>,
    base: Value,
    opaque: Value,
    op: Operation,
    next: &mut usize,
    region: bool,
) -> Option<(usize, Block)> {
    if !region
        || *next >= SLOTS
        || !cfg!(all(target_endian = "little", target_pointer_width = "64"))
    {
        return None;
    }
    let opcode = op.opcode & 0xffff;
    let ty = match opcode {
        201 | 203 | 207 | 217 | 219 | 223 | ARRAY_LENGTH => types::I32,
        202 | 204 | 218 | 220 => types::I64,
        _ => return None,
    };
    let id = *next;
    *next += 1;
    let slot = (offset_of!(HeapContext<'_, '_>, reads) + id * size_of::<ReadSlot>()) as u32;
    let receiver = load(b, base, types::I32, op.lhs);
    let known = load(
        b,
        opaque,
        types::I32,
        slot + offset_of!(ReadSlot, receiver) as u32,
    );
    let same = b.ins().icmp(IntCC::Equal, receiver, known);
    let live = b.ins().icmp_imm_s(IntCC::NotEqual, known, 0);
    let mut valid = b.ins().band(same, live);
    let mut index = None;
    let length = load(
        b,
        opaque,
        types::I32,
        slot + offset_of!(ReadSlot, length) as u32,
    );
    if opcode > ARRAY_LOAD && opcode < ARRAY_STORE {
        let i = load(b, base, types::I32, op.rhs);
        let inside = b.ins().icmp(IntCC::UnsignedLessThan, i, length);
        valid = b.ins().band(valid, inside);
        index = Some(i);
    }
    let hit = b.create_block();
    let miss = b.create_block();
    let done = b.create_block();
    b.ins().brif(valid, hit, &[], miss, &[]);
    b.switch_to_block(hit);
    let value = if opcode == ARRAY_LENGTH {
        length
    } else {
        // The helper checked the complete span and element width. The unsigned
        // bound rejects negative indices. Widen before scaling the index.
        let mut addr = load(
            b,
            opaque,
            types::I64,
            slot + offset_of!(ReadSlot, data) as u32,
        );
        if let Some(i) = index {
            let i = b.ins().uextend(types::I64, i);
            let delta = b.ins().imul_imm_s(i, i64::from(ty.bytes()));
            addr = b.ins().iadd(addr, delta);
        }
        load(b, addr, ty, 0)
    };
    if op.opcode & NON_NULL != 0 {
        // A different element of the same reference array may be null.
        let present = b.create_block();
        b.ins().brif(value, present, &[], miss, &[]);
        b.switch_to_block(present);
    }
    store(b, base, op.dst, value);
    b.ins().jump(done, &[]);
    b.switch_to_block(miss);
    Some((id, done))
}
