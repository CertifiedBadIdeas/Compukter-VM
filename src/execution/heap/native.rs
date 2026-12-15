/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Checked storage windows for the lifetime of a single native invocation.
use super::Heap;
use crate::execution::{
    frame::PreparedFrame,
    image::{ExecutionImage, ResolvedValueType},
    layout::{RuntimeTypeLayout, ValueWidth},
    machine::{
        prepared_execution::{execute_heap_opcode, runtime_value_matches},
        InstructionFailure,
    },
    prepared::{
        Operation, ARRAY_LENGTH, ARRAY_LOAD, ARRAY_STORE, CAST, CAST_NONNULL, FIELD_GET, FIELD_SET,
        NON_NULL,
    },
    value::{Ref32, RuntimeValue},
    TypeKey,
};

/// Layout proof for one static site in one invocation. Zero receiver
/// means invalid. Stores change payload bits but cannot move, resize or
/// retype live blocks. Keep offsets only, never a borrow across helpers.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(in crate::execution) struct SpanSlot {
    pub(in crate::execution) receiver: u32,
    // Element count for arrays, validated object payload bytes for fields.
    pub(in crate::execution) length: u32,
    pub(in crate::execution) offset: u32,
}

#[derive(Clone, Copy)]
struct Array {
    receiver: Ref32,
    start: u32,
    length: u32,
    element: ValueWidth,
    store_type: ResolvedValueType,
}

#[derive(Clone, Copy)]
struct Object {
    receiver: Ref32,
    owner: TypeKey,
    start: u32,
    capacity: u32,
}

// No allocation, GC, array resize, host interaction or safepoint is possible
// while this borrow lives. Slots contain only immutable metadata. Element
// contents are read from the current heap on every access, even through aliases.
pub(in crate::execution) struct NativeHeap<'a> {
    heap: &'a mut Heap,
    image: &'a ExecutionImage,
    objects: [Option<Object>; 2],
    arrays: [Option<Array>; 2],
}

impl<'a> NativeHeap<'a> {
    /// Reborrow the arena after each synchronous helper. Rust slices
    /// into it have expired before native code may touch payload bytes.
    pub(in crate::execution) fn arena_base(&mut self) -> *mut u8 {
        self.heap.arena.as_mut_ptr().cast()
    }

    pub(in crate::execution) fn new(heap: &'a mut Heap, image: &'a ExecutionImage) -> Self {
        Self {
            heap,
            image,
            objects: [None; 2],
            arrays: [None; 2],
        }
    }

    // A speculative target is valid only for this exact live class. A
    // different domain, invalid reference or mismatch takes normal dispatch.
    pub(in crate::execution) fn matches_receiver(&self, bits: u32, expected: u32) -> bool {
        Ref32::from_bits(bits).and_then(|r| self.heap.runtime_type(r)) == Some(expected)
    }

    #[inline]
    fn array(&mut self, receiver: Ref32) -> Option<Array> {
        let image = self.image;
        for entry in self.arrays.iter().flatten() {
            if entry.receiver == receiver {
                return Some(*entry);
            }
        }
        let block = self.heap.live_block(receiver).ok()?;
        let key = image.type_key(self.heap.read_type(block).ok()? as usize)?;
        let RuntimeTypeLayout::Array { element } = *image.type_layout(key)? else {
            return None;
        };
        let header = self.heap.payload_range(block, 0, 4).ok()?;
        let length = i32::from_le_bytes(self.heap.backing()[header].try_into().ok()?);
        let length = u32::try_from(length).ok()?;
        let bytes = length.checked_mul(element.bytes())?;
        let span = self.heap.payload_range(block, 8, bytes).ok()?;
        let entry = Array {
            receiver,
            start: span.start as u32,
            length,
            element,
            store_type: image.array_element_type(key)?,
        };
        self.arrays[1] = self.arrays[0];
        self.arrays[0] = Some(entry);
        Some(entry)
    }

    #[inline(always)]
    pub(in crate::execution) fn execute<const OP: u32>(
        &mut self,
        op: Operation,
        frame: &mut PreparedFrame<'_>,
        slot: Option<&mut SpanSlot>,
    ) -> Result<(), InstructionFailure> {
        // Decline before any mutation. The general helper preserves the exact
        // error order when a span, type or value cannot be validated here.
        // A cast can opportunistically supply a payload span. Failure to
        // prove storage says nothing about the cast itself (e.g. null or
        // image references). Preserve the ordinary cast and its exact traps.
        if matches!(OP, CAST | CAST_NONNULL) {
            if let Some(slot) = slot {
                *slot = SpanSlot::default();
                if self.try_object_cast(op, frame, slot).is_some() {
                    return Ok(());
                }
            }
            return execute_heap_opcode::<OP>(op, frame, self.image, self.heap);
        }
        let done = if OP < ARRAY_LOAD {
            self.try_field::<OP>(op, frame, slot)
        } else if OP & 0xffff <= ARRAY_LENGTH {
            self.try_array::<OP>(op, frame, slot)
        } else {
            None
        };
        if done.is_some() {
            return Ok(());
        }
        execute_heap_opcode::<OP>(op, frame, self.image, self.heap)
    }

    fn try_object_cast(
        &mut self,
        op: Operation,
        frame: &mut PreparedFrame<'_>,
        slot: &mut SpanSlot,
    ) -> Option<()> {
        let receiver = Ref32::from_bits(u32::from_le_bytes(frame.read(op.lhs).ok()?))?;
        let owner = self.image.type_key(op.rhs as usize)?;
        let object = self.object(receiver, owner)?;
        frame.write(op.dst, receiver.to_bits().to_le_bytes()).ok()?;
        *slot = SpanSlot {
            receiver: receiver.to_bits(),
            length: object.capacity,
            offset: object.start,
        };
        Some(())
    }

    #[inline]
    fn object(&mut self, receiver: Ref32, owner: TypeKey) -> Option<Object> {
        for entry in self.objects.iter().flatten() {
            if entry.receiver == receiver && entry.owner == owner {
                return Some(*entry);
            }
        }
        let block = self.heap.live_block(receiver).ok()?;
        let key = self
            .image
            .type_key(self.heap.read_type(block).ok()? as usize)?;
        if !self.image.is_assignable(key, owner) {
            return None;
        }
        let RuntimeTypeLayout::Object(layout) = self.image.type_layout(key)? else {
            return None;
        };
        let capacity = layout.payload_bytes;
        let span = self.heap.payload_range(block, 0, capacity).ok()?;
        let entry = Object {
            receiver,
            owner,
            start: span.start as u32,
            capacity,
        };
        self.objects[1] = self.objects[0];
        self.objects[0] = Some(entry);
        Some(entry)
    }

    #[inline]
    fn checked_reference(
        &self,
        frame: &PreparedFrame<'_>,
        src: u32,
        expected: ResolvedValueType,
    ) -> Option<u32> {
        let bits = u32::from_le_bytes(frame.read(src).ok()?);
        let value = Ref32::from_bits(bits).map_or(RuntimeValue::Null, RuntimeValue::Reference);
        runtime_value_matches(self.image, self.heap, value, expected).then_some(bits)
    }

    #[inline(always)]
    fn try_field<const OP: u32>(
        &mut self,
        op: Operation,
        frame: &mut PreparedFrame<'_>,
        slot: Option<&mut SpanSlot>,
    ) -> Option<()> {
        let store = OP > FIELD_SET;
        let kind = OP - if store { FIELD_SET } else { FIELD_GET };
        if !matches!(kind, 1..=4 | 7) {
            return None;
        }
        let field = *self.image.code().fields.get(op.rhs as usize)?;
        if kind != u32::from(field.value_type.kind) {
            return None;
        }
        let receiver = Ref32::from_bits(u32::from_le_bytes(frame.read(op.lhs).ok()?))?;
        let object = self.object(receiver, field.owner)?;
        let offset = field.offset?;
        let width = if matches!(kind, 2 | 4) { 8 } else { 4 };
        if offset.checked_add(width)? > object.capacity {
            return None;
        }
        let start = (object.start + offset) as usize;
        let range = start..start + width as usize;
        if store && kind == 7 {
            let value = self.checked_reference(frame, op.dst, field.value_type)?;
            self.heap.backing_mut()[range].copy_from_slice(&value.to_le_bytes());
        } else if store {
            let bytes = &mut self.heap.backing_mut()[range];
            if width == 4 {
                bytes.copy_from_slice(&frame.read::<4>(op.dst).ok()?);
            } else {
                bytes.copy_from_slice(&frame.read::<8>(op.dst).ok()?);
            }
        } else {
            let bytes = &self.heap.backing()[range];
            if width == 4 {
                let value: [u8; 4] = bytes.try_into().ok()?;
                if kind == 7 && !field.value_type.nullable && value == [0; 4] {
                    return None;
                }
                frame.write(op.dst, value).ok()?;
            } else {
                frame.write::<8>(op.dst, bytes.try_into().ok()?).ok()?;
            }
        }
        if let Some(slot) = slot {
            *slot = SpanSlot {
                receiver: receiver.to_bits(),
                length: object.capacity,
                offset: start as u32,
            };
        }
        Some(())
    }

    #[inline(always)]
    fn try_array<const OP: u32>(
        &mut self,
        op: Operation,
        frame: &mut PreparedFrame<'_>,
        slot: Option<&mut SpanSlot>,
    ) -> Option<()> {
        let opcode = OP & 0xffff;
        let bits = u32::from_le_bytes(frame.read(op.lhs).ok()?);
        let array = self.array(Ref32::from_bits(bits)?)?;
        if opcode == ARRAY_LENGTH {
            frame.write(op.dst, array.length.to_le_bytes()).ok()?;
            if let Some(slot) = slot {
                *slot = SpanSlot {
                    receiver: bits,
                    length: array.length,
                    offset: 0,
                };
            }
            return Some(());
        }
        let index = u32::from_le_bytes(frame.read(op.rhs).ok()?);
        if index >= array.length {
            return None;
        }
        // The entire span was checked on insertion, so this offset cannot
        // overflow and the element fits even for an unaligned packed array.
        let width = array.element.bytes();
        let start = (array.start + index * width) as usize;
        let range = start..start + width as usize;
        use ValueWidth::*;
        if opcode == ARRAY_STORE + 7 {
            if array.element != Ref {
                return None;
            }
            let value = self.checked_reference(frame, op.dst, array.store_type)?;
            self.heap.backing_mut()[range].copy_from_slice(&value.to_le_bytes());
            if let Some(slot) = slot {
                *slot = SpanSlot {
                    receiver: bits,
                    length: array.length,
                    offset: array.start,
                };
            }
            return Some(());
        }
        if opcode > ARRAY_STORE {
            let bytes = &mut self.heap.backing_mut()[range];
            let kind = opcode - ARRAY_STORE;
            if kind != u32::from(array.store_type.kind) {
                return None;
            }
            match (kind, array.element) {
                (1, I8 | U8 | I16 | U16 | I32) | (3, F32) => {
                    bytes.copy_from_slice(&frame.read::<4>(op.dst).ok()?[..width as usize]);
                }
                (5, Bool) | (6, Char) => {
                    let v = u32::from_le_bytes(frame.read(op.dst).ok()?);
                    if (kind == 5 && v > 1) || v > u32::from(u16::MAX) {
                        return None;
                    }
                    bytes.copy_from_slice(&v.to_le_bytes()[..width as usize]);
                }
                (2, I64) | (4, F64) => bytes.copy_from_slice(&frame.read::<8>(op.dst).ok()?),
                _ => return None,
            }
            // Only exact-width numeric elements permit an unchecked
            // byte copy after the receiver and bounds guards succeed.
            if matches!(
                (kind, array.element),
                (1, I32) | (2, I64) | (3, F32) | (4, F64)
            ) {
                if let Some(slot) = slot {
                    *slot = SpanSlot {
                        receiver: bits,
                        length: array.length,
                        offset: array.start,
                    };
                }
            }
            return Some(());
        }
        let bytes = &self.heap.backing()[range];
        // Packed elements need extension or canonicalization in the helper.
        let kind = opcode - ARRAY_LOAD;
        if matches!(
            (kind, array.element),
            (1, I32) | (2, I64) | (3, F32) | (4, F64) | (7, Ref)
        ) {
            if let Some(slot) = slot {
                *slot = SpanSlot {
                    receiver: bits,
                    length: array.length,
                    offset: array.start,
                };
            }
        }
        let value = match (kind, array.element) {
            (1, I8) => (bytes[0] as i8 as i32).to_le_bytes(),
            (1, U8) => u32::from(bytes[0]).to_le_bytes(),
            (1, I16) => i32::from(i16::from_le_bytes(bytes.try_into().ok()?)).to_le_bytes(),
            (5, Bool) => u32::from(bytes[0] != 0).to_le_bytes(),
            (1, U16) | (6, Char) => {
                u32::from(u16::from_le_bytes(bytes.try_into().ok()?)).to_le_bytes()
            }
            (1, I32) | (3, F32) => bytes.try_into().ok()?,
            (2, I64) | (4, F64) => return frame.write::<8>(op.dst, bytes.try_into().ok()?).ok(),
            (7, Ref) => {
                let value: [u8; 4] = bytes.try_into().ok()?;
                if OP & NON_NULL != 0 && value == [0; 4] {
                    return None;
                }
                value
            }
            _ => return None,
        };
        frame.write(op.dst, value).ok()
    }
}
