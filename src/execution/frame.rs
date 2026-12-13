/*
 * The Compukters Developers
 *
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     https://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

use crate::artifact::{FunctionValue, PhysicalAtom, ValueComponent};

use super::{
    error::VmFault,
    value::{Ref32, RuntimeValue},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ComponentLayout {
    pub offset: u32,
    pub atom: PhysicalAtom,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FrameValueAccess {
    kind: u8,
    component: Option<ComponentLayout>,
}

impl FrameValueAccess {
    // Candidate preparation already proves scalar kind and component width.
    #[cfg(feature = "execution-prototype")]
    pub(super) fn prepared_offset(self) -> Option<u32> {
        self.component.map(|component| component.offset)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ValueLayout {
    pub components: Box<[ComponentLayout]>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FrameLayout {
    pub byte_len: u32,
    pub alignment: u8,
    pub values: Box<[ValueLayout]>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SafepointMap {
    pub reference_offsets: Box<[u32]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FrameReservation {
    pub base: u32,
    pub byte_len: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PhysicalValue {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
    Ref32(Option<Ref32>),
}

impl PhysicalValue {
    const fn atom(self) -> PhysicalAtom {
        match self {
            Self::I32(_) => PhysicalAtom::I32,
            Self::I64(_) => PhysicalAtom::I64,
            Self::F32(_) => PhysicalAtom::F32,
            Self::F64(_) => PhysicalAtom::F64,
            Self::Ref32(_) => PhysicalAtom::Ref32,
        }
    }
}

pub(super) struct FrameArena {
    #[cfg(test)]
    active_bytes: u32,
    #[cfg(test)]
    peak_active_bytes: u32,
    bytes: Vec<u8>,
    capacity: u32,
    free_head: Option<u32>,
    #[cfg(test)]
    initialized: Vec<bool>,
}

// A scoped borrow validates the reservation once; operand accesses remain checked.
pub(super) struct PreparedFrame<'a> {
    bytes: &'a mut [u8],
    #[cfg(test)]
    initialized: &'a mut [bool],
}

// The native call and its checked callouts access this borrow sequentially. Keep
// only raw pointers here: a callout must derive its temporary slice from the same
// pointer used by generated code, rather than reborrowing a separate &mut frame.
#[cfg(feature = "baseline-jit")]
pub(super) struct JitFrame<'a> {
    bytes: *mut u8,
    len: usize,
    #[cfg(test)]
    initialized: *mut bool,
    _borrow: core::marker::PhantomData<&'a mut [u8]>,
}

#[cfg(feature = "baseline-jit")]
impl JitFrame<'_> {
    pub(super) fn as_mut_ptr(&mut self) -> *mut u8 {
        self.bytes
    }

    pub(super) fn reborrow(&mut self) -> PreparedFrame<'_> {
        // SAFETY: jit_view retains the exclusive borrow of both original slices
        // for this view's lifetime. A reborrow cannot outlive &mut self, and the
        // synchronous callout returns before generated code accesses them again.
        PreparedFrame {
            bytes: unsafe { core::slice::from_raw_parts_mut(self.bytes, self.len) },
            #[cfg(test)]
            initialized: unsafe { core::slice::from_raw_parts_mut(self.initialized, self.len) },
        }
    }
}

impl<'a> PreparedFrame<'a> {
    #[cfg(feature = "baseline-jit")]
    pub(super) fn window(self, start: usize) -> Self {
        Self {
            bytes: &mut self.bytes[start..],
            #[cfg(test)]
            initialized: &mut self.initialized[start..],
        }
    }

    #[cfg(feature = "baseline-jit")]
    pub(super) fn jit_view(&mut self) -> JitFrame<'_> {
        JitFrame {
            bytes: self.bytes.as_mut_ptr(),
            len: self.bytes.len(),
            #[cfg(test)]
            initialized: self.initialized.as_mut_ptr(),
            _borrow: core::marker::PhantomData,
        }
    }

    #[cfg(feature = "baseline-jit")]
    pub(super) fn jit_bytes(&mut self) -> &mut [u8] {
        self.bytes
    }

    #[cfg(all(test, feature = "baseline-jit"))]
    pub(super) fn jit_mark_writes(&mut self, ranges: &[(u32, u32)]) {
        for &(offset, width) in ranges {
            self.initialized[offset as usize..(offset + width) as usize].fill(true);
        }
    }

    #[inline(always)]
    pub(super) fn read<const N: usize>(&self, offset: u32) -> Result<[u8; N], VmFault> {
        let start = offset as usize;
        let end = start.checked_add(N).ok_or(VmFault::InvalidStoragePlan)?;
        self.bytes
            .get(start..end)
            .ok_or(VmFault::InvalidStoragePlan)?
            .try_into()
            .map_err(|_| VmFault::InvalidStoragePlan)
    }

    #[inline(always)]
    pub(super) fn write<const N: usize>(
        &mut self,
        offset: u32,
        value: [u8; N],
    ) -> Result<(), VmFault> {
        let start = offset as usize;
        let end = start.checked_add(N).ok_or(VmFault::InvalidStoragePlan)?;
        self.bytes
            .get_mut(start..end)
            .ok_or(VmFault::InvalidStoragePlan)?
            .copy_from_slice(&value);
        #[cfg(test)]
        self.initialized[start..end].fill(true);
        Ok(())
    }
}

pub(super) struct StaticArena {
    arena: FrameArena,
    layout: FrameLayout,
    reservation: FrameReservation,
}

impl FrameArena {
    // Inlined calls may borrow the first free region only
    // when push and pop would neither grow backing nor search the free list.
    #[cfg(feature = "baseline-jit")]
    pub(super) fn jit_windows(
        &mut self,
        frame: FrameReservation,
        spare_bytes: u32,
    ) -> Option<(PreparedFrame<'_>, Option<PreparedFrame<'_>>)> {
        if spare_bytes == 0 {
            return Some((self.prepared_frame(frame).ok()?, None));
        }
        let base = self.free_head?;
        let (_, available) = self.read_free(base).ok()?;
        if available < spare_bytes {
            return None;
        }
        let live = self
            .prepared_range(frame, 0, frame.byte_len as usize)
            .ok()?;
        let start = base as usize;
        let end = start.checked_add(spare_bytes as usize)?;
        let (bytes, spare) = if live.end <= start {
            let (left, right) = self.bytes.split_at_mut_checked(start)?;
            (
                &mut left[live.clone()],
                right.get_mut(..spare_bytes as usize)?,
            )
        } else if end <= live.start {
            let (left, right) = self.bytes.split_at_mut(live.start);
            (&mut right[..live.len()], &mut left[start..end])
        } else {
            return None;
        };
        #[cfg(test)]
        let (live_init, spare_init) = if live.end <= start {
            let (left, right) = self.initialized.split_at_mut(start);
            (&mut left[live.clone()], &mut right[..spare_bytes as usize])
        } else {
            let (left, right) = self.initialized.split_at_mut(live.start);
            (&mut right[..live.len()], &mut left[start..end])
        };
        Some((
            PreparedFrame {
                bytes,
                #[cfg(test)]
                initialized: live_init,
            },
            Some(PreparedFrame {
                bytes: spare,
                #[cfg(test)]
                initialized: spare_init,
            }),
        ))
    }

    /// The generated calls already wrote their payloads and the remainder
    /// header. Publish the exact live prefix without replaying push or copies.
    #[cfg(feature = "baseline-jit")]
    pub(super) fn materialize_calls(&mut self, bytes: u32) -> u32 {
        let base = self.free_head.expect("validated inline window");
        self.free_head = Some(base + bytes);
        #[cfg(test)]
        {
            self.active_bytes += bytes;
            self.peak_active_bytes = self.peak_active_bytes.max(self.active_bytes);
            self.initialized[base as usize..(base + bytes) as usize].fill(true);
        }
        base
    }

    pub(super) fn prepared_frame(
        &mut self,
        frame: FrameReservation,
    ) -> Result<PreparedFrame<'_>, VmFault> {
        let range = self.prepared_range(frame, 0, frame.byte_len as usize)?;
        Ok(PreparedFrame {
            bytes: &mut self.bytes[range.clone()],
            #[cfg(test)]
            initialized: &mut self.initialized[range],
        })
    }

    #[cfg(feature = "program-sharing-benchmark")]
    pub(super) fn bytes_len_for_benchmark(&self) -> u64 {
        self.bytes.len() as u64
    }

    // Preparation proves the atom and offset against the verified layout.
    // Keep both frame and allocation bounds checked without constructing RuntimeValue.
    fn prepared_range(
        &self,
        frame: FrameReservation,
        offset: u32,
        width: usize,
    ) -> Result<core::ops::Range<usize>, VmFault> {
        let relative_end = offset
            .checked_add(width as u32)
            .ok_or(VmFault::InvalidStoragePlan)?;
        if relative_end > frame.byte_len {
            return Err(VmFault::InvalidStoragePlan);
        }
        let start = frame
            .base
            .checked_add(offset)
            .ok_or(VmFault::InvalidStoragePlan)? as usize;
        let end = start
            .checked_add(width)
            .filter(|end| *end <= self.bytes.len())
            .ok_or(VmFault::InvalidStoragePlan)?;
        Ok(start..end)
    }

    #[inline(always)]
    pub(super) fn read_prepared<const N: usize>(
        &self,
        frame: FrameReservation,
        offset: u32,
    ) -> Result<[u8; N], VmFault> {
        self.bytes[self.prepared_range(frame, offset, N)?]
            .try_into()
            .map_err(|_| VmFault::InvalidStoragePlan)
    }

    #[inline(always)]
    pub(super) fn write_prepared<const N: usize>(
        &mut self,
        frame: FrameReservation,
        offset: u32,
        value: [u8; N],
    ) -> Result<(), VmFault> {
        let range = self.prepared_range(frame, offset, N)?;
        self.bytes[range.clone()].copy_from_slice(&value);
        #[cfg(test)]
        self.initialized[range].fill(true);
        Ok(())
    }

    pub(super) fn new(capacity: u32) -> Result<Self, VmFault> {
        let length = capacity.min(8) as usize;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(length)
            .map_err(|_| VmFault::InvalidStoragePlan)?;
        bytes.resize(length, 0);
        let mut arena = Self {
            #[cfg(test)]
            active_bytes: 0,
            #[cfg(test)]
            peak_active_bytes: 0,
            bytes,
            capacity,
            free_head: (capacity >= 8).then_some(0),
            #[cfg(test)]
            initialized: vec![false; length],
        };
        if capacity >= 8 {
            arena.write_free(0, None, capacity)?;
        }
        Ok(arena)
    }

    fn ensure_backing(&mut self, required: u32) -> Result<(), VmFault> {
        if required > self.capacity {
            return Err(VmFault::InvalidStoragePlan);
        }
        if required as usize <= self.bytes.len() {
            return Ok(());
        }
        let target = (required as usize)
            .max(self.bytes.len().saturating_mul(2))
            .max(256)
            .min(self.capacity as usize);
        self.bytes
            .try_reserve_exact(target - self.bytes.len())
            .map_err(|_| VmFault::InvalidStoragePlan)?;
        #[cfg(test)]
        self.initialized
            .try_reserve_exact(target - self.initialized.len())
            .map_err(|_| VmFault::InvalidStoragePlan)?;
        self.bytes.resize(target, 0);
        #[cfg(test)]
        self.initialized.resize(target, false);
        Ok(())
    }

    pub(super) fn push(&mut self, layout: &FrameLayout) -> Result<FrameReservation, VmFault> {
        let byte_len = align(layout.byte_len, 8).map_err(|_| VmFault::InvalidStoragePlan)?;
        if byte_len == 0 {
            return Ok(FrameReservation { base: 0, byte_len });
        }
        let mut previous = None;
        let mut current = self.free_head;
        let base = loop {
            let region = current.ok_or(VmFault::InvalidStoragePlan)?;
            let (next, available) = self.read_free(region)?;
            if available >= byte_len {
                let remaining = available - byte_len;
                // Back payload and any remainder header before changing allocator metadata.
                let required = region
                    .checked_add(byte_len)
                    .and_then(|end| end.checked_add(if remaining == 0 { 0 } else { 8 }))
                    .ok_or(VmFault::InvalidStoragePlan)?;
                self.ensure_backing(required)?;
                let replacement = if remaining == 0 {
                    next
                } else {
                    let remainder = region
                        .checked_add(byte_len)
                        .ok_or(VmFault::InvalidStoragePlan)?;
                    self.write_free(remainder, next, remaining)?;
                    Some(remainder)
                };
                if let Some(previous) = previous {
                    let (_, previous_len) = self.read_free(previous)?;
                    self.write_free(previous, replacement, previous_len)?;
                } else {
                    self.free_head = replacement;
                }
                break region;
            }
            previous = current;
            current = next;
        };
        let end = base
            .checked_add(byte_len)
            .filter(|end| *end <= self.bytes.len() as u32)
            .ok_or(VmFault::InvalidStoragePlan)?;
        let reservation = FrameReservation { base, byte_len };
        self.bytes[reservation.base as usize..end as usize].fill(0);
        #[cfg(test)]
        self.initialized[reservation.base as usize..end as usize].fill(false);
        #[cfg(test)]
        {
            self.active_bytes += byte_len;
            self.peak_active_bytes = self.peak_active_bytes.max(self.active_bytes);
        }
        Ok(reservation)
    }

    #[cfg(test)]
    pub(super) fn peak_active_bytes(&self) -> u32 {
        self.peak_active_bytes
    }

    pub(super) fn pop(&mut self, frame: FrameReservation) -> Result<(), VmFault> {
        self.release(frame)?;
        #[cfg(test)]
        {
            self.active_bytes -= frame.byte_len;
        }
        Ok(())
    }

    fn release(&mut self, frame: FrameReservation) -> Result<(), VmFault> {
        if frame.byte_len == 0 {
            return Ok(());
        }
        let end = frame
            .base
            .checked_add(frame.byte_len)
            .filter(|end| *end <= self.bytes.len() as u32)
            .ok_or(VmFault::CorruptLifecycle)?;
        if !frame.base.is_multiple_of(8) || frame.byte_len < 8 || !frame.byte_len.is_multiple_of(8)
        {
            return Err(VmFault::CorruptLifecycle);
        }
        let mut previous = None;
        let mut next = self.free_head;
        while let Some(region) = next {
            let (following, region_len) = self.read_free(region)?;
            let region_end = region
                .checked_add(region_len)
                .ok_or(VmFault::CorruptLifecycle)?;
            if end <= region {
                break;
            }
            if frame.base < region_end {
                return Err(VmFault::CorruptLifecycle);
            }
            previous = Some(region);
            next = following;
        }

        let mut free_base = frame.base;
        let mut free_len = frame.byte_len;
        if let Some(region) = next {
            if end == region {
                let (following, region_len) = self.read_free(region)?;
                free_len = free_len
                    .checked_add(region_len)
                    .ok_or(VmFault::CorruptLifecycle)?;
                next = following;
            }
        }
        if let Some(region) = previous {
            let (_, region_len) = self.read_free(region)?;
            let region_end = region
                .checked_add(region_len)
                .ok_or(VmFault::CorruptLifecycle)?;
            if region_end == frame.base {
                free_base = region;
                free_len = region_len
                    .checked_add(free_len)
                    .ok_or(VmFault::CorruptLifecycle)?;
                self.write_free(free_base, next, free_len)?;
                return Ok(());
            }
            self.write_free(region, Some(free_base), region_len)?;
        } else {
            self.free_head = Some(free_base);
        }
        self.write_free(free_base, next, free_len)?;
        Ok(())
    }

    fn read_free(&self, base: u32) -> Result<(Option<u32>, u32), VmFault> {
        let start = usize::try_from(base).map_err(|_| VmFault::CorruptLifecycle)?;
        let end = start.checked_add(8).ok_or(VmFault::CorruptLifecycle)?;
        let bytes = self
            .bytes
            .get(start..end)
            .ok_or(VmFault::CorruptLifecycle)?;
        let next = u32::from_le_bytes(bytes[..4].try_into().unwrap());
        let length = u32::from_le_bytes(bytes[4..].try_into().unwrap());
        if length < 8 || length % 8 != 0 {
            return Err(VmFault::CorruptLifecycle);
        }
        Ok(((next != u32::MAX).then_some(next), length))
    }

    fn write_free(&mut self, base: u32, next: Option<u32>, length: u32) -> Result<(), VmFault> {
        let start = usize::try_from(base).map_err(|_| VmFault::CorruptLifecycle)?;
        let end = start.checked_add(8).ok_or(VmFault::CorruptLifecycle)?;
        let bytes = self
            .bytes
            .get_mut(start..end)
            .ok_or(VmFault::CorruptLifecycle)?;
        bytes[..4].copy_from_slice(&next.unwrap_or(u32::MAX).to_le_bytes());
        bytes[4..].copy_from_slice(&length.to_le_bytes());
        Ok(())
    }

    pub(super) fn read_i32(
        &self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
    ) -> Result<i32, VmFault> {
        Ok(i32::from_le_bytes(self.read4(
            base,
            layout,
            value,
            component,
            PhysicalAtom::I32,
        )?))
    }

    pub(super) fn read_i64(
        &self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
    ) -> Result<i64, VmFault> {
        Ok(i64::from_le_bytes(self.read8(
            base,
            layout,
            value,
            component,
            PhysicalAtom::I64,
        )?))
    }

    pub(super) fn read_f32(
        &self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
    ) -> Result<u32, VmFault> {
        Ok(u32::from_le_bytes(self.read4(
            base,
            layout,
            value,
            component,
            PhysicalAtom::F32,
        )?))
    }

    pub(super) fn read_f64(
        &self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
    ) -> Result<u64, VmFault> {
        Ok(u64::from_le_bytes(self.read8(
            base,
            layout,
            value,
            component,
            PhysicalAtom::F64,
        )?))
    }

    pub(super) fn read_ref32(
        &self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
    ) -> Result<Option<Ref32>, VmFault> {
        Ok(Ref32::from_bits(u32::from_le_bytes(self.read4(
            base,
            layout,
            value,
            component,
            PhysicalAtom::Ref32,
        )?)))
    }

    #[inline(always)]
    pub(super) fn read_access(
        &self,
        base: u32,
        access: FrameValueAccess,
    ) -> Result<RuntimeValue, VmFault> {
        match access.kind {
            1 => self
                .read4_access(base, access.component, PhysicalAtom::I32)
                .map(i32::from_le_bytes)
                .map(RuntimeValue::I32),
            2 => self
                .read8_access(base, access.component, PhysicalAtom::I64)
                .map(i64::from_le_bytes)
                .map(RuntimeValue::I64),
            3 => self
                .read4_access(base, access.component, PhysicalAtom::F32)
                .map(u32::from_le_bytes)
                .map(RuntimeValue::F32),
            4 => self
                .read8_access(base, access.component, PhysicalAtom::F64)
                .map(u64::from_le_bytes)
                .map(RuntimeValue::F64),
            5 => self
                .read4_access(base, access.component, PhysicalAtom::I32)
                .map(i32::from_le_bytes)
                .and_then(|value| match value {
                    0 => Ok(RuntimeValue::Bool(false)),
                    1 => Ok(RuntimeValue::Bool(true)),
                    _ => Err(VmFault::InvalidValueType),
                }),
            6 => self
                .read4_access(base, access.component, PhysicalAtom::I32)
                .map(i32::from_le_bytes)
                .and_then(|value| {
                    u16::try_from(value)
                        .map(RuntimeValue::Char)
                        .map_err(|_| VmFault::InvalidValueType)
                }),
            7 => self
                .read4_access(base, access.component, PhysicalAtom::Ref32)
                .map(u32::from_le_bytes)
                .map(Ref32::from_bits)
                .map(|value| value.map_or(RuntimeValue::Null, RuntimeValue::Reference)),
            _ => Err(VmFault::InvalidValueType),
        }
    }

    pub(super) fn read_ref32_offset(
        &self,
        frame: FrameReservation,
        offset: u32,
    ) -> Result<Option<Ref32>, VmFault> {
        let relative_end = offset.checked_add(4).ok_or(VmFault::InvalidRootMap)?;
        if relative_end > frame.byte_len {
            return Err(VmFault::InvalidRootMap);
        }
        let start = frame
            .base
            .checked_add(offset)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or(VmFault::InvalidRootMap)?;
        let end = start.checked_add(4).ok_or(VmFault::InvalidRootMap)?;
        let bytes: [u8; 4] = self
            .bytes
            .get(start..end)
            .ok_or(VmFault::InvalidRootMap)?
            .try_into()
            .map_err(|_| VmFault::InvalidRootMap)?;
        Ok(Ref32::from_bits(u32::from_le_bytes(bytes)))
    }

    pub(super) fn write_i32(
        &mut self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
        stored: i32,
    ) -> Result<(), VmFault> {
        self.write_component(base, layout, value, component, PhysicalValue::I32(stored))
    }

    pub(super) fn write_i64(
        &mut self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
        stored: i64,
    ) -> Result<(), VmFault> {
        self.write_component(base, layout, value, component, PhysicalValue::I64(stored))
    }

    pub(super) fn write_f32(
        &mut self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
        stored: u32,
    ) -> Result<(), VmFault> {
        self.write_component(base, layout, value, component, PhysicalValue::F32(stored))
    }

    pub(super) fn write_f64(
        &mut self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
        stored: u64,
    ) -> Result<(), VmFault> {
        self.write_component(base, layout, value, component, PhysicalValue::F64(stored))
    }

    pub(super) fn write_ref32(
        &mut self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
        stored: Option<Ref32>,
    ) -> Result<(), VmFault> {
        self.write_component(base, layout, value, component, PhysicalValue::Ref32(stored))
    }

    #[inline(always)]
    pub(super) fn write_access(
        &mut self,
        base: u32,
        access: FrameValueAccess,
        value: RuntimeValue,
    ) -> Result<(), VmFault> {
        let stored = match (access.kind, value) {
            (1, RuntimeValue::I32(value)) => PhysicalValue::I32(value),
            (2, RuntimeValue::I64(value)) => PhysicalValue::I64(value),
            (3, RuntimeValue::F32(value)) => PhysicalValue::F32(value),
            (4, RuntimeValue::F64(value)) => PhysicalValue::F64(value),
            (5, RuntimeValue::Bool(value)) => PhysicalValue::I32(i32::from(value)),
            (6, RuntimeValue::Char(value)) => PhysicalValue::I32(i32::from(value)),
            (7, RuntimeValue::Null) => PhysicalValue::Ref32(None),
            (7, RuntimeValue::Reference(value)) => PhysicalValue::Ref32(Some(value)),
            _ => return Err(VmFault::InvalidValueType),
        };
        let component = access
            .component
            .filter(|component| component.atom == stored.atom())
            .ok_or(VmFault::InvalidValueType)?;
        let range = self.component_range(base, &component)?;
        match stored {
            PhysicalValue::I32(value) => self.bytes[range].copy_from_slice(&value.to_le_bytes()),
            PhysicalValue::I64(value) => self.bytes[range].copy_from_slice(&value.to_le_bytes()),
            PhysicalValue::F32(value) => self.bytes[range].copy_from_slice(&value.to_le_bytes()),
            PhysicalValue::F64(value) => self.bytes[range].copy_from_slice(&value.to_le_bytes()),
            PhysicalValue::Ref32(value) => {
                self.bytes[range].copy_from_slice(&value.map_or(0, Ref32::to_bits).to_le_bytes())
            }
        }
        #[cfg(test)]
        {
            let initialized = self.component_range(base, &component)?;
            self.initialized[initialized].fill(true);
        }
        Ok(())
    }

    pub(super) fn read_component_value(
        &self,
        base: u32,
        component: ComponentLayout,
    ) -> Result<RuntimeValue, VmFault> {
        self.read_access(
            base,
            FrameValueAccess {
                kind: match component.atom {
                    PhysicalAtom::I32 => 1,
                    PhysicalAtom::I64 => 2,
                    PhysicalAtom::F32 => 3,
                    PhysicalAtom::F64 => 4,
                    PhysicalAtom::Ref32 => 7,
                },
                component: Some(component),
            },
        )
    }

    pub(super) fn copy_component(
        &mut self,
        source_base: u32,
        source: &ComponentLayout,
        destination_base: u32,
        destination: &ComponentLayout,
    ) -> Result<(), VmFault> {
        if source.atom != destination.atom {
            return Err(VmFault::InvalidValueType);
        }
        let source_range = self.component_range(source_base, source)?;
        let destination_range = self.component_range(destination_base, destination)?;
        #[cfg(test)]
        if self.initialized[source_range.clone()]
            .iter()
            .any(|initialized| !initialized)
        {
            return Err(VmFault::InvalidStoragePlan);
        }
        self.bytes
            .copy_within(source_range, destination_range.start);
        #[cfg(test)]
        self.initialized[destination_range].fill(true);
        Ok(())
    }

    pub(super) fn validate_argument(
        &self,
        frame: FrameReservation,
        transfer: super::prepared::ArgumentTransfer,
    ) -> Result<(), VmFault> {
        if transfer.kind == 8 {
            return Ok(());
        }
        match transfer.width {
            4 => {
                let bits = u32::from_le_bytes(self.read_prepared::<4>(frame, transfer.src)?);
                if (transfer.kind == 5 && bits > 1)
                    || (transfer.kind == 6 && bits > u16::MAX as u32)
                {
                    return Err(VmFault::InvalidValueType);
                }
            }
            8 => {
                self.read_prepared::<8>(frame, transfer.src)?;
            }
            _ => return Err(VmFault::InvalidStoragePlan),
        }
        Ok(())
    }

    pub(super) fn transfer_argument(
        &mut self,
        source: FrameReservation,
        destination: FrameReservation,
        transfer: super::prepared::ArgumentTransfer,
    ) -> Result<(), VmFault> {
        let source = self.prepared_range(source, transfer.src, transfer.width as usize)?;
        let destination =
            self.prepared_range(destination, transfer.dst, transfer.width as usize)?;
        #[cfg(test)]
        if transfer.kind == 8 && self.initialized[source.clone()].iter().any(|value| !value) {
            return Err(VmFault::InvalidStoragePlan);
        }
        self.bytes.copy_within(source, destination.start);
        #[cfg(test)]
        self.initialized[destination].fill(true);
        Ok(())
    }

    pub(super) fn copy_value(
        &mut self,
        source_base: u32,
        source: &ValueLayout,
        destination_base: u32,
        destination: &ValueLayout,
    ) -> Result<(), VmFault> {
        if source.components.len() != destination.components.len() {
            return Err(VmFault::InvalidValueType);
        }
        for (source, destination) in source.components.iter().zip(destination.components.iter()) {
            self.copy_component(source_base, source, destination_base, destination)?;
        }
        Ok(())
    }

    pub(super) fn write_value(
        &mut self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        stored: &[PhysicalValue],
    ) -> Result<(), VmFault> {
        let components = &layout
            .values
            .get(value)
            .ok_or(VmFault::InvalidStoragePlan)?
            .components;
        if components.len() != stored.len() {
            return Err(VmFault::InvalidValueType);
        }
        for (component, stored) in components.iter().zip(stored) {
            if component.atom != stored.atom() {
                return Err(VmFault::InvalidValueType);
            }
            self.component_range(base, component)?;
        }
        for (component, stored) in components.iter().zip(stored) {
            let range = self.component_range(base, component)?;
            match stored {
                PhysicalValue::I32(value) => {
                    self.bytes[range].copy_from_slice(&value.to_le_bytes())
                }
                PhysicalValue::I64(value) => {
                    self.bytes[range].copy_from_slice(&value.to_le_bytes())
                }
                PhysicalValue::F32(value) => {
                    self.bytes[range].copy_from_slice(&value.to_le_bytes())
                }
                PhysicalValue::F64(value) => {
                    self.bytes[range].copy_from_slice(&value.to_le_bytes())
                }
                PhysicalValue::Ref32(value) => self.bytes[range]
                    .copy_from_slice(&value.map_or(0, Ref32::to_bits).to_le_bytes()),
            }
            #[cfg(test)]
            {
                let initialized = self.component_range(base, component)?;
                self.initialized[initialized].fill(true);
            }
        }
        Ok(())
    }

    fn write_component(
        &mut self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
        stored: PhysicalValue,
    ) -> Result<(), VmFault> {
        let component = self.component(layout, value, component, stored.atom())?;
        let range = self.component_range(base, component)?;
        match stored {
            PhysicalValue::I32(value) => self.bytes[range].copy_from_slice(&value.to_le_bytes()),
            PhysicalValue::I64(value) => self.bytes[range].copy_from_slice(&value.to_le_bytes()),
            PhysicalValue::F32(value) => self.bytes[range].copy_from_slice(&value.to_le_bytes()),
            PhysicalValue::F64(value) => self.bytes[range].copy_from_slice(&value.to_le_bytes()),
            PhysicalValue::Ref32(value) => {
                self.bytes[range].copy_from_slice(&value.map_or(0, Ref32::to_bits).to_le_bytes())
            }
        }
        #[cfg(test)]
        {
            let initialized = self.component_range(base, component)?;
            self.initialized[initialized].fill(true);
        }
        Ok(())
    }

    fn read4(
        &self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
        atom: PhysicalAtom,
    ) -> Result<[u8; 4], VmFault> {
        let component = self.component(layout, value, component, atom)?;
        self.bytes[self.component_range(base, component)?]
            .try_into()
            .map_err(|_| VmFault::InvalidStoragePlan)
    }

    fn read8(
        &self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
        component: usize,
        atom: PhysicalAtom,
    ) -> Result<[u8; 8], VmFault> {
        let component = self.component(layout, value, component, atom)?;
        self.bytes[self.component_range(base, component)?]
            .try_into()
            .map_err(|_| VmFault::InvalidStoragePlan)
    }

    #[inline(always)]
    fn read4_access(
        &self,
        base: u32,
        component: Option<ComponentLayout>,
        atom: PhysicalAtom,
    ) -> Result<[u8; 4], VmFault> {
        let component = component
            .filter(|component| component.atom == atom)
            .ok_or(VmFault::InvalidValueType)?;
        self.bytes[self.component_range(base, &component)?]
            .try_into()
            .map_err(|_| VmFault::InvalidStoragePlan)
    }

    #[inline(always)]
    fn read8_access(
        &self,
        base: u32,
        component: Option<ComponentLayout>,
        atom: PhysicalAtom,
    ) -> Result<[u8; 8], VmFault> {
        let component = component
            .filter(|component| component.atom == atom)
            .ok_or(VmFault::InvalidValueType)?;
        self.bytes[self.component_range(base, &component)?]
            .try_into()
            .map_err(|_| VmFault::InvalidStoragePlan)
    }

    fn component<'a>(
        &self,
        layout: &'a FrameLayout,
        value: usize,
        component: usize,
        atom: PhysicalAtom,
    ) -> Result<&'a ComponentLayout, VmFault> {
        layout
            .values
            .get(value)
            .and_then(|value| value.components.get(component))
            .filter(|component| component.atom == atom)
            .ok_or(VmFault::InvalidValueType)
    }

    fn component_range(
        &self,
        base: u32,
        component: &ComponentLayout,
    ) -> Result<core::ops::Range<usize>, VmFault> {
        let start = base
            .checked_add(component.offset)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or(VmFault::InvalidStoragePlan)?;
        let end = start
            .checked_add(component.atom.byte_size() as usize)
            .filter(|end| *end <= self.bytes.len())
            .ok_or(VmFault::InvalidStoragePlan)?;
        Ok(start..end)
    }

    #[cfg(test)]
    pub(super) fn reserved_bytes(&self) -> usize {
        self.bytes.len()
    }

    #[cfg(test)]
    pub(super) fn is_value_initialized(
        &self,
        base: u32,
        layout: &FrameLayout,
        value: usize,
    ) -> bool {
        layout.values.get(value).is_some_and(|value| {
            !value.components.is_empty()
                && value.components.iter().all(|component| {
                    self.component_range(base, component)
                        .is_ok_and(|range| self.initialized[range].iter().all(|byte| *byte))
                })
        })
    }
}

impl StaticArena {
    pub(super) fn new(layout: FrameLayout) -> Result<Self, VmFault> {
        let capacity = align(layout.byte_len, 8).map_err(|_| VmFault::InvalidStoragePlan)?;
        let mut arena = FrameArena::new(capacity)?;
        let reservation = arena.push(&layout)?;
        Ok(Self {
            arena,
            layout,
            reservation,
        })
    }

    pub(super) fn read(&self, slot: u32, kind: u8) -> Result<RuntimeValue, VmFault> {
        let slot = slot as usize;
        match kind {
            1 => self
                .arena
                .read_i32(self.reservation.base, &self.layout, slot, 0)
                .map(RuntimeValue::I32),
            2 => self
                .arena
                .read_i64(self.reservation.base, &self.layout, slot, 0)
                .map(RuntimeValue::I64),
            3 => self
                .arena
                .read_f32(self.reservation.base, &self.layout, slot, 0)
                .map(RuntimeValue::F32),
            4 => self
                .arena
                .read_f64(self.reservation.base, &self.layout, slot, 0)
                .map(RuntimeValue::F64),
            5 => self
                .arena
                .read_i32(self.reservation.base, &self.layout, slot, 0)
                .map(|value| RuntimeValue::Bool(value != 0)),
            6 => self
                .arena
                .read_i32(self.reservation.base, &self.layout, slot, 0)
                .and_then(|value| {
                    u16::try_from(value)
                        .map(RuntimeValue::Char)
                        .map_err(|_| VmFault::InvalidValueType)
                }),
            7 => self
                .arena
                .read_ref32(self.reservation.base, &self.layout, slot, 0)
                .map(|value| value.map_or(RuntimeValue::Null, RuntimeValue::Reference)),
            _ => Err(VmFault::InvalidValueType),
        }
    }

    pub(super) fn write(
        &mut self,
        slot: u32,
        kind: u8,
        value: RuntimeValue,
    ) -> Result<(), VmFault> {
        let slot = slot as usize;
        match (kind, value) {
            (1, RuntimeValue::I32(value)) => {
                self.arena
                    .write_i32(self.reservation.base, &self.layout, slot, 0, value)
            }
            (2, RuntimeValue::I64(value)) => {
                self.arena
                    .write_i64(self.reservation.base, &self.layout, slot, 0, value)
            }
            (3, RuntimeValue::F32(value)) => {
                self.arena
                    .write_f32(self.reservation.base, &self.layout, slot, 0, value)
            }
            (4, RuntimeValue::F64(value)) => {
                self.arena
                    .write_f64(self.reservation.base, &self.layout, slot, 0, value)
            }
            (5, RuntimeValue::Bool(value)) => self.arena.write_i32(
                self.reservation.base,
                &self.layout,
                slot,
                0,
                i32::from(value),
            ),
            (6, RuntimeValue::Char(value)) => self.arena.write_i32(
                self.reservation.base,
                &self.layout,
                slot,
                0,
                i32::from(value),
            ),
            (7, RuntimeValue::Null) => {
                self.arena
                    .write_ref32(self.reservation.base, &self.layout, slot, 0, None)
            }
            (7, RuntimeValue::Reference(value)) => {
                self.arena
                    .write_ref32(self.reservation.base, &self.layout, slot, 0, Some(value))
            }
            _ => Err(VmFault::InvalidValueType),
        }
    }

    pub(super) fn reference(&self, slot: u32) -> Result<Option<Ref32>, VmFault> {
        self.arena
            .read_ref32(self.reservation.base, &self.layout, slot as usize, 0)
    }

    #[cfg(test)]
    pub(super) fn reserved_bytes(&self) -> usize {
        self.arena.reserved_bytes()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FrameLayoutError {
    Overflow,
    InvalidRoot,
}

impl PhysicalAtom {
    pub(super) const fn byte_size(self) -> u32 {
        match self {
            Self::I32 | Self::F32 | Self::Ref32 => 4,
            Self::I64 | Self::F64 => 8,
        }
    }

    const fn alignment(self) -> u32 {
        self.byte_size()
    }
}

impl FrameLayout {
    pub(super) fn derive(values: &[FunctionValue]) -> Result<Self, FrameLayoutError> {
        let mut offset = 0_u32;
        let mut frame_alignment = 1_u32;
        let mut layouts = Vec::new();
        layouts
            .try_reserve_exact(values.len())
            .map_err(|_| FrameLayoutError::Overflow)?;
        for value in values {
            let mut components = Vec::new();
            components
                .try_reserve_exact(value.components.len())
                .map_err(|_| FrameLayoutError::Overflow)?;
            for atom in &value.components {
                let alignment = atom.alignment();
                frame_alignment = frame_alignment.max(alignment);
                offset = align(offset, alignment)?;
                components.push(ComponentLayout {
                    offset,
                    atom: *atom,
                });
                offset = offset
                    .checked_add(atom.byte_size())
                    .ok_or(FrameLayoutError::Overflow)?;
            }
            layouts.push(ValueLayout {
                components: components.into_boxed_slice(),
            });
        }
        Ok(Self {
            byte_len: align(offset, frame_alignment)?,
            alignment: frame_alignment as u8,
            values: layouts.into_boxed_slice(),
        })
    }

    pub(super) fn derive_scalars(atoms: &[PhysicalAtom]) -> Result<Self, FrameLayoutError> {
        let mut offset = 0_u32;
        let mut frame_alignment = 1_u32;
        let mut layouts = Vec::new();
        layouts
            .try_reserve_exact(atoms.len())
            .map_err(|_| FrameLayoutError::Overflow)?;
        for atom in atoms {
            let alignment = atom.alignment();
            frame_alignment = frame_alignment.max(alignment);
            offset = align(offset, alignment)?;
            layouts.push(ValueLayout {
                components: Box::new([ComponentLayout {
                    offset,
                    atom: *atom,
                }]),
            });
            offset = offset
                .checked_add(atom.byte_size())
                .ok_or(FrameLayoutError::Overflow)?;
        }
        Ok(Self {
            byte_len: align(offset, frame_alignment)?,
            alignment: frame_alignment as u8,
            values: layouts.into_boxed_slice(),
        })
    }

    pub(super) fn value_access(&self, kind: u8, value: usize) -> FrameValueAccess {
        FrameValueAccess {
            kind,
            component: self
                .values
                .get(value)
                .and_then(|value| value.components.first())
                .copied(),
        }
    }
}

impl SafepointMap {
    pub(super) fn derive(
        frame: &FrameLayout,
        references: &[ValueComponent],
    ) -> Result<Self, FrameLayoutError> {
        let mut offsets = Vec::new();
        offsets
            .try_reserve_exact(references.len())
            .map_err(|_| FrameLayoutError::Overflow)?;
        for reference in references {
            let component = frame
                .values
                .get(reference.value as usize)
                .and_then(|value| value.components.get(reference.component as usize))
                .filter(|component| component.atom == PhysicalAtom::Ref32)
                .ok_or(FrameLayoutError::InvalidRoot)?;
            if offsets
                .last()
                .is_some_and(|previous| *previous >= component.offset)
            {
                return Err(FrameLayoutError::InvalidRoot);
            }
            offsets.push(component.offset);
        }
        Ok(Self {
            reference_offsets: offsets.into_boxed_slice(),
        })
    }
}

fn align(value: u32, alignment: u32) -> Result<u32, FrameLayoutError> {
    value
        .checked_add(alignment - 1)
        .map(|value| value & !(alignment - 1))
        .ok_or(FrameLayoutError::Overflow)
}

#[cfg(test)]
mod tests {
    use crate::artifact::{FunctionValue, PhysicalAtom, TypeId, ValueComponent, ValueType};

    use super::{
        align, FrameArena, FrameLayout, FrameLayoutError, PhysicalValue, SafepointMap, StaticArena,
    };
    use crate::execution::{
        error::VmFault,
        value::{Ref32, RuntimeValue},
    };

    fn value(components: Vec<PhysicalAtom>) -> FunctionValue {
        FunctionValue {
            semantic_type: ValueType {
                kind: 1,
                flags: 0,
                nominal_type: TypeId(u32::MAX),
            },
            components,
        }
    }

    fn sized_layout(byte_len: u32) -> FrameLayout {
        FrameLayout {
            byte_len,
            alignment: 8,
            values: Box::new([]),
        }
    }

    #[test]
    fn growing_arena_preserves_values_offsets_holes_and_full_grant() {
        let mut arena = FrameArena::new(4088).unwrap();
        assert_eq!(8, arena.reserved_bytes());
        let first = arena.push(&sized_layout(248)).unwrap();
        arena
            .write_prepared(first, 0, 42_i64.to_le_bytes())
            .unwrap();
        let second = arena.push(&sized_layout(512)).unwrap();
        assert!(arena.reserved_bytes() < 4088);
        assert_eq!(
            42,
            i64::from_le_bytes(arena.read_prepared(first, 0).unwrap())
        );
        arena.pop(first).unwrap();
        let reused = arena.push(&sized_layout(248)).unwrap();
        assert_eq!(first, reused);
        assert_eq!([0; 8], arena.read_prepared::<8>(reused, 0).unwrap());
        arena.pop(second).unwrap();
        arena.pop(reused).unwrap();
        let entire = arena.push(&sized_layout(4088)).unwrap();
        assert_eq!(0, entire.base);
        assert_eq!(4088, arena.reserved_bytes());
        assert_eq!(
            Err(VmFault::InvalidStoragePlan),
            arena.push(&sized_layout(8))
        );
        arena.pop(entire).unwrap();
        assert_eq!(entire, arena.push(&sized_layout(4088)).unwrap());
    }

    #[test]
    fn failed_arena_growth_preserves_free_list_and_live_payload() {
        use crate::execution::tests::allocation_counter::fail_allocations_at_least;
        let mut arena = FrameArena::new(4096).unwrap();
        let first = arena.push(&sized_layout(248)).unwrap();
        arena
            .write_prepared(first, 0, 42_i64.to_le_bytes())
            .unwrap();
        let before = arena.bytes.clone();
        let head = arena.free_head;
        {
            let _failure = fail_allocations_at_least(512, 1);
            assert_eq!(
                Err(VmFault::InvalidStoragePlan),
                arena.push(&sized_layout(512))
            );
        }
        assert_eq!(head, arena.free_head);
        assert_eq!(before, arena.bytes);
        assert_eq!(
            42,
            i64::from_le_bytes(arena.read_prepared(first, 0).unwrap())
        );
        assert_eq!(248, arena.push(&sized_layout(512)).unwrap().base);
    }

    #[test]
    fn frame_layout_aligns_mixed_values_and_keeps_ref32_four_bytes_wide() {
        let layout = FrameLayout::derive(&[
            value(vec![PhysicalAtom::I32]),
            value(vec![PhysicalAtom::I64]),
            value(vec![PhysicalAtom::Ref32]),
        ])
        .unwrap();

        assert_eq!(layout.byte_len, 24);
        assert_eq!(layout.alignment, 8);
        assert_eq!(layout.values[0].components[0].offset, 0);
        assert_eq!(layout.values[1].components[0].offset, 8);
        assert_eq!(layout.values[2].components[0].offset, 16);
        assert_eq!(layout.values[2].components[0].atom.byte_size(), 4);
    }

    #[test]
    fn safepoint_map_derives_offsets_for_reference_components_only() {
        let layout =
            FrameLayout::derive(&[value(vec![PhysicalAtom::I32, PhysicalAtom::Ref32])]).unwrap();

        let map = SafepointMap::derive(
            &layout,
            &[ValueComponent {
                value: 0,
                component: 1,
            }],
        )
        .unwrap();

        assert_eq!(&*map.reference_offsets, &[4]);
        assert!(SafepointMap::derive(
            &layout,
            &[ValueComponent {
                value: 0,
                component: 0,
            }],
        )
        .is_err());
    }

    #[test]
    fn frame_offset_arithmetic_rejects_overflow() {
        assert_eq!(align(u32::MAX, 8), Err(FrameLayoutError::Overflow));
    }

    #[test]
    fn arena_push_pop_reuses_bytes_and_clears_reference_components() {
        let layout = FrameLayout::derive(&[
            value(vec![PhysicalAtom::I32]),
            value(vec![PhysicalAtom::I64]),
            value(vec![PhysicalAtom::Ref32]),
        ])
        .unwrap();
        let mut arena = FrameArena::new(24).unwrap();
        let frame = arena.push(&layout).unwrap();
        assert_eq!(None, arena.read_ref32(frame.base, &layout, 2, 0).unwrap());
        arena.write_i32(frame.base, &layout, 0, 0, 41).unwrap();
        arena
            .write_i64(frame.base, &layout, 1, 0, i64::MIN)
            .unwrap();
        arena
            .write_ref32(frame.base, &layout, 2, 0, Ref32::managed(16))
            .unwrap();
        assert_eq!(41, arena.read_i32(frame.base, &layout, 0, 0).unwrap());
        assert_eq!(i64::MIN, arena.read_i64(frame.base, &layout, 1, 0).unwrap());
        assert_eq!(
            Some(Ref32::managed(16).unwrap()),
            arena.read_ref32(frame.base, &layout, 2, 0).unwrap()
        );

        arena.pop(frame).unwrap();
        let reused = arena.push(&layout).unwrap();
        assert_eq!(frame, reused);
        assert_eq!(0, arena.read_i32(reused.base, &layout, 0, 0).unwrap());
        assert_eq!(0, arena.read_i64(reused.base, &layout, 1, 0).unwrap());
        assert_eq!(None, arena.read_ref32(reused.base, &layout, 2, 0).unwrap());
    }

    #[test]
    fn arena_rejects_wrong_shapes_and_overflowing_pushes() {
        let layout = FrameLayout::derive(&[value(vec![PhysicalAtom::I32])]).unwrap();
        let mut arena = FrameArena::new(8).unwrap();
        let frame = arena.push(&layout).unwrap();
        assert_eq!(
            Err(VmFault::InvalidValueType),
            arena.read_i64(frame.base, &layout, 0, 0)
        );
        assert_eq!(
            Err(VmFault::InvalidValueType),
            arena.read_access(frame.base, layout.value_access(2, 0)),
        );
        assert_eq!(
            Err(VmFault::InvalidValueType),
            arena.write_access(frame.base, layout.value_access(1, 1), RuntimeValue::I32(1),),
        );
        assert_eq!(Err(VmFault::InvalidStoragePlan), arena.push(&layout));
    }

    #[test]
    fn arena_reclaims_non_lifo_task_frames_and_coalesces_space() {
        let layout = FrameLayout::derive(&[value(vec![PhysicalAtom::I64])]).unwrap();
        let double = FrameLayout::derive(&[
            value(vec![PhysicalAtom::I64]),
            value(vec![PhysicalAtom::I64]),
        ])
        .unwrap();
        let mut arena = FrameArena::new(24).unwrap();
        let first = arena.push(&layout).unwrap();
        let middle = arena.push(&layout).unwrap();
        let last = arena.push(&layout).unwrap();
        assert_eq!(24, arena.peak_active_bytes());
        assert_eq!(24, arena.active_bytes);

        arena.pop(middle).unwrap();
        assert_eq!(middle, arena.push(&layout).unwrap());
        arena.pop(first).unwrap();
        arena.pop(middle).unwrap();
        assert_eq!(first.base, arena.push(&double).unwrap().base);
        arena.pop(last).unwrap();
        assert_eq!(16, arena.active_bytes);
        assert_eq!(24, arena.peak_active_bytes());
        assert_eq!(Err(VmFault::CorruptLifecycle), arena.pop(last));
        assert_eq!(16, arena.active_bytes);
    }

    #[test]
    fn multi_component_write_is_atomic() {
        let layout =
            FrameLayout::derive(&[value(vec![PhysicalAtom::I32, PhysicalAtom::Ref32])]).unwrap();
        let mut arena = FrameArena::new(8).unwrap();
        let frame = arena.push(&layout).unwrap();
        arena
            .write_value(
                frame.base,
                &layout,
                0,
                &[PhysicalValue::I32(7), PhysicalValue::Ref32(None)],
            )
            .unwrap();

        assert_eq!(
            Err(VmFault::InvalidValueType),
            arena.write_value(
                frame.base,
                &layout,
                0,
                &[PhysicalValue::I32(9), PhysicalValue::I64(11)],
            )
        );
        assert_eq!(7, arena.read_i32(frame.base, &layout, 0, 0).unwrap());
    }

    #[test]
    fn static_arena_stores_mixed_width_values_without_runtime_value_cells() {
        let layout = FrameLayout::derive_scalars(&[
            PhysicalAtom::I32,
            PhysicalAtom::I64,
            PhysicalAtom::Ref32,
        ])
        .unwrap();
        let mut statics = StaticArena::new(layout).unwrap();
        assert_eq!(RuntimeValue::I32(0), statics.read(0, 1).unwrap());
        assert_eq!(RuntimeValue::I64(0), statics.read(1, 2).unwrap());
        assert_eq!(RuntimeValue::Null, statics.read(2, 7).unwrap());

        let reference = Ref32::managed(16).unwrap();
        statics.write(0, 1, RuntimeValue::I32(7)).unwrap();
        statics.write(1, 2, RuntimeValue::I64(11)).unwrap();
        statics
            .write(2, 7, RuntimeValue::Reference(reference))
            .unwrap();
        assert_eq!(RuntimeValue::I32(7), statics.read(0, 1).unwrap());
        assert_eq!(RuntimeValue::I64(11), statics.read(1, 2).unwrap());
        assert_eq!(Some(reference), statics.reference(2).unwrap());
        assert_eq!(24, statics.reserved_bytes());
    }
}

#[path = "checkpoint/frame.rs"]
mod checkpoint_state;

#[cfg(test)]
mod prepared_window_tests {
    use super::*;

    #[test]
    fn window_confines_operands_and_tracks_initialized_bytes_at_nonzero_base() {
        let mut arena = FrameArena::new(32).unwrap();
        let layout = FrameLayout {
            byte_len: 8,
            alignment: 8,
            values: Box::new([]),
        };
        let first = arena.push(&layout).unwrap();
        let second = arena.push(&layout).unwrap();
        assert_ne!(first.base, second.base);
        {
            let mut window = arena.prepared_frame(second).unwrap();
            window.write(4, 123_u32.to_le_bytes()).unwrap();
            assert_eq!(window.read::<4>(4).unwrap(), 123_u32.to_le_bytes());
            assert_eq!(window.read::<8>(4), Err(VmFault::InvalidStoragePlan));
            assert_eq!(window.write(8, [1_u8]), Err(VmFault::InvalidStoragePlan));
            assert_eq!(window.read::<4>(u32::MAX), Err(VmFault::InvalidStoragePlan));
        }
        assert_eq!(arena.read_prepared::<8>(first, 0).unwrap(), [0; 8]);
        assert!(
            arena.initialized[second.base as usize..second.base as usize + 4]
                .iter()
                .all(|v| !v)
        );
        assert!(
            arena.initialized[second.base as usize + 4..second.base as usize + 8]
                .iter()
                .all(|v| *v)
        );
        assert!(arena
            .prepared_frame(FrameReservation {
                base: u32::MAX,
                byte_len: 8
            })
            .is_err());
    }
}
