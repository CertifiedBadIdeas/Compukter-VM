/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Bounded reuse of type checks, values and field locations within a native invocation.
use super::*;
use crate::execution::{image::ExecutionImage, layout::RuntimeTypeLayout};
use cranelift_codegen::ir::{Block, StackSlotData, StackSlotKind};
use std::collections::{btree_map::Entry, BTreeMap};
mod objects;
use objects::ObjectSet;
use std::mem::{offset_of, size_of};
// Up to 3.5 KiB for Memo and 512 bytes per assignment kind, shared by
// all inlined callees and cleared on entry to the native invocation.
// A collision evicts an entry. Only the full tag can authorize reuse.
const BANKS: usize = 7;
const ENTRIES: usize = 64;
const STRIDE: usize = 8;

#[derive(Clone, Copy)]
pub(super) struct Layout {
    owner: u32,
    shared_cast: bool,
    get: u32,
    nullable: bool,
    offset: u32,
    bytes: u32,
}

pub(super) type Layouts = BTreeMap<u32, Layout>;

// A checked full-width load and store require the same field layout.
// A reference store additionally checks the assigned value.
fn field_get(op: Operation) -> Option<u32> {
    match op.opcode {
        201..=204 | 207 => Some(op.opcode),
        209..=212 | 215 => Some(op.opcode - FIELD_SET + FIELD_GET),
        _ => None,
    }
}

impl Layout {
    fn resolve(image: &ExecutionImage, op: Operation) -> Option<Self> {
        let get = field_get(op)?;
        let field = image.code().fields.get(op.rhs as usize)?;
        let RuntimeTypeLayout::Object(layout) = image.type_layout(field.owner)? else {
            return None;
        };
        let offset = field.offset?;
        // Cranelift load/store displacements are signed 32-bit values.
        if get != FIELD_GET + u32::from(field.value_type.kind)
            || offset > i32::MAX as u32
            || offset.checked_add(reads::read_type(get)?.bytes())? > layout.payload_bytes
        {
            return None;
        }
        let owner = image.type_id(field.owner)?;
        Some(Self {
            owner,
            shared_cast: image
                .code()
                .jit
                .get()
                .is_some_and(|jit| jit.diverse_cast(owner)),
            nullable: field.value_type.nullable,
            get,
            offset,
            bytes: layout.payload_bytes,
        })
    }
}

pub(super) fn shared_cast_bytes(layouts: &Layouts, owner: u32) -> Option<u32> {
    layouts
        .values()
        .find(|f| f.owner == owner && f.shared_cast)
        .map(|f| f.bytes)
}

pub(super) fn declaring_type(layouts: &Layouts, op: Operation) -> Option<u32> {
    let get = field_get(op)?;
    layouts
        .get(&op.rhs)
        .filter(|f| f.get == get)
        .map(|f| f.owner)
}

// Prepared IDs can be duplicated. Only verified, non-overlapping byte
// ranges prove disjointness even when two receiver slots alias.
pub(super) fn disjoint(layouts: &Layouts, code: u32, id: u32, store: Operation) -> bool {
    let Some(read) = layouts.get(&id).filter(|f| f.get == code) else {
        return false;
    };
    let Some(write) = layouts
        .get(&store.rhs)
        .filter(|f| Some(f.get) == field_get(store))
    else {
        return false;
    };
    let end = |field: &Layout| {
        field.offset + reads::read_type(field.get).expect("verified field").bytes()
    };
    end(read) <= write.offset || end(write) <= read.offset
}

impl Plan {
    // Capture only verified descriptors, never a borrow of the image in a
    // queued job. All inlined bodies use the same prepared field IDs.
    pub(super) fn note_layouts(&mut self, image: &ExecutionImage) {
        let mut fields = Layouts::new();
        self.collect_layouts(image, &mut fields);
        let mut counts = BTreeMap::new();
        for field in fields.values() {
            *counts.entry(field.owner).or_insert(0) += 1;
        }
        fields.retain(|_, field| counts[&field.owner] > 1);
        self.layouts = fields;
    }

    fn collect_layouts(&self, image: &ExecutionImage, fields: &mut Layouts) {
        for &op in self.ops.iter().filter(|&&op| field_get(op).is_some()) {
            if let Entry::Vacant(slot) = fields.entry(op.rhs) {
                if let Some(layout) = Layout::resolve(image, op) {
                    slot.insert(layout);
                }
            }
        }
        for call in self.calls.iter().flat_map(inline::Call::targets) {
            call.body.collect_layouts(image, fields);
        }
    }
}

pub(super) struct Memo {
    layouts: Layouts,
    base: Value,
    keys: Vec<Key>,
    // Declaring type ID to minimum payload size for shared cast/field banks.
    shared: BTreeMap<u32, u32>,
    mutable: bool,
}
pub(super) struct Probe<'a> {
    pub available: usize,
    pub assignment: Option<&'a Assignment>,
    pub source: Option<Value>,
    pub export: bool,
    pub non_null: bool,
}

enum Lookup {
    Direct { receiver: Value, address: Value },
    Shared(ObjectSet),
    Forwarded,
}

pub(super) struct Miss {
    lookup: Lookup,
    done: Block,
    pub site: Option<usize>,
    layout: Option<Layout>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Cast(u32),
    Test(u32),
    Value(u32, u32),
    Field(u32, u32),
    Object(u32),
}

impl Key {
    fn for_op(op: Operation, mutable: bool, layouts: &Layouts) -> Option<Self> {
        if let Some(get) = field_get(op) {
            if let Some(layout) = layouts.get(&op.rhs).filter(|f| f.get == get) {
                return Some(Self::Object(layout.owner));
            }
            if mutable {
                return Some(Self::Field(get, op.rhs));
            }
        }
        Some(match op.opcode {
            // Null never hits. Successful casts of non-null references agree.
            CAST | CAST_NONNULL => Self::Cast(op.rhs),
            // Negative tests must not supply a proof for a cast.
            IS_TYPE => Self::Test(op.rhs),
            201 | 203 | 207 if !mutable => Self::Value(op.opcode, op.rhs),
            _ => return None,
        })
    }
}

fn collect(
    plan: &Plan,
    layouts: &Layouts,
    keys: &mut Vec<Key>,
    shared: &mut BTreeMap<u32, u32>,
    mutable: bool,
    stores_only: bool,
) {
    for &op in &plan.ops {
        if stores_only && op.opcode != FIELD_SET + 7 {
            continue;
        }
        if let Some(mut k) = Key::for_op(op, mutable, layouts) {
            if let Key::Cast(owner) = k {
                if let Some(bytes) = shared_cast_bytes(layouts, owner) {
                    shared.insert(owner, bytes);
                    k = Key::Object(owner);
                }
            }
            if keys.len() < BANKS && !keys.contains(&k) {
                keys.push(k);
            }
        }
    }
    for call in plan.calls.iter().flat_map(inline::Call::targets) {
        collect(&call.body, layouts, keys, shared, mutable, stores_only);
    }
}

impl Memo {
    // Mutable entries always keep span slots live for the loop preheader.
    pub(super) fn caches_values(&self) -> bool {
        !self.mutable
    }

    pub(super) fn new(
        plan: &mut Plan,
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
            || (plan.layouts.is_empty()
                && !(helpers.contains_key(&CAST_NONNULL)
                    || helpers.contains_key(&IS_TYPE)
                    || helpers.contains_key(&(FIELD_SET + 7))
                    || helpers.contains_key(&(ARRAY_STORE + 7))))
        {
            return None;
        }
        let mut keys = Vec::new();
        let mut shared = BTreeMap::new();
        // An assignment proof requires a location hit as well. Reserve
        // layouts of reference stores before filling the remaining banks.
        if helpers.contains_key(&(FIELD_SET + 7)) {
            collect(plan, &plan.layouts, &mut keys, &mut shared, mutable, true);
        }
        collect(plan, &plan.layouts, &mut keys, &mut shared, mutable, false);
        if keys.is_empty() {
            return None;
        }
        let size = keys.len() * ENTRIES * STRIDE;
        let base = table(b, module, size);
        Some(Self {
            base,
            keys,
            shared,
            layouts: std::mem::take(&mut plan.layouts),
            mutable,
        })
    }

    pub(super) fn probe(
        &self,
        b: &mut FunctionBuilder<'_>,
        frame: slots::Operands<'_>,
        opaque: Value,
        op: Operation,
        probe: Probe<'_>,
    ) -> Option<Miss> {
        let Probe {
            available,
            assignment,
            source,
            export,
            non_null,
        } = probe;
        let k = Key::for_op(op, self.mutable, &self.layouts)?;
        let layout = matches!(k, Key::Object(_)).then(|| self.layouts[&op.rhs]);

        if let Some(offset) = source.filter(|_| layout.is_some() && op.opcode != FIELD_SET + 7) {
            // Zero signals that the earlier checked helper could not publish
            // a complete span. Fall back at this operation's own PC.
            let (miss, done) = paths(b, offset);
            emit_field(b, frame, opaque, op, offset, layout, miss);
            b.ins().jump(done, &[]);
            b.switch_to_block(miss);
            return Some(Miss {
                lookup: Lookup::Forwarded,
                done,
                site: None,
                layout: None,
            });
        }
        // A shared bank can validate a cast from a field and vice versa,
        // even at a join with no single dominating source.
        let shared = match k {
            Key::Cast(owner) | Key::Object(owner) => {
                self.shared.get(&owner).map(|&bytes| (owner, bytes))
            }
            _ => None,
        };
        let key = shared.map_or(k, |(owner, _)| Key::Object(owner));
        let bank = self.keys.iter().position(|&x| x == key)?;
        let site = if matches!(key, Key::Field(..) | Key::Object(_)) {
            if available >= reads::SLOTS {
                return None;
            }
            Some(available)
        } else {
            None
        };
        let receiver = frame.read(b, types::I32, op.lhs);
        let bank = b
            .ins()
            .iadd_imm_s(self.base, (bank * ENTRIES * STRIDE) as i64);
        if let Some((_, bytes)) = shared {
            let required = if op.opcode == FIELD_SET + 7 {
                Some(assignment?.hit)
            } else {
                None
            };
            let (page, miss, done) = ObjectSet::probe(b, bank, receiver, bytes, required);
            let cast = layout.is_none();
            if cast {
                frame.write(b, op.dst, receiver);
            }
            if !cast || export {
                let offset = page.payload(b);
                if !cast {
                    emit_field(b, frame, opaque, op, offset, layout, miss);
                }
                if export {
                    b.append_block_param(done, types::I32);
                    b.ins().jump(done, &[offset.into()]);
                } else {
                    b.ins().jump(done, &[]);
                }
            } else {
                b.ins().jump(done, &[]);
            }
            b.switch_to_block(miss);
            return Some(Miss {
                lookup: Lookup::Shared(page),
                done,
                site,
                layout,
            });
        }
        let address = entry(b, bank, receiver);
        let known = load(b, address, types::I32, 0);
        let same = b.ins().icmp(IntCC::Equal, receiver, known);
        let mut matched = if non_null {
            same
        } else {
            let valid = b.ins().icmp_imm_s(IntCC::NotEqual, known, 0);
            b.ins().band(same, valid)
        };
        if op.opcode == FIELD_SET + 7 {
            matched = b.ins().band(matched, assignment?.hit);
        }
        let (miss, done) = paths(b, matched);
        let mut forwarded = None;
        if site.is_some() {
            let offset = load(b, address, types::I32, 4);
            emit_field(b, frame, opaque, op, offset, layout, miss);
            if export && layout.is_some() {
                b.append_block_param(done, types::I32);
                forwarded = Some(offset);
            }
        } else {
            let value = if matches!(k, Key::Cast(_)) {
                receiver
            } else {
                load(b, address, types::I32, 4)
            };
            frame.write(b, op.dst, value);
        }
        if let Some(offset) = forwarded {
            b.ins().jump(done, &[offset.into()]);
        } else {
            b.ins().jump(done, &[]);
        }
        b.switch_to_block(miss);
        Some(Miss {
            lookup: Lookup::Direct { receiver, address },
            done,
            site,
            layout,
        })
    }
}

fn paths(b: &mut FunctionBuilder<'_>, matched: Value) -> (Block, Block) {
    let hit = b.create_block();
    let miss = b.create_block();
    let done = b.create_block();
    b.ins().brif(matched, hit, &[], miss, &[]);
    b.switch_to_block(hit);
    (miss, done)
}

fn emit_field(
    b: &mut FunctionBuilder<'_>,
    frame: slots::Operands<'_>,
    opaque: Value,
    op: Operation,
    offset: Value,
    layout: Option<Layout>,
    miss: Block,
) {
    let ty = field_get(op)
        .and_then(reads::read_type)
        .expect("full-width field");
    // Reload the current arena base. Even a proven receiver must see
    // aliased writes and cannot retain a pointer across a helper.
    let displacement = layout.map_or(0, |f| f.offset);
    let field = reads::payload_at(b, opaque, offset);
    if op.opcode > FIELD_SET {
        let value = frame.read(b, ty, op.dst);
        store(b, field, displacement, value);
    } else {
        let value = load(b, field, ty, displacement);
        if op.opcode == FIELD_GET + 7 && !layout.is_some_and(|field| field.nullable) {
            // An alias may have stored null since validation.
            let present = b.create_block();
            b.ins().brif(value, present, &[], miss, &[]);
            b.switch_to_block(present);
        }
        frame.write(b, op.dst, value);
    }
}

impl Miss {
    pub(super) fn fill(
        self,
        b: &mut FunctionBuilder<'_>,
        base: Value,
        opaque: Value,
        dst: u32,
    ) -> Option<Value> {
        let (address, receiver) = match self.lookup {
            Lookup::Shared(page) => {
                let start = page.fill(
                    b,
                    opaque,
                    self.site.expect("checked object span"),
                    self.layout.map_or(0, |f| f.offset),
                );
                let result = b.block_params(self.done).first().copied();
                if result.is_some() {
                    b.ins().jump(self.done, &[start.into()]);
                } else {
                    b.ins().jump(self.done, &[]);
                }
                b.switch_to_block(self.done);
                return result;
            }
            Lookup::Direct { address, receiver } => (address, receiver),
            Lookup::Forwarded => {
                b.ins().jump(self.done, &[]);
                b.switch_to_block(self.done);
                return None;
            }
        };
        let (tag, value) = if let Some(id) = self.site {
            // Both words must come from the same successfully checked span.
            // A fallback that published no layout must never create a proof.
            let slot = (offset_of!(HeapContext<'_, '_>, spans) + id * size_of::<SpanSlot>()) as u32;
            let tag = load(
                b,
                opaque,
                types::I32,
                slot + offset_of!(SpanSlot, receiver) as u32,
            );
            let start = load(
                b,
                opaque,
                types::I32,
                slot + offset_of!(SpanSlot, offset) as u32,
            );
            if let Some(layout) = self.layout {
                // A proof for one field covers its siblings only if the
                // actual object spans the entire declared owner layout.
                let bytes = load(
                    b,
                    opaque,
                    types::I32,
                    slot + offset_of!(SpanSlot, length) as u32,
                );
                let fits = b.ins().icmp_imm_s(
                    IntCC::UnsignedGreaterThanOrEqual,
                    bytes,
                    i64::from(layout.bytes),
                );
                let zero = b.ins().iconst(types::I32, 0);
                let tag = b.ins().select(fits, tag, zero);
                let object = b.ins().iadd_imm_s(start, -i64::from(layout.offset));
                (tag, object)
            } else {
                (tag, start)
            }
        } else {
            (receiver, load(b, base, types::I32, dst))
        };
        store(b, address, 0, tag);
        store(b, address, 4, value);
        let result = b.block_params(self.done).first().copied();
        if result.is_some() {
            // A general helper can succeed without updating the site. Never
            // forward a stale offset from a different receiver.
            // The field operation just succeeded, so receiver cannot be zero.
            let matched = b.ins().icmp(IntCC::Equal, tag, receiver);
            let zero = b.ins().iconst(types::I32, 0);
            let offset = b.ins().select(matched, value, zero);
            b.ins().jump(self.done, &[offset.into()]);
        } else {
            b.ins().jump(self.done, &[]);
        }
        b.switch_to_block(self.done);
        result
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
        frame: slots::Operands<'_>,
        op: Operation,
        site: usize,
    ) -> Option<Assignment> {
        if site >= reads::SLOTS {
            return None;
        }
        let (bank, target) = match op.opcode {
            215 => (self.fields?, b.ins().iconst(types::I32, site as i64 + 1)),
            231 => (self.arrays?, frame.read(b, types::I32, op.lhs)),
            _ => return None,
        };
        let value = frame.read(b, types::I32, op.dst);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::fixtures;

    #[test]
    fn only_the_verified_field_kind_can_use_an_owner_bank() {
        let image =
            ExecutionImage::admit(fixtures::two_fields_artifact(false), fixtures::profile())
                .unwrap();
        let read = Operation {
            opcode: FIELD_GET + 1,
            dst: 4,
            lhs: 0,
            rhs: 0,
        };
        let layout = Layout::resolve(&image, read).unwrap();
        let layouts = Layouts::from([(0, layout)]);
        assert!(matches!(
            Key::for_op(read, false, &layouts),
            Some(Key::Object(_))
        ));
        for op in [
            Operation {
                opcode: FIELD_GET + 2,
                ..read
            },
            Operation {
                opcode: FIELD_SET + 7,
                ..read
            },
            Operation {
                rhs: u32::MAX,
                ..read
            },
        ] {
            assert!(Layout::resolve(&image, op).is_none());
            assert!(!matches!(
                Key::for_op(op, true, &layouts),
                Some(Key::Object(_))
            ));
        }
    }
}
