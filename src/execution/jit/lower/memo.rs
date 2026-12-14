/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Bounded value reuse for repeated unary reads inside one native invocation.
use super::*;
use cranelift_codegen::ir::{Block, StackSlotData, StackSlotKind};
// At most 3.5 KiB per invocation, shared by all inlined callees.
// A collision evicts an entry. Only the full tag can authorize reuse.
const BANKS: usize = 7;
const ENTRIES: usize = 64;
const STRIDE: usize = 8;
pub(super) struct Memo {
    base: Value,
    keys: Vec<(u32, u32)>,
}
pub(super) struct Miss {
    receiver: Value,
    address: Value,
    done: Block,
}

fn key(op: Operation) -> Option<(u32, u32)> {
    match op.opcode {
        // Both casts have identical behavior for non-null objects. Zero
        // is the invalid tag, so a nullable cast can never authorize null.
        CAST | CAST_NONNULL => Some((CAST, op.rhs)),
        // An is-test also caches negative results. Never let a failed
        // test supply the proof for a cast to the same target type.
        IS_TYPE | 201 | 203 | 207 => Some((op.opcode, op.rhs)),
        _ => None,
    }
}

fn collect(plan: &Plan, keys: &mut Vec<(u32, u32)>) {
    for &op in &plan.ops {
        if let Some(k) = key(op) {
            if keys.len() < BANKS && !keys.contains(&k) {
                keys.push(k);
            }
        }
    }
    for call in plan.calls.iter().flat_map(inline::Call::targets) {
        collect(&call.body, keys);
    }
}

impl Memo {
    pub(super) fn new(
        plan: &Plan,
        b: &mut FunctionBuilder<'_>,
        module: &JITModule,
        helpers: &std::collections::BTreeMap<u32, cranelift_module::FuncId>,
    ) -> Option<Self> {
        // The helper set covers nested calls too. No store, allocation, GC or
        // host boundary is possible in the admitted read-only graph.
        // A straight-line fragment that exits before a branch cannot revisit
        // its sites. Clearing a table there costs more than checking the reads.
        if plan.region.is_empty()
            || (plan.region.len() == 1 && !matches!(plan.ops.last()?.opcode, BRANCH | JUMP))
            || !cfg!(all(target_endian = "little", target_pointer_width = "64"))
            || !(helpers.contains_key(&CAST_NONNULL) || helpers.contains_key(&IS_TYPE))
            || !read_only(helpers)
        {
            return None;
        }
        let mut keys = Vec::new();
        collect(plan, &mut keys);
        let size = keys.len() * ENTRIES * STRIDE;
        let slot = b.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            size as u32,
            3,
        ));
        let base = b.ins().stack_addr(types::I64, slot, 0);
        let count = b.ins().iconst(types::I64, size as i64);
        let zero = b.ins().iconst(types::I8, 0);
        b.call_memset(module.target_config(), base, zero, count);
        Some(Self { base, keys })
    }

    pub(super) fn probe(
        &self,
        b: &mut FunctionBuilder<'_>,
        base: Value,
        op: Operation,
    ) -> Option<Miss> {
        let k = key(op)?;
        let bank = self.keys.iter().position(|&x| x == k)?;
        let receiver = load(b, base, types::I32, op.lhs);
        let low = b.ins().ushr_imm_s(receiver, 4);
        let high = b.ins().ushr_imm_s(low, ENTRIES.ilog2() as i64);
        let mixed = b.ins().bxor(low, high);
        let index = b.ins().band_imm_s(mixed, (ENTRIES - 1) as i64);
        let offset = b.ins().imul_imm_s(index, STRIDE as i64);
        let offset = b.ins().uextend(types::I64, offset);
        let bank = b
            .ins()
            .iadd_imm_s(self.base, (bank * ENTRIES * STRIDE) as i64);
        let address = b.ins().iadd(bank, offset);
        let known = load(b, address, types::I32, 0);
        let same = b.ins().icmp(IntCC::Equal, receiver, known);
        let valid = b.ins().icmp_imm_s(IntCC::NotEqual, known, 0);
        let matched = b.ins().band(same, valid);
        let hit = b.create_block();
        let miss = b.create_block();
        let done = b.create_block();
        b.ins().brif(matched, hit, &[], miss, &[]);
        b.switch_to_block(hit);
        let value = if k.0 == CAST {
            receiver
        } else {
            load(b, address, types::I32, 4)
        };
        store(b, base, op.dst, value);
        b.ins().jump(done, &[]);
        b.switch_to_block(miss);
        Some(Miss {
            receiver,
            address,
            done,
        })
    }
}
impl Miss {
    pub(super) fn fill(self, b: &mut FunctionBuilder<'_>, base: Value, dst: u32) {
        let value = load(b, base, types::I32, dst);
        store(b, self.address, 0, self.receiver);
        store(b, self.address, 4, value);
        b.ins().jump(self.done, &[]);
        b.switch_to_block(self.done);
    }
}
