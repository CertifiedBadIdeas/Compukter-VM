/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Invocation-local storage proofs shared by casts and fields.
use super::*;

// Within one invocation all managed payloads have the same header bias.
// Each bank covers 32 interleaved sets of 64 possible aligned receivers.
// The last validated receiver supplies a fast full-tag check. A miss can
// still hit another bit in the same set. All bits outside the bit index
// must match, including the reference domain and alignment bits.
pub(super) struct ObjectSet {
    address: Value,
    receiver: Value,
    known: Value,
    bytes: u32,
}

impl ObjectSet {
    const SHIFT: u32 = crate::execution::layout::BLOCK_ALIGNMENT.ilog2();
    const SIZE: usize = 16;
    const COUNT: usize = ENTRIES * STRIDE / Self::SIZE;
    const BIT_SHIFT: u32 = Self::SHIFT + Self::COUNT.ilog2();

    fn mask(
        b: &mut FunctionBuilder<'_>,
        receiver: Value,
        known: Value,
        address: Value,
    ) -> (Value, Value) {
        let diff = b.ins().bxor(receiver, known);
        let tag = b.ins().band_imm_s(diff, !(63_i64 << Self::BIT_SHIFT));
        let same = b.ins().icmp_imm_s(IntCC::Equal, tag, 0);
        let bitmap = load(b, address, types::I64, 8);
        let empty = b.ins().iconst(types::I64, 0);
        let previous = b.ins().select(same, bitmap, empty);
        let index = b.ins().ushr_imm_s(receiver, i64::from(Self::BIT_SHIFT));
        // Cranelift masks the shift count to the low six bits for i64.
        let one = b.ins().iconst(types::I64, 1);
        let bit = b.ins().ishl(one, index);
        (previous, bit)
    }

    pub(super) fn probe(
        b: &mut FunctionBuilder<'_>,
        bank: Value,
        receiver: Value,
        bytes: u32,
        required: Option<Value>,
    ) -> (Self, Block, Block) {
        let unit = b.ins().ushr_imm_s(receiver, i64::from(Self::SHIFT));
        let index = b.ins().band_imm_s(unit, (Self::COUNT - 1) as i64);
        let offset = b.ins().imul_imm_s(index, Self::SIZE as i64);
        let offset = b.ins().uextend(types::I64, offset);
        let address = b.ins().iadd(bank, offset);
        let known = load(b, address, types::I32, 0);
        let same = b.ins().icmp(IntCC::Equal, receiver, known);
        let live = b.ins().icmp_imm_s(IntCC::NotEqual, known, 0);
        let fast = b.ins().band(same, live);
        let fast = required.map_or(fast, |ok| b.ins().band(fast, ok));
        let hit = b.create_block();
        let check = b.create_block();
        let miss = b.create_block();
        let done = b.create_block();
        b.set_cold_block(miss);
        b.ins().brif(fast, hit, &[], check, &[]);
        b.switch_to_block(check);
        let (previous, bit) = Self::mask(b, receiver, known, address);
        let matched = b.ins().band(previous, bit);
        let matched = b.ins().icmp_imm_s(IntCC::NotEqual, matched, 0);
        let matched = required.map_or(matched, |ok| b.ins().band(matched, ok));
        b.ins().brif(matched, hit, &[], miss, &[]);
        b.switch_to_block(hit);
        (
            Self {
                address,
                receiver,
                known,
                bytes,
            },
            miss,
            done,
        )
    }

    pub(super) fn payload(&self, b: &mut FunctionBuilder<'_>) -> Value {
        let bias = load(b, self.address, types::I32, 4);
        b.ins().iadd(self.receiver, bias)
    }

    pub(super) fn fill(
        self,
        b: &mut FunctionBuilder<'_>,
        opaque: Value,
        id: usize,
        displacement: u32,
    ) -> Value {
        let slot = (offset_of!(HeapContext<'_, '_>, spans) + id * size_of::<SpanSlot>()) as u32;
        let actual = load(
            b,
            opaque,
            types::I32,
            slot + offset_of!(SpanSlot, receiver) as u32,
        );
        let bytes = load(
            b,
            opaque,
            types::I32,
            slot + offset_of!(SpanSlot, length) as u32,
        );
        let start = load(
            b,
            opaque,
            types::I32,
            slot + offset_of!(SpanSlot, offset) as u32,
        );
        let same = b.ins().icmp(IntCC::Equal, actual, self.receiver);
        let valid = b.ins().icmp_imm_s(IntCC::NotEqual, actual, 0);
        let fits = b.ins().icmp_imm_s(
            IntCC::UnsignedGreaterThanOrEqual,
            bytes,
            i64::from(self.bytes),
        );
        let valid = b.ins().band(same, valid);
        let valid = b.ins().band(valid, fits);
        let skip = b.create_block();
        let write = b.create_block();
        b.append_block_param(skip, types::I32);
        let zero = b.ins().iconst(types::I32, 0);
        b.ins().brif(valid, write, &[], skip, &[zero.into()]);
        b.switch_to_block(write);
        let start = b.ins().iadd_imm_s(start, -i64::from(displacement));
        let bias = b.ins().isub(start, self.receiver);
        // Null checks can jump here directly from the full-tag hit.
        let (previous, bit) = Self::mask(b, self.receiver, self.known, self.address);
        let bits = b.ins().bor(previous, bit);
        store(b, self.address, 0, self.receiver);
        store(b, self.address, 4, bias);
        store(b, self.address, 8, bits);
        b.ins().jump(skip, &[start.into()]);
        b.switch_to_block(skip);
        b.block_params(skip)[0]
    }
}
