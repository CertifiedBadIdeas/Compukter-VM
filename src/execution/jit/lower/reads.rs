/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Guarded accesses of spans previously validated at the same static site.
use super::*;
use cranelift_codegen::ir::Block;
use std::mem::{offset_of, size_of};

pub(super) const SLOTS: usize = 24;

pub(super) fn read_type(opcode: u32) -> Option<Type> {
    Some(match opcode & 0xffff {
        201 | 203 | 207 | 217 | 219 | 223 | ARRAY_LENGTH => types::I32,
        202 | 204 | 218 | 220 => types::I64,
        _ => return None,
    })
}

pub(super) struct Checks<'a> {
    pub checked_index: bool,
    pub assignment: Option<&'a memo::Assignment>,
}

/// Emit a fast branch to `done`, leaving the builder in the checked slow path.
/// Each site has one immutable opcode, width and (for fields) field ID. The
/// slot counter is shared by the whole graph, including nested inline calls.
pub(super) fn emit(
    b: &mut FunctionBuilder<'_>,
    frame: slots::Operands<'_>,
    opaque: Value,
    op: Operation,
    next: &mut usize,
    checks: Checks<'_>,
    reserved: Option<usize>,
) -> Option<(usize, Block)> {
    if (reserved.is_none() && *next >= SLOTS)
        || !cfg!(all(target_endian = "little", target_pointer_width = "64"))
    {
        return None;
    }
    let opcode = op.opcode & 0xffff;
    if matches!(opcode, 215 | 231) && checks.assignment.is_none() {
        return None;
    }
    let write = matches!(opcode, 209..=212 | 215 | 225..=228 | 231);
    let ty = match opcode {
        209 | 211 | 215 | 225 | 227 | 231 => types::I32,
        210 | 212 | 226 | 228 => types::I64,
        _ => read_type(opcode)?,
    };
    let id = reserved.unwrap_or_else(|| {
        let id = *next;
        *next += 1;
        id
    });
    let receiver = frame.read(b, types::I32, op.lhs);
    let index =
        (opcode > ARRAY_LOAD && opcode < ARRAY_LENGTH).then(|| frame.read(b, types::I32, op.rhs));
    let miss = b.create_block();
    let done = b.create_block();
    let access = Access {
        id,
        op,
        ty,
        checked_index: checks.checked_index,
    };
    if write {
        let address = access.locate(b, opaque, receiver, index, miss);
        let value = frame.read(b, ty, op.dst);
        if let Some(check) = checks.assignment {
            let ready = b.create_block();
            b.ins().brif(check.hit, ready, &[], miss, &[]);
            b.switch_to_block(ready);
        }
        store(b, address, 0, value);
    } else {
        let value = access.hit(b, opaque, receiver, index, miss);
        frame.write(b, op.dst, value);
    }
    b.ins().jump(done, &[]);
    b.switch_to_block(miss);
    Some((id, done))
}

pub(super) struct Access {
    pub id: usize,
    pub op: Operation,
    pub ty: Type,
    pub checked_index: bool,
}

fn payload(b: &mut FunctionBuilder<'_>, opaque: Value, slot: u32) -> Value {
    let offset = load(
        b,
        opaque,
        types::I32,
        slot + offset_of!(SpanSlot, offset) as u32,
    );
    payload_at(b, opaque, offset)
}

pub(super) fn payload_at(b: &mut FunctionBuilder<'_>, opaque: Value, offset: Value) -> Value {
    let base = load(
        b,
        opaque,
        types::I64,
        offset_of!(HeapContext<'_, '_>, arena) as u32,
    );
    let offset = b.ins().uextend(types::I64, offset);
    b.ins().iadd(base, offset)
}

impl Access {
    pub(super) fn hit(
        self,
        b: &mut FunctionBuilder<'_>,
        opaque: Value,
        receiver: Value,
        index: Option<Value>,
        miss: Block,
    ) -> Value {
        let Self { op, ty, .. } = self;
        let location = self.locate(b, opaque, receiver, index, miss);
        let value = if op.opcode == ARRAY_LENGTH {
            location
        } else {
            load(b, location, ty, 0)
        };

        if op.opcode & NON_NULL != 0 || op.opcode == FIELD_GET + 7 {
            // Another index or an alias write can expose a null. For fields
            // let the checked helper decide whether null is admissible.
            let present = b.create_block();
            b.ins().brif(value, present, &[], miss, &[]);
            b.switch_to_block(present);
        }
        value
    }
    fn locate(
        self,
        b: &mut FunctionBuilder<'_>,
        opaque: Value,
        receiver: Value,
        index: Option<Value>,
        miss: Block,
    ) -> Value {
        let Self {
            id,
            op,
            ty,
            checked_index,
        } = self;
        let opcode = op.opcode & 0xffff;
        assert_eq!(
            index.is_some(),
            opcode > ARRAY_LOAD && opcode < ARRAY_LENGTH
        );
        let slot = (offset_of!(HeapContext<'_, '_>, spans) + id * size_of::<SpanSlot>()) as u32;
        let known = load(
            b,
            opaque,
            types::I32,
            slot + offset_of!(SpanSlot, receiver) as u32,
        );
        let same = b.ins().icmp(IntCC::Equal, receiver, known);
        let live = b.ins().icmp_imm_s(IntCC::NotEqual, known, 0);
        let mut valid = b.ins().band(same, live);
        let length = load(
            b,
            opaque,
            types::I32,
            slot + offset_of!(SpanSlot, length) as u32,
        );
        if let Some(i) = index.filter(|_| !checked_index) {
            let inside = b.ins().icmp(IntCC::UnsignedLessThan, i, length);
            valid = b.ins().band(valid, inside);
        }
        let hit = b.create_block();

        b.ins().brif(valid, hit, &[], miss, &[]);
        b.switch_to_block(hit);
        if op.opcode == ARRAY_LENGTH {
            length
        } else {
            // An earlier successful access or an unsigned guard covers the
            // exact receiver and index. Still validate the current span above.
            let mut addr = payload(b, opaque, slot);
            if let Some(i) = index {
                let i = b.ins().uextend(types::I64, i);
                let delta = b.ins().imul_imm_s(i, i64::from(ty.bytes()));
                addr = b.ins().iadd(addr, delta);
            }
            addr
        }
    }
}

/// Layout is invariant across numeric stores. A single PC has a single
/// slot whether its checked body or its loop preheader is emitted first.
pub(super) struct Span {
    pub data: Value,
    pub length: Value,
    pub valid: Value,
}

impl Span {
    pub(super) fn prepare(
        b: &mut FunctionBuilder<'_>,
        emitter: &mut Emitter<'_>,
        pc: usize,
        receiver: Value,
    ) -> Self {
        let id = if let Some(&(_, id)) = emitter.span_sites.iter().find(|&&(at, _)| at == pc) {
            id
        } else {
            let id = *emitter.next_slot;
            assert!(id < SLOTS);
            *emitter.next_slot += 1;
            emitter.span_sites.push((pc, id));
            id
        };
        let slot = (offset_of!(HeapContext<'_, '_>, spans) + id * size_of::<SpanSlot>()) as u32;
        let known = load(
            b,
            emitter.opaque,
            types::I32,
            slot + offset_of!(SpanSlot, receiver) as u32,
        );
        let live = b.ins().icmp_imm_s(IntCC::NotEqual, known, 0);
        let same = b.ins().icmp(IntCC::Equal, receiver, known);
        let valid = b.ins().band(live, same);
        let length = load(
            b,
            emitter.opaque,
            types::I32,
            slot + offset_of!(SpanSlot, length) as u32,
        );
        let data = payload(b, emitter.opaque, slot);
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
        limit: Option<Value>,
        slow: Block,
    ) -> (Value, Value, Value) {
        let Self { data, length, .. } = *self;
        // Reject negative indices by zero extension. Widen before adding so
        // wraparound cannot turn an oversized index into a valid window.
        let first = b.ins().uextend(types::I64, index);
        let end = b.ins().iadd_imm_s(first, count);
        // The entire group must fit both bounds. Keep the logical limit for
        // the branch and scratch slot even when it exceeds physical length.
        let logical = limit.unwrap_or(length);
        let safe = limit.map_or(length, |n| b.ins().smin(length, n));
        let bound = b.ins().sextend(types::I64, safe);
        let inside = b.ins().icmp(IntCC::SignedLessThanOrEqual, end, bound);
        let hit = b.create_block();
        b.ins().brif(inside, hit, &[], slow, &[]);
        b.switch_to_block(hit);
        let delta = b.ins().imul_imm_s(first, 4);
        let addr = b.ins().iadd(data, delta);
        let next = b.ins().ireduce(types::I32, end);
        (addr, next, logical)
    }
}

/// A non-null receiver that passed this exact cast or dispatch check
/// cannot change class before allocation or GC ends the native call.
/// Only the full validated reference is re-used, never the object's data.
pub(super) struct TypeGuard {
    receiver: Value,
    offset: u32,
    done: Block,
}

impl TypeGuard {
    pub(super) fn reserve(next: &mut usize) -> Option<u32> {
        if *next >= SLOTS || !cfg!(all(target_endian = "little", target_pointer_width = "64")) {
            return None;
        }
        let offset = (offset_of!(HeapContext<'_, '_>, spans)
            + *next * size_of::<SpanSlot>()
            + offset_of!(SpanSlot, receiver)) as u32;
        *next += 1;
        Some(offset)
    }

    pub(super) fn probe(
        b: &mut FunctionBuilder<'_>,
        opaque: Value,
        next: &mut usize,
        receiver: Value,
        dest: Option<(slots::Operands<'_>, u32)>,
    ) -> Option<Self> {
        let offset = Self::reserve(next)?;
        let known = load(b, opaque, types::I32, offset);
        let same = b.ins().icmp(IntCC::Equal, receiver, known);
        let live = b.ins().icmp_imm_s(IntCC::NotEqual, known, 0);
        let hit = b.ins().band(same, live);
        let cached = b.create_block();
        let miss = b.create_block();
        let done = b.create_block();
        b.ins().brif(hit, cached, &[], miss, &[]);
        b.switch_to_block(cached);
        if let Some((frame, dst)) = dest {
            frame.write(b, dst, receiver);
        }
        b.ins().jump(done, &[]);
        b.switch_to_block(miss);
        Some(Self {
            receiver,
            offset,
            done,
        })
    }

    pub(super) fn accept(self, b: &mut FunctionBuilder<'_>, opaque: Value) {
        store(b, opaque, self.offset, self.receiver);
        b.ins().jump(self.done, &[]);
        b.switch_to_block(self.done);
    }
}
