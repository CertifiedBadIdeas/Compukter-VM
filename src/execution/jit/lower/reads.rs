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

pub(super) fn read_type(opcode: u32) -> Option<Type> {
    Some(match opcode & 0xffff {
        201 | 203 | 207 | 217 | 219 | 223 | ARRAY_LENGTH => types::I32,
        202 | 204 | 218 | 220 => types::I64,
        _ => return None,
    })
}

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
    reserved: Option<usize>,
) -> Option<(usize, Block)> {
    if !region
        || (reserved.is_none() && *next >= SLOTS)
        || !cfg!(all(target_endian = "little", target_pointer_width = "64"))
    {
        return None;
    }
    let opcode = op.opcode & 0xffff;
    let ty = read_type(opcode)?;
    let id = reserved.unwrap_or_else(|| {
        let id = *next;
        *next += 1;
        id
    });
    let receiver = load(b, base, types::I32, op.lhs);
    let index =
        (opcode > ARRAY_LOAD && opcode < ARRAY_STORE).then(|| load(b, base, types::I32, op.rhs));
    let miss = b.create_block();
    let done = b.create_block();
    let value = Read { id, op, ty }.hit(b, opaque, receiver, index, miss);
    store(b, base, op.dst, value);
    b.ins().jump(done, &[]);
    b.switch_to_block(miss);
    Some((id, done))
}

pub(super) struct Read {
    pub id: usize,
    pub op: Operation,
    pub ty: Type,
}

impl Read {
    pub(super) fn hit(
        self,
        b: &mut FunctionBuilder<'_>,
        opaque: Value,
        receiver: Value,
        index: Option<Value>,
        miss: Block,
    ) -> Value {
        let Self { id, op, ty } = self;
        let opcode = op.opcode & 0xffff;
        assert_eq!(index.is_some(), opcode > ARRAY_LOAD && opcode < ARRAY_STORE);
        let slot = (offset_of!(HeapContext<'_, '_>, reads) + id * size_of::<ReadSlot>()) as u32;
        let known = load(
            b,
            opaque,
            types::I32,
            slot + offset_of!(ReadSlot, receiver) as u32,
        );
        let same = b.ins().icmp(IntCC::Equal, receiver, known);
        let live = b.ins().icmp_imm_s(IntCC::NotEqual, known, 0);
        let mut valid = b.ins().band(same, live);
        let length = load(
            b,
            opaque,
            types::I32,
            slot + offset_of!(ReadSlot, length) as u32,
        );
        if let Some(i) = index {
            let inside = b.ins().icmp(IntCC::UnsignedLessThan, i, length);
            valid = b.ins().band(valid, inside);
        }
        let hit = b.create_block();

        b.ins().brif(valid, hit, &[], miss, &[]);
        b.switch_to_block(hit);
        let value = if op.opcode == ARRAY_LENGTH {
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
        value
    }
}

/// A validated slot is invariant across iterations without any stores,
/// helper calls, or change of receiver. The index guard stays in the loop.
pub(super) struct IntSpan {
    data: Value,
    length: Value,
    pub valid: Value,
}

impl IntSpan {
    pub(super) fn prepare(
        b: &mut FunctionBuilder<'_>,
        emitter: &mut Emitter<'_>,
        pc: usize,
        receiver: Value,
    ) -> Self {
        let op = emitter.plan.ops[pc];
        assert_eq!(op.opcode, ARRAY_LOAD + 1);
        let id = *emitter.next_read;
        assert!(id < SLOTS && emitter.reserved_read.is_none());
        *emitter.next_read += 1;
        emitter.reserved_read = Some((pc, id));
        let slot = (offset_of!(HeapContext<'_, '_>, reads) + id * size_of::<ReadSlot>()) as u32;
        let known = load(
            b,
            emitter.opaque,
            types::I32,
            slot + offset_of!(ReadSlot, receiver) as u32,
        );
        let live = b.ins().icmp_imm_s(IntCC::NotEqual, known, 0);
        let same = b.ins().icmp(IntCC::Equal, receiver, known);
        let valid = b.ins().band(live, same);
        let length = load(
            b,
            emitter.opaque,
            types::I32,
            slot + offset_of!(ReadSlot, length) as u32,
        );
        let data = load(
            b,
            emitter.opaque,
            types::I64,
            slot + offset_of!(ReadSlot, data) as u32,
        );
        Self {
            data,
            length,
            valid,
        }
    }

    pub(super) fn window(
        &self,
        b: &mut FunctionBuilder<'_>,
        index: Value,
        count: i64,
        slow: Block,
    ) -> (Value, Value, Value) {
        let Self { data, length, .. } = *self;
        // Reject negative indices by zero extension. Widen before adding so
        // wraparound cannot turn an oversized index into a valid window.
        let first = b.ins().uextend(types::I64, index);
        let end = b.ins().iadd_imm_s(first, count);
        let bound = b.ins().sextend(types::I64, length);
        let inside = b.ins().icmp(IntCC::SignedLessThanOrEqual, end, bound);
        let hit = b.create_block();
        b.ins().brif(inside, hit, &[], slow, &[]);
        b.switch_to_block(hit);
        let delta = b.ins().imul_imm_s(first, 4);
        let addr = b.ins().iadd(data, delta);
        let next = b.ins().ireduce(types::I32, end);
        (addr, next, length)
    }
}
