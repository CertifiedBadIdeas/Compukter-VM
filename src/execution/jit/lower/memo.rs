/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Bounded reuse of type checks, values and field locations within a native invocation.
use super::*;
use cranelift_codegen::ir::{Block, StackSlotData, StackSlotKind};
use std::mem::{offset_of, size_of};
// Up to 3.5 KiB for Memo and 512 bytes per assignment kind, shared by
// all inlined callees and cleared on entry to the native invocation.
// A collision evicts an entry. Only the full tag can authorize reuse.
const BANKS: usize = 7;
const ENTRIES: usize = 64;
const STRIDE: usize = 8;
pub(super) struct Memo {
    base: Value,
    keys: Vec<Key>,
    mutable: bool,
}
pub(super) struct Miss {
    receiver: Value,
    address: Value,
    done: Block,
    pub site: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Cast(u32),
    Test(u32),
    Value(u32, u32),
    Field(u32, u32),
}

impl Key {
    fn for_op(op: Operation, mutable: bool) -> Option<Self> {
        Some(match op.opcode {
            // Null never hits. Successful casts of non-null references agree.
            CAST | CAST_NONNULL => Self::Cast(op.rhs),
            // Negative tests must not supply a proof for a cast.
            IS_TYPE => Self::Test(op.rhs),
            // A checked full-width numeric load and store require the same
            // layout. A reference store additionally checks the assigned value.
            201..=204 | 207 if mutable => Self::Field(op.opcode, op.rhs),
            209..=212 | 215 if mutable => Self::Field(op.opcode - FIELD_SET + FIELD_GET, op.rhs),
            201 | 203 | 207 if !mutable => Self::Value(op.opcode, op.rhs),
            _ => return None,
        })
    }
}

fn collect(plan: &Plan, keys: &mut Vec<Key>, mutable: bool, stores_only: bool) {
    for &op in &plan.ops {
        if stores_only && op.opcode != FIELD_SET + 7 {
            continue;
        }
        if let Some(k) = Key::for_op(op, mutable) {
            if keys.len() < BANKS && !keys.contains(&k) {
                keys.push(k);
            }
        }
    }
    for call in plan.calls.iter().flat_map(inline::Call::targets) {
        collect(&call.body, keys, mutable, stores_only);
    }
}

impl Memo {
    // Mutable entries always keep span slots live for the loop preheader.
    pub(super) fn caches_values(&self) -> bool {
        !self.mutable
    }

    pub(super) fn new(
        plan: &Plan,
        b: &mut FunctionBuilder<'_>,
        module: &JITModule,
        helpers: &std::collections::BTreeMap<u32, cranelift_module::FuncId>,
    ) -> Option<Self> {
        // Layout and type proofs survive stores, but payload values do not.
        // Include all inlined callees. Unknown effects disable the table.
        let mutable = !read_only(helpers);
        // Numeric array loops already have a checked preheader and do not
        // benefit from clearing a field table on every invocation.
        if mutable
            && (!helpers.keys().any(|&op| matches!(op, 209..=215 | 231))
                || !helpers
                    .keys()
                    .all(|&op| read_helper(op) || matches!(op, 209..=215 | 225..=231)))
        {
            return None;
        }
        // A straight-line fragment that exits before a branch cannot revisit
        // its sites. Clearing a table there costs more than checking the reads.
        if plan.region.is_empty()
            || (plan.region.len() == 1 && !matches!(plan.ops.last()?.opcode, BRANCH | JUMP))
            || !cfg!(all(target_endian = "little", target_pointer_width = "64"))
            || !(helpers.contains_key(&CAST_NONNULL)
                || helpers.contains_key(&IS_TYPE)
                || helpers.contains_key(&(FIELD_SET + 7))
                || helpers.contains_key(&(ARRAY_STORE + 7)))
        {
            return None;
        }
        let mut keys = Vec::new();
        // An assignment proof requires a location hit as well. Reserve
        // layouts of reference stores before filling the remaining banks.
        if helpers.contains_key(&(FIELD_SET + 7)) {
            collect(plan, &mut keys, mutable, true);
        }
        collect(plan, &mut keys, mutable, false);
        if keys.is_empty() {
            return None;
        }
        let size = keys.len() * ENTRIES * STRIDE;
        let base = table(b, module, size);
        Some(Self {
            base,
            keys,
            mutable,
        })
    }

    pub(super) fn probe(
        &self,
        b: &mut FunctionBuilder<'_>,
        base: Value,
        opaque: Value,
        op: Operation,
        available: usize,
        assignment: Option<&Assignment>,
    ) -> Option<Miss> {
        let k = Key::for_op(op, self.mutable)?;
        let bank = self.keys.iter().position(|&x| x == k)?;
        let site = if matches!(k, Key::Field(..)) {
            if available >= reads::SLOTS {
                return None;
            }
            Some(available)
        } else {
            None
        };
        let receiver = load(b, base, types::I32, op.lhs);
        let bank = b
            .ins()
            .iadd_imm_s(self.base, (bank * ENTRIES * STRIDE) as i64);
        let address = entry(b, bank, receiver);
        let known = load(b, address, types::I32, 0);
        let same = b.ins().icmp(IntCC::Equal, receiver, known);
        let valid = b.ins().icmp_imm_s(IntCC::NotEqual, known, 0);
        let mut matched = b.ins().band(same, valid);
        if op.opcode == FIELD_SET + 7 {
            matched = b.ins().band(matched, assignment?.hit);
        }
        let hit = b.create_block();
        let miss = b.create_block();
        let done = b.create_block();
        b.ins().brif(matched, hit, &[], miss, &[]);
        b.switch_to_block(hit);
        if let Key::Field(get, _) = k {
            let ty = reads::read_type(get).expect("full-width field");
            // Reload the current arena base. Never carry a raw pointer or
            // mutable payload across a helper, even on an exact tag hit.
            let offset = load(b, address, types::I32, 4);
            let field = reads::payload_at(b, opaque, offset);
            if op.opcode > FIELD_SET {
                let value = load(b, base, ty, op.dst);
                store(b, field, 0, value);
            } else {
                let value = load(b, field, ty, 0);
                if op.opcode == FIELD_GET + 7 {
                    // An alias may have stored null since validation.
                    let present = b.create_block();
                    b.ins().brif(value, present, &[], miss, &[]);
                    b.switch_to_block(present);
                }
                store(b, base, op.dst, value);
            }
        } else {
            let value = if matches!(k, Key::Cast(_)) {
                receiver
            } else {
                load(b, address, types::I32, 4)
            };
            store(b, base, op.dst, value);
        }
        b.ins().jump(done, &[]);
        b.switch_to_block(miss);
        Some(Miss {
            receiver,
            address,
            done,
            site,
        })
    }
}
impl Miss {
    pub(super) fn fill(self, b: &mut FunctionBuilder<'_>, base: Value, opaque: Value, dst: u32) {
        let (tag, value) = if let Some(id) = self.site {
            // Both words must come from the same successfully checked span.
            // A fallback that published no layout must never create a proof.
            let slot = (offset_of!(HeapContext<'_, '_>, spans) + id * size_of::<SpanSlot>()) as u32;
            (
                load(
                    b,
                    opaque,
                    types::I32,
                    slot + offset_of!(SpanSlot, receiver) as u32,
                ),
                load(
                    b,
                    opaque,
                    types::I32,
                    slot + offset_of!(SpanSlot, offset) as u32,
                ),
            )
        } else {
            (self.receiver, load(b, base, types::I32, dst))
        };
        store(b, self.address, 0, tag);
        store(b, self.address, 4, value);
        b.ins().jump(self.done, &[]);
        b.switch_to_block(self.done);
    }
}

fn table(b: &mut FunctionBuilder<'_>, module: &JITModule, size: usize) -> Value {
    let slot = b.create_sized_stack_slot(StackSlotData::new(
        StackSlotKind::ExplicitSlot,
        size as u32,
        3,
    ));
    let base = b.ins().stack_addr(types::I64, slot, 0);
    let count = b.ins().iconst(types::I64, size as i64);
    let zero = b.ins().iconst(types::I8, 0);
    b.call_memset(module.target_config(), base, zero, count);

    base
}

/// Each key contains the full assigned bits, including zero. The other
/// word is the fixed field site or the actual array reference. Separate
/// banks keep these two identity domains disjoint.
#[derive(Clone, Copy, Default)]
pub(super) struct Assignments {
    fields: Option<Value>,
    arrays: Option<Value>,
}

pub(super) struct Assignment {
    address: Value,
    target: Value,
    value: Value,
    pub(super) hit: Value,
}

impl Assignments {
    pub(super) fn new(
        plan: &Plan,
        b: &mut FunctionBuilder<'_>,
        module: &JITModule,
        helpers: &std::collections::BTreeMap<u32, cranelift_module::FuncId>,
    ) -> Self {
        if plan.region.is_empty()
            || !cfg!(all(target_endian = "little", target_pointer_width = "64"))
        {
            return Self::default();
        }
        let mut bank = |op| {
            helpers
                .contains_key(&op)
                .then(|| table(b, module, ENTRIES * STRIDE))
        };
        Self {
            fields: bank(FIELD_SET + 7),
            arrays: bank(ARRAY_STORE + 7),
        }
    }

    pub(super) fn probe(
        self,
        b: &mut FunctionBuilder<'_>,
        base: Value,
        op: Operation,
        site: usize,
    ) -> Option<Assignment> {
        if site >= reads::SLOTS {
            return None;
        }
        let (bank, target) = match op.opcode {
            215 => (self.fields?, b.ins().iconst(types::I32, site as i64 + 1)),
            231 => (self.arrays?, load(b, base, types::I32, op.lhs)),
            _ => return None,
        };
        let value = load(b, base, types::I32, op.dst);
        let address = entry(b, bank, value);
        let known = load(b, address, types::I32, 0);
        let accepted = load(b, address, types::I32, 4);
        let same_target = b.ins().icmp(IntCC::Equal, target, known);
        let same_value = b.ins().icmp(IntCC::Equal, value, accepted);
        let hit = b.ins().band(same_target, same_value);
        // Zero cannot be a field site. Array stores still check the nonzero
        // receiver and the index before computing a payload address.
        Some(Assignment {
            address,
            target,
            value,
            hit,
        })
    }
}

impl Assignment {
    pub(super) fn accept(self, b: &mut FunctionBuilder<'_>) {
        store(b, self.address, 0, self.target);
        store(b, self.address, 4, self.value);
    }
}

fn entry(b: &mut FunctionBuilder<'_>, bank: Value, receiver: Value) -> Value {
    let low = b.ins().ushr_imm_s(receiver, 4);
    let high = b.ins().ushr_imm_s(low, ENTRIES.ilog2() as i64);
    let mixed = b.ins().bxor(low, high);
    let index = b.ins().band_imm_s(mixed, (ENTRIES - 1) as i64);
    let offset = b.ins().imul_imm_s(index, STRIDE as i64);
    let offset = b.ins().uextend(types::I64, offset);

    b.ins().iadd(bank, offset)
}
