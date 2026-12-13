use super::{
    error::{GuestTrap, VmFault},
    heap::{AllocationRequest, Heap, ReservedAllocation},
    image::{ExecutionImage, ResolvedLiteral},
    layout::{string_layout, StringEncoding, StringLayout},
    value::{Ref32, RuntimeValue},
};

// Enough for a signed 17-digit Double mantissa and a three-digit exponent.
const INLINE_SCALAR_UNITS: usize = 24;

#[derive(Clone, Copy, Debug)]
pub(super) enum StringBacking {
    Inline {
        units: [u16; INLINE_SCALAR_UNITS],
        start: u8,
        length: u8,
    },
    Literal(ResolvedLiteral),
    TypeName {
        index: usize,
        length: u32,
    },
    Managed {
        reference: Ref32,
        length: u32,
        encoding: StringEncoding,
    },
    CharArray {
        reference: Ref32,
        length: u32,
    },
}

impl StringBacking {
    pub(super) fn length(self) -> u32 {
        match self {
            Self::Inline { length, .. } => u32::from(length),
            Self::Literal(literal) => literal.code_units,
            Self::TypeName { length, .. } => length,
            Self::Managed { length, .. } => length,
            Self::CharArray { length, .. } => length,
        }
    }

    fn visit_root(self, visit: &mut impl FnMut(Ref32)) {
        match self {
            Self::Managed { reference, .. } | Self::CharArray { reference, .. } => visit(reference),
            Self::Inline { .. } | Self::Literal(_) | Self::TypeName { .. } => {}
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum PendingText {
    Hash {
        value: StringBacking,
        index: u32,
        hash: i32,
        destination: u16,
    },
    Equals {
        lhs: StringBacking,
        rhs: StringBacking,
        index: u32,
        destination: u16,
    },
    Compare {
        lhs: StringBacking,
        rhs: StringBacking,
        index: u32,
        destination: u16,
    },
}

impl PendingText {
    pub(super) fn visit_roots(self, mut visit: impl FnMut(Ref32)) {
        match self {
            Self::Hash { value, .. } => value.visit_root(&mut visit),
            Self::Equals { lhs, rhs, .. } | Self::Compare { lhs, rhs, .. } => {
                lhs.visit_root(&mut visit);
                rhs.visit_root(&mut visit);
            }
        }
    }

    pub(super) fn hash(
        image: &ExecutionImage,
        heap: &Heap,
        value: RuntimeValue,
        destination: u16,
    ) -> Result<Self, TextError> {
        Ok(Self::Hash {
            value: backing(image, heap, value)?,
            index: 0,
            hash: 0,
            destination,
        })
    }

    pub(super) fn equals(
        image: &ExecutionImage,
        heap: &Heap,
        lhs: RuntimeValue,
        rhs: RuntimeValue,
        destination: u16,
    ) -> Result<Self, TextError> {
        Ok(Self::Equals {
            lhs: backing(image, heap, lhs)?,
            rhs: backing(image, heap, rhs)?,
            index: 0,
            destination,
        })
    }

    pub(super) fn compare(
        image: &ExecutionImage,
        heap: &Heap,
        lhs: RuntimeValue,
        rhs: RuntimeValue,
        destination: u16,
    ) -> Result<Self, TextError> {
        Ok(Self::Compare {
            lhs: backing(image, heap, lhs)?,
            rhs: backing(image, heap, rhs)?,
            index: 0,
            destination,
        })
    }

    pub(super) fn resume(
        &mut self,
        image: &ExecutionImage,
        heap: &Heap,
        budget: u32,
    ) -> Result<(u32, Option<(u16, RuntimeValue)>), TextError> {
        let mut used = 0;
        match self {
            Self::Hash {
                value,
                index,
                hash,
                destination,
            } => {
                while *index < value.length() && used < budget {
                    let end = index.saturating_add(8).min(value.length());
                    while *index < end {
                        *hash = hash
                            .wrapping_mul(31)
                            .wrapping_add(i32::from(code_unit(image, heap, *value, *index)?));
                        *index += 1;
                    }
                    used += 1;
                }
                Ok((
                    used,
                    (*index == value.length()).then_some((*destination, RuntimeValue::I32(*hash))),
                ))
            }
            Self::Equals {
                lhs,
                rhs,
                index,
                destination,
            } => {
                if lhs.length() != rhs.length() {
                    return Ok((0, Some((*destination, RuntimeValue::Bool(false)))));
                }
                while *index < lhs.length() && used < budget {
                    let end = index.saturating_add(8).min(lhs.length());
                    while *index < end {
                        if code_unit(image, heap, *lhs, *index)?
                            != code_unit(image, heap, *rhs, *index)?
                        {
                            return Ok((used + 1, Some((*destination, RuntimeValue::Bool(false)))));
                        }
                        *index += 1;
                    }
                    used += 1;
                }
                Ok((
                    used,
                    (*index == lhs.length()).then_some((*destination, RuntimeValue::Bool(true))),
                ))
            }
            Self::Compare {
                lhs,
                rhs,
                index,
                destination,
            } => {
                let common = lhs.length().min(rhs.length());
                while *index < common && used < budget {
                    let end = index.saturating_add(8).min(common);
                    while *index < end {
                        let left = code_unit(image, heap, *lhs, *index)?;
                        let right = code_unit(image, heap, *rhs, *index)?;
                        if left != right {
                            return Ok((
                                used + 1,
                                Some((
                                    *destination,
                                    RuntimeValue::I32(i32::from(left) - i32::from(right)),
                                )),
                            ));
                        }
                        *index += 1;
                    }
                    used += 1;
                }
                Ok((
                    used,
                    (*index == common).then_some((
                        *destination,
                        RuntimeValue::I32(lhs.length() as i32 - rhs.length() as i32),
                    )),
                ))
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PendingConcat {
    lhs: StringBacking,
    lhs_start: u32,
    lhs_length: u32,
    rhs: StringBacking,
    rhs_start: u32,
    rhs_length: u32,
    destination: u16,
    scan: u32,
    latin1: bool,
    reservation: Option<ReservedAllocation>,
    layout: Option<StringLayout>,
    written: u32,
    collection_attempted: bool,
}

impl PendingConcat {
    pub(super) fn visit_roots(self, mut visit: impl FnMut(Ref32)) {
        self.lhs.visit_root(&mut visit);
        self.rhs.visit_root(&mut visit);
    }

    pub(super) fn scalar(
        value: RuntimeValue,
        form: u8,
        destination: u16,
    ) -> Result<Self, TextError> {
        let (units, start, length) = scalar_units(value, form)?;
        let source = StringBacking::Inline {
            units,
            start,
            length,
        };
        Ok(Self {
            lhs: source,
            lhs_start: 0,
            lhs_length: u32::from(length),
            rhs: StringBacking::Inline {
                units: [0; INLINE_SCALAR_UNITS],
                start: 0,
                length: 0,
            },
            rhs_start: 0,
            rhs_length: 0,
            destination,
            scan: 0,
            latin1: true,
            reservation: None,
            layout: None,
            written: 0,
            collection_attempted: false,
        })
    }

    pub(super) fn reference_default(
        image: &ExecutionImage,
        heap: &Heap,
        value: RuntimeValue,
        destination: u16,
    ) -> Result<Self, TextError> {
        let mut units = [0; INLINE_SCALAR_UNITS];
        let (lhs, rhs) = match value {
            RuntimeValue::Null => {
                units[..4].copy_from_slice(&[110, 117, 108, 108]);
                (
                    StringBacking::Inline {
                        units,
                        start: 0,
                        length: 4,
                    },
                    StringBacking::Inline {
                        units: [0; INLINE_SCALAR_UNITS],
                        start: 0,
                        length: 0,
                    },
                )
            }
            RuntimeValue::Reference(reference) => {
                let index = if let Some(ty) = image.reference_type(reference) {
                    image
                        .type_index(ty)
                        .ok_or(TextError::Fault(VmFault::InvalidResolvedId))?
                } else {
                    heap.runtime_type(reference)
                        .ok_or(TextError::Fault(VmFault::InvalidReference))?
                        as usize
                };
                let length = u32::try_from(
                    image
                        .type_name(index)
                        .ok_or(TextError::Fault(VmFault::InvalidResolvedId))?
                        .len(),
                )
                .map_err(|_| TextError::Fault(VmFault::AccountingOverflow))?;
                let identity = reference.to_bits();
                let mut start = INLINE_SCALAR_UNITS;
                let mut rest = identity;
                loop {
                    start -= 1;
                    units[start] = b"0123456789abcdef"[(rest & 15) as usize] as u16;
                    rest >>= 4;
                    if rest == 0 {
                        break;
                    }
                }
                start -= 1;
                units[start] = b'@' as u16;
                (
                    StringBacking::TypeName { index, length },
                    StringBacking::Inline {
                        units,
                        start: start as u8,
                        length: (INLINE_SCALAR_UNITS - start) as u8,
                    },
                )
            }
            _ => return Err(TextError::Fault(VmFault::InvalidValueType)),
        };
        lhs.length()
            .checked_add(rhs.length())
            .ok_or(TextError::Fault(VmFault::AccountingOverflow))?;
        Ok(Self {
            lhs,
            lhs_start: 0,
            lhs_length: lhs.length(),
            rhs,
            rhs_start: 0,
            rhs_length: rhs.length(),
            destination,
            scan: 0,
            latin1: true,
            reservation: None,
            layout: None,
            written: 0,
            collection_attempted: false,
        })
    }

    pub(super) fn new(
        image: &ExecutionImage,
        heap: &Heap,
        lhs: RuntimeValue,
        rhs: RuntimeValue,
        destination: u16,
    ) -> Result<Self, TextError> {
        let lhs = backing(image, heap, lhs)?;
        let rhs = backing(image, heap, rhs)?;
        lhs.length()
            .checked_add(rhs.length())
            .ok_or(TextError::Fault(VmFault::AccountingOverflow))?;
        Ok(Self {
            lhs,
            lhs_start: 0,
            lhs_length: lhs.length(),
            rhs,
            rhs_start: 0,
            rhs_length: rhs.length(),
            destination,
            scan: 0,
            latin1: true,
            reservation: None,
            layout: None,
            written: 0,
            collection_attempted: false,
        })
    }

    pub(super) fn substring(
        image: &ExecutionImage,
        heap: &Heap,
        value: RuntimeValue,
        start: i32,
        end: i32,
        destination: u16,
    ) -> Result<SubstringPlan, TextError> {
        let source = backing(image, heap, value)?;
        let length = i32::try_from(source.length())
            .map_err(|_| TextError::Fault(VmFault::InvalidReference))?;
        if start < 0 || end < start || end > length {
            return Err(TextError::Trap(GuestTrap::IndexOutOfBounds));
        }
        if start == 0 && end == length {
            return Ok(SubstringPlan::Identity(value));
        }
        if start == end {
            return Ok(SubstringPlan::Empty);
        }
        Ok(SubstringPlan::Build(Self {
            lhs: source,
            lhs_start: start as u32,
            lhs_length: (end - start) as u32,
            rhs: source,
            rhs_start: 0,
            rhs_length: 0,
            destination,
            scan: 0,
            latin1: true,
            reservation: None,
            layout: None,
            written: 0,
            collection_attempted: false,
        }))
    }

    pub(super) fn char_array(
        reference: Ref32,
        length: i32,
        start: i32,
        end: i32,
        destination: u16,
    ) -> Result<Self, TextError> {
        if start < 0 || end < start || end > length {
            return Err(TextError::Trap(GuestTrap::IndexOutOfBounds));
        }
        let source = StringBacking::CharArray {
            reference,
            length: length as u32,
        };
        Ok(Self {
            lhs: source,
            lhs_start: start as u32,
            lhs_length: (end - start) as u32,
            rhs: source,
            rhs_start: 0,
            rhs_length: 0,
            destination,
            scan: 0,
            latin1: true,
            reservation: None,
            layout: None,
            written: 0,
            collection_attempted: false,
        })
    }

    pub(super) fn resume(
        &mut self,
        image: &ExecutionImage,
        heap: &mut Heap,
        budget: u32,
    ) -> Result<(u32, Option<(u16, RuntimeValue)>), TextError> {
        let length = self.lhs_length + self.rhs_length;
        let mut used = 0;
        while self.scan < length && used < budget {
            let end = self.scan.saturating_add(8).min(length);
            while self.scan < end {
                self.latin1 &= self.source_unit(image, heap, self.scan)? <= 0xff;
                self.scan += 1;
            }
            used += 1;
        }
        if self.scan < length {
            return Ok((used, None));
        }
        if self.reservation.is_none() {
            let encoding = if self.latin1 {
                StringEncoding::Latin1
            } else {
                StringEncoding::Utf16
            };
            let layout = string_layout(encoding, length, heap.header_format())
                .map_err(|_| TextError::Fault(VmFault::AccountingOverflow))?;
            let ty = image
                .string_type()
                .ok_or(TextError::Fault(VmFault::InvalidResolvedId))?;
            self.reservation = match heap.reserve(AllocationRequest {
                block_bytes: layout.block_bytes,
                type_id: image
                    .type_id(ty)
                    .ok_or(TextError::Fault(VmFault::InvalidResolvedId))?,
            }) {
                Ok(reservation) => reservation,
                Err(fault) => return Err(TextError::Fault(fault)),
            };
            if self.reservation.is_none() {
                return Err(TextError::Exhausted {
                    used,
                    block_bytes: layout.block_bytes,
                    requested: layout.payload_bytes,
                    collection_attempted: self.collection_attempted,
                });
            }
            self.layout = Some(layout);
        }
        let layout = self
            .layout
            .ok_or(TextError::Fault(VmFault::CorruptLifecycle))?;
        let reservation = self
            .reservation
            .ok_or(TextError::Fault(VmFault::CorruptLifecycle))?;
        let initialized_bytes = layout.block_bytes - heap.payload_offset();
        while self.written < initialized_bytes && used < budget {
            let end = self.written.saturating_add(16).min(initialized_bytes);
            let mut chunk = [0_u8; 16];
            for offset in self.written..end {
                chunk[(offset - self.written) as usize] = if offset >= layout.payload_bytes {
                    0
                } else if offset < 4 {
                    length.to_le_bytes()[offset as usize]
                } else if offset == 4 {
                    u8::from(layout.encoding == StringEncoding::Utf16)
                } else if offset < 8 {
                    0
                } else {
                    let data = offset - 8;
                    match layout.encoding {
                        StringEncoding::Latin1 => self.source_unit(image, heap, data)? as u8,
                        StringEncoding::Utf16 => {
                            let unit = self.source_unit(image, heap, data / 2)?.to_le_bytes();
                            unit[(data % 2) as usize]
                        }
                    }
                };
            }
            heap.write_reserved(
                reservation,
                self.written,
                &chunk[..(end - self.written) as usize],
            )
            .map_err(TextError::Fault)?;
            self.written = end;
            used += 1;
        }
        if self.written < initialized_bytes {
            return Ok((used, None));
        }
        let reference = heap.commit(reservation).map_err(TextError::Fault)?;
        self.reservation = None;
        Ok((
            used,
            Some((self.destination, RuntimeValue::Reference(reference))),
        ))
    }

    pub(super) fn abort(self, heap: &mut Heap) -> Result<(), VmFault> {
        if let Some(reservation) = self.reservation {
            heap.abort(reservation)?;
        }
        Ok(())
    }

    pub(super) fn mark_collection_attempted(&mut self) {
        self.collection_attempted = true;
    }

    fn source_unit(
        &self,
        image: &ExecutionImage,
        heap: &Heap,
        index: u32,
    ) -> Result<u16, TextError> {
        if index < self.lhs_length {
            code_unit(image, heap, self.lhs, self.lhs_start + index)
        } else {
            code_unit(
                image,
                heap,
                self.rhs,
                self.rhs_start + index - self.lhs_length,
            )
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum HostReferenceSource<'a> {
    String(&'a [u16]),
    ByteArray(&'a [u8]),
}

impl HostReferenceSource<'_> {
    pub(super) fn len(self) -> usize {
        match self {
            Self::String(v) => v.len(),
            Self::ByteArray(v) => v.len(),
        }
    }
    pub(super) fn is_bytes(self) -> bool {
        matches!(self, Self::ByteArray(_))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HostReferenceLayout {
    String(StringLayout),
    ByteArray(super::layout::ArrayLayout),
}

impl HostReferenceLayout {
    fn block_bytes(self) -> u32 {
        match self {
            Self::String(v) => v.block_bytes,
            Self::ByteArray(v) => v.block_bytes,
        }
    }
    fn payload_bytes(self) -> u32 {
        match self {
            Self::String(v) => v.payload_bytes,
            Self::ByteArray(v) => v.payload_bytes,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PendingHostReference {
    destination: u16,
    pub(super) byte_array_type: Option<super::TypeKey>,
    scan: u32,
    latin1: bool,
    reservation: Option<ReservedAllocation>,
    layout: Option<HostReferenceLayout>,
    written: u32,
    collection_attempted: bool,
}

// A resumed window may intersect any part of the header, data or padding.
// Never touch bytes beyond this slice's paid initialization range.
fn write_byte_array_span(dst: &mut [u8], start: usize, data: &[u8], length: u32) {
    let header = u64::from(length).to_le_bytes();
    let header_len = header.len().saturating_sub(start).min(dst.len());
    let (prefix, rest) = dst.split_at_mut(header_len);
    if header_len != 0 {
        prefix.copy_from_slice(&header[start..start + header_len]);
    }
    let from = start.saturating_sub(header.len()).min(data.len());
    let count = (data.len() - from).min(rest.len());
    rest[..count].copy_from_slice(&data[from..from + count]);
    rest[count..].fill(0);
}

impl PendingHostReference {
    pub(super) const fn new(destination: u16) -> Self {
        Self {
            destination,
            byte_array_type: None,
            scan: 0,
            latin1: true,
            reservation: None,
            layout: None,
            written: 0,
            collection_attempted: false,
        }
    }

    pub(super) fn byte_array(destination: u16, ty: super::TypeKey) -> Self {
        Self {
            byte_array_type: Some(ty),
            ..Self::new(destination)
        }
    }

    pub(super) fn resume(
        &mut self,
        image: &ExecutionImage,
        heap: &mut Heap,
        source: HostReferenceSource<'_>,
        budget: u32,
    ) -> Result<(u32, Option<(u16, RuntimeValue)>), TextError> {
        let length = u32::try_from(source.len())
            .map_err(|_| TextError::Fault(VmFault::AccountingOverflow))?;
        if source.is_bytes() != self.byte_array_type.is_some() {
            return Err(TextError::Fault(VmFault::InvalidValueType));
        }
        let mut used = 0;
        match source {
            HostReferenceSource::ByteArray(_) => self.scan = length,
            HostReferenceSource::String(units) => {
                while self.scan < length && used < budget {
                    let end = self.scan.saturating_add(8).min(length);
                    while self.scan < end {
                        self.latin1 &= units[self.scan as usize] <= 0xff;
                        self.scan += 1;
                    }
                    used += 1;
                }
            }
        }
        if self.scan < length {
            return Ok((used, None));
        }
        if self.reservation.is_none() {
            let encoding = if self.latin1 {
                StringEncoding::Latin1
            } else {
                StringEncoding::Utf16
            };
            let (ty, layout) = if let Some(ty) = self.byte_array_type {
                if !matches!(
                    image.type_layout(ty),
                    Some(super::layout::RuntimeTypeLayout::Array {
                        element: super::layout::ValueWidth::I8
                    })
                ) {
                    return Err(TextError::Fault(VmFault::InvalidValueType));
                }
                (
                    ty,
                    HostReferenceLayout::ByteArray(
                        super::layout::array_layout(
                            super::layout::ValueWidth::I8,
                            length as i32,
                            heap.header_format(),
                        )
                        .map_err(|_| TextError::Fault(VmFault::AccountingOverflow))?,
                    ),
                )
            } else {
                (
                    image
                        .string_type()
                        .ok_or(TextError::Fault(VmFault::InvalidResolvedId))?,
                    HostReferenceLayout::String(
                        string_layout(encoding, length, heap.header_format())
                            .map_err(|_| TextError::Fault(VmFault::AccountingOverflow))?,
                    ),
                )
            };
            self.reservation = match heap.reserve(AllocationRequest {
                block_bytes: layout.block_bytes(),
                type_id: image
                    .type_id(ty)
                    .ok_or(TextError::Fault(VmFault::InvalidResolvedId))?,
            }) {
                Ok(reservation) => reservation,
                Err(fault) => return Err(TextError::Fault(fault)),
            };
            if self.reservation.is_none() {
                return Err(TextError::Exhausted {
                    used,
                    block_bytes: layout.block_bytes(),
                    requested: layout.payload_bytes(),
                    collection_attempted: self.collection_attempted,
                });
            }
            self.layout = Some(layout);
        }
        let layout = self
            .layout
            .ok_or(TextError::Fault(VmFault::CorruptLifecycle))?;
        let reservation = self
            .reservation
            .ok_or(TextError::Fault(VmFault::CorruptLifecycle))?;
        let initialized_bytes = layout.block_bytes() - heap.payload_offset();
        match (layout, source) {
            (HostReferenceLayout::ByteArray(_), HostReferenceSource::ByteArray(data)) => {
                // Initialization includes the indexed header and physical padding.
                // Keep the 16-byte charge and the exact cursor across short slices.
                let count =
                    (initialized_bytes - self.written).min((budget - used).saturating_mul(16));
                if count != 0 {
                    let dst = heap
                        .reserved_payload_mut(reservation, self.written, count)
                        .map_err(TextError::Fault)?;
                    write_byte_array_span(dst, self.written as usize, data, length);
                    self.written += count;
                    used += count.div_ceil(16);
                }
            }
            (HostReferenceLayout::String(layout), HostReferenceSource::String(units)) => {
                while self.written < initialized_bytes && used < budget {
                    let end = self.written.saturating_add(16).min(initialized_bytes);
                    let mut chunk = [0_u8; 16];
                    for offset in self.written..end {
                        chunk[(offset - self.written) as usize] = if offset >= layout.payload_bytes
                        {
                            0
                        } else if offset < 4 {
                            length.to_le_bytes()[offset as usize]
                        } else if offset == 4 {
                            u8::from(layout.encoding == StringEncoding::Utf16)
                        } else if offset < 8 {
                            0
                        } else {
                            let data = offset - 8;
                            match layout.encoding {
                                StringEncoding::Latin1 => units[data as usize] as u8,
                                StringEncoding::Utf16 => {
                                    units[(data / 2) as usize].to_le_bytes()[(data % 2) as usize]
                                }
                            }
                        };
                    }
                    heap.write_reserved(
                        reservation,
                        self.written,
                        &chunk[..(end - self.written) as usize],
                    )
                    .map_err(TextError::Fault)?;
                    self.written = end;
                    used += 1;
                }
            }
            _ => return Err(TextError::Fault(VmFault::CorruptLifecycle)),
        }
        if self.written < initialized_bytes {
            return Ok((used, None));
        }
        let reference = heap.commit(reservation).map_err(TextError::Fault)?;
        self.reservation = None;
        Ok((
            used,
            Some((self.destination, RuntimeValue::Reference(reference))),
        ))
    }

    pub(super) fn abort(self, heap: &mut Heap) -> Result<(), VmFault> {
        if let Some(reservation) = self.reservation {
            heap.abort(reservation)?;
        }
        Ok(())
    }

    pub(super) fn mark_collection_attempted(&mut self) {
        self.collection_attempted = true;
    }
}

pub(super) enum SubstringPlan {
    Identity(RuntimeValue),
    Empty,
    Build(PendingConcat),
}

pub(super) enum TextError {
    Trap(GuestTrap),
    Fault(VmFault),
    Exhausted {
        used: u32,
        block_bytes: u32,
        requested: u32,
        collection_attempted: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Utf8Error {
    Invalid,
    InsufficientCapacity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ConversionStatus {
    Pending,
    Complete(usize),
    Failed(Utf8Error),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ConversionStep {
    pub units: u32,
    pub status: ConversionStatus,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Utf16ToUtf8Cursor {
    input: usize,
    output: usize,
    strict: bool,
    terminal: bool,
}

impl Utf16ToUtf8Cursor {
    pub(super) const fn new(strict: bool) -> Self {
        Self {
            input: 0,
            output: 0,
            strict,
            terminal: false,
        }
    }

    pub(super) fn step(
        &mut self,
        input: &[u16],
        unpublished_output: &mut [u8],
        budget: u32,
    ) -> ConversionStep {
        if self.terminal {
            return ConversionStep {
                units: 0,
                status: ConversionStatus::Failed(Utf8Error::Invalid),
            };
        }
        let mut units = 0;
        while self.input < input.len() && units < budget {
            let chunk_start = self.input;
            while self.input - chunk_start < 8 && self.input < input.len() {
                let first = input[self.input];
                let (scalar, consumed) = if (0xd800..=0xdbff).contains(&first)
                    && input
                        .get(self.input + 1)
                        .is_some_and(|low| (0xdc00..=0xdfff).contains(low))
                {
                    if self.input - chunk_start == 7 {
                        break;
                    }
                    let low = input[self.input + 1];
                    (
                        char::from_u32(
                            0x1_0000
                                + ((u32::from(first) - 0xd800) << 10)
                                + (u32::from(low) - 0xdc00),
                        )
                        .unwrap(),
                        2,
                    )
                } else if (0xd800..=0xdfff).contains(&first) {
                    if self.strict {
                        self.terminal = true;
                        return ConversionStep {
                            units: units + 1,
                            status: ConversionStatus::Failed(Utf8Error::Invalid),
                        };
                    }
                    ('\u{fffd}', 1)
                } else {
                    (char::from_u32(u32::from(first)).unwrap(), 1)
                };
                let mut encoded = [0; 4];
                let bytes = scalar.encode_utf8(&mut encoded).as_bytes();
                let Some(end) = self.output.checked_add(bytes.len()) else {
                    self.terminal = true;
                    return ConversionStep {
                        units: units + 1,
                        status: ConversionStatus::Failed(Utf8Error::InsufficientCapacity),
                    };
                };
                let Some(destination) = unpublished_output.get_mut(self.output..end) else {
                    self.terminal = true;
                    return ConversionStep {
                        units: units + 1,
                        status: ConversionStatus::Failed(Utf8Error::InsufficientCapacity),
                    };
                };
                destination.copy_from_slice(bytes);
                self.output = end;
                self.input += consumed;
            }
            units += 1;
        }
        if self.input == input.len() {
            self.terminal = true;
            ConversionStep {
                units,
                status: ConversionStatus::Complete(self.output),
            }
        } else {
            ConversionStep {
                units,
                status: ConversionStatus::Pending,
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Utf8ToUtf16Cursor {
    input: usize,
    output: usize,
    strict: bool,
    terminal: bool,
}

impl Utf8ToUtf16Cursor {
    pub(super) const fn new(strict: bool) -> Self {
        Self {
            input: 0,
            output: 0,
            strict,
            terminal: false,
        }
    }

    pub(super) fn step(
        &mut self,
        input: &[u8],
        unpublished_output: &mut [u16],
        budget: u32,
    ) -> ConversionStep {
        if self.terminal {
            return ConversionStep {
                units: 0,
                status: ConversionStatus::Failed(Utf8Error::Invalid),
            };
        }
        let mut units = 0;
        while self.input < input.len() && units < budget {
            let chunk_start = self.output;
            while self.output - chunk_start < 8 && self.input < input.len() {
                let (scalar, consumed) = match decode_utf8_scalar(&input[self.input..]) {
                    Ok(decoded) => decoded,
                    Err(_invalid) if self.strict => {
                        self.terminal = true;
                        return ConversionStep {
                            units: units + 1,
                            status: ConversionStatus::Failed(Utf8Error::Invalid),
                        };
                    }
                    Err(invalid) => ('\u{fffd}', invalid),
                };
                let width = scalar.len_utf16();
                if self.output - chunk_start + width > 8 {
                    break;
                }
                let Some(end) = self.output.checked_add(width) else {
                    self.terminal = true;
                    return ConversionStep {
                        units: units + 1,
                        status: ConversionStatus::Failed(Utf8Error::InsufficientCapacity),
                    };
                };
                let Some(destination) = unpublished_output.get_mut(self.output..end) else {
                    self.terminal = true;
                    return ConversionStep {
                        units: units + 1,
                        status: ConversionStatus::Failed(Utf8Error::InsufficientCapacity),
                    };
                };
                scalar.encode_utf16(destination);
                self.output = end;
                self.input += consumed;
            }
            units += 1;
        }
        if self.input == input.len() {
            self.terminal = true;
            ConversionStep {
                units,
                status: ConversionStatus::Complete(self.output),
            }
        } else {
            ConversionStep {
                units,
                status: ConversionStatus::Pending,
            }
        }
    }
}

fn decode_utf8_scalar(input: &[u8]) -> Result<(char, usize), usize> {
    match core::str::from_utf8(input) {
        Ok(valid) => {
            let scalar = valid.chars().next().unwrap();
            Ok((scalar, scalar.len_utf8()))
        }
        Err(error) if error.valid_up_to() != 0 => {
            let valid = core::str::from_utf8(&input[..error.valid_up_to()]).unwrap();
            let scalar = valid.chars().next().unwrap();
            Ok((scalar, scalar.len_utf8()))
        }
        Err(error) => Err(error.error_len().unwrap_or(input.len()).max(1)),
    }
}

pub(super) fn utf16_to_utf8(
    input: &[u16],
    output: &mut [u8],
    strict: bool,
) -> Result<usize, Utf8Error> {
    let required = walk_utf16(input, strict, |_| {})?;
    if output.len() < required {
        return Err(Utf8Error::InsufficientCapacity);
    }
    let mut written = 0;
    walk_utf16(input, strict, |scalar| {
        let mut bytes = [0; 4];
        let encoded = scalar.encode_utf8(&mut bytes).as_bytes();
        output[written..written + encoded.len()].copy_from_slice(encoded);
        written += encoded.len();
    })?;
    Ok(written)
}

pub(super) fn utf8_to_utf16(
    input: &[u8],
    output: &mut [u16],
    strict: bool,
) -> Result<usize, Utf8Error> {
    let required = walk_utf8(input, strict, |_| {})?;
    if output.len() < required {
        return Err(Utf8Error::InsufficientCapacity);
    }
    let mut written = 0;
    walk_utf8(input, strict, |scalar| {
        let mut units = [0; 2];
        let encoded = scalar.encode_utf16(&mut units);
        output[written..written + encoded.len()].copy_from_slice(encoded);
        written += encoded.len();
    })?;
    Ok(written)
}

fn walk_utf16(input: &[u16], strict: bool, mut emit: impl FnMut(char)) -> Result<usize, Utf8Error> {
    let mut index = 0;
    let mut bytes = 0_usize;
    while index < input.len() {
        let unit = input[index];
        let scalar = if (0xd800..=0xdbff).contains(&unit)
            && input
                .get(index + 1)
                .is_some_and(|low| (0xdc00..=0xdfff).contains(low))
        {
            let low = input[index + 1];
            index += 2;
            char::from_u32(
                0x1_0000 + ((u32::from(unit) - 0xd800) << 10) + (u32::from(low) - 0xdc00),
            )
            .unwrap()
        } else if (0xd800..=0xdfff).contains(&unit) {
            if strict {
                return Err(Utf8Error::Invalid);
            }
            index += 1;
            '\u{fffd}'
        } else {
            index += 1;
            char::from_u32(u32::from(unit)).unwrap()
        };
        bytes = bytes
            .checked_add(scalar.len_utf8())
            .ok_or(Utf8Error::InsufficientCapacity)?;
        emit(scalar);
    }
    Ok(bytes)
}

fn walk_utf8(
    mut input: &[u8],
    strict: bool,
    mut emit: impl FnMut(char),
) -> Result<usize, Utf8Error> {
    let mut units = 0_usize;
    while !input.is_empty() {
        match core::str::from_utf8(input) {
            Ok(valid) => {
                for scalar in valid.chars() {
                    units = units
                        .checked_add(scalar.len_utf16())
                        .ok_or(Utf8Error::InsufficientCapacity)?;
                    emit(scalar);
                }
                break;
            }
            Err(error) => {
                let valid = core::str::from_utf8(&input[..error.valid_up_to()]).unwrap();
                for scalar in valid.chars() {
                    units = units
                        .checked_add(scalar.len_utf16())
                        .ok_or(Utf8Error::InsufficientCapacity)?;
                    emit(scalar);
                }
                if strict {
                    return Err(Utf8Error::Invalid);
                }
                units = units
                    .checked_add(1)
                    .ok_or(Utf8Error::InsufficientCapacity)?;
                emit('\u{fffd}');
                let invalid = error
                    .error_len()
                    .unwrap_or(input.len() - error.valid_up_to());
                input = &input[error.valid_up_to() + invalid..];
            }
        }
    }
    Ok(units)
}

pub(super) fn length(
    image: &ExecutionImage,
    heap: &Heap,
    value: RuntimeValue,
) -> Result<i32, TextError> {
    i32::try_from(backing(image, heap, value)?.length())
        .map_err(|_| TextError::Fault(VmFault::InvalidReference))
}

pub(super) fn get(
    image: &ExecutionImage,
    heap: &Heap,
    value: RuntimeValue,
    index: i32,
) -> Result<u16, TextError> {
    if index < 0 {
        return Err(TextError::Trap(GuestTrap::IndexOutOfBounds));
    }
    let value = backing(image, heap, value)?;
    if index as u32 >= value.length() {
        return Err(TextError::Trap(GuestTrap::IndexOutOfBounds));
    }
    code_unit(image, heap, value, index as u32)
}

#[cfg(test)]
pub(super) fn encoding(
    image: &ExecutionImage,
    heap: &Heap,
    value: RuntimeValue,
) -> Result<Option<StringEncoding>, TextError> {
    Ok(match backing(image, heap, value)? {
        StringBacking::Inline { .. } => {
            return Err(TextError::Fault(VmFault::InvalidReference));
        }
        StringBacking::Literal(_) | StringBacking::TypeName { .. } => None,
        StringBacking::Managed { encoding, .. } => Some(encoding),
        StringBacking::CharArray { .. } => {
            return Err(TextError::Fault(VmFault::InvalidReference));
        }
    })
}

pub(super) fn backing(
    image: &ExecutionImage,
    heap: &Heap,
    value: RuntimeValue,
) -> Result<StringBacking, TextError> {
    let RuntimeValue::Reference(reference) = value else {
        return if value == RuntimeValue::Null {
            Err(TextError::Trap(GuestTrap::NullReference))
        } else {
            Err(TextError::Fault(VmFault::InvalidValueType))
        };
    };
    if let Some(literal) = image.literal_reference(reference) {
        return Ok(StringBacking::Literal(literal));
    }
    if heap.managed_type(reference).map_err(TextError::Fault)?
        != image
            .string_type()
            .and_then(|ty| image.type_id(ty))
            .ok_or(TextError::Fault(VmFault::InvalidResolvedId))?
    {
        return Err(TextError::Fault(VmFault::InvalidReference));
    }
    let header = heap
        .read_payload(reference, 0, 8)
        .map_err(TextError::Fault)?;
    let length = u32::from_le_bytes(header[..4].try_into().unwrap());
    let encoding = match header[4] {
        0 => StringEncoding::Latin1,
        1 => StringEncoding::Utf16,
        _ => return Err(TextError::Fault(VmFault::CorruptHeap)),
    };
    Ok(StringBacking::Managed {
        reference,
        length,
        encoding,
    })
}

pub(super) fn code_unit(
    image: &ExecutionImage,
    heap: &Heap,
    value: StringBacking,
    index: u32,
) -> Result<u16, TextError> {
    match value {
        StringBacking::Inline { units, start, .. } => {
            Ok(units[usize::from(start) + index as usize])
        }
        StringBacking::TypeName { index: ty, .. } => image
            .type_name(ty)
            .and_then(|units| units.get(index as usize))
            .copied()
            .ok_or(TextError::Fault(VmFault::InvalidResolvedId)),
        StringBacking::Literal(literal) => {
            let offset = index as usize * 2;
            let bytes = image.literal_bytes(literal);
            Ok(u16::from_le_bytes([bytes[offset], bytes[offset + 1]]))
        }
        StringBacking::Managed {
            reference,
            encoding,
            ..
        } => match encoding {
            StringEncoding::Latin1 => Ok(u16::from(
                heap.read_payload(reference, 8 + index, 1)
                    .map_err(TextError::Fault)?[0],
            )),
            StringEncoding::Utf16 => {
                let bytes = heap
                    .read_payload(reference, 8 + index * 2, 2)
                    .map_err(TextError::Fault)?;
                Ok(u16::from_le_bytes(bytes[..2].try_into().unwrap()))
            }
        },
        StringBacking::CharArray { reference, .. } => {
            let bytes = heap
                .read_payload(reference, 8 + index * 2, 2)
                .map_err(TextError::Fault)?;
            Ok(u16::from_le_bytes(bytes[..2].try_into().unwrap()))
        }
    }
}

fn scalar_units(
    value: RuntimeValue,
    form: u8,
) -> Result<([u16; INLINE_SCALAR_UNITS], u8, u8), TextError> {
    let mut units = [0_u16; INLINE_SCALAR_UNITS];
    match (form, value) {
        (1 | 8, RuntimeValue::I32(value)) => {
            let negative = form == 1 && value < 0;
            let mut magnitude = if form == 8 {
                value as u32
            } else {
                value.unsigned_abs()
            };
            let mut start = units.len();
            loop {
                start -= 1;
                units[start] = u16::from(b'0') + (magnitude % 10) as u16;
                magnitude /= 10;
                if magnitude == 0 {
                    break;
                }
            }
            if negative {
                start -= 1;
                units[start] = u16::from(b'-');
            }
            Ok((units, start as u8, (units.len() - start) as u8))
        }
        (2 | 9, RuntimeValue::I64(value)) => {
            let negative = form == 2 && value < 0;
            let mut magnitude = if form == 9 {
                value as u64
            } else {
                value.unsigned_abs()
            };
            let mut start = units.len();
            loop {
                start -= 1;
                units[start] = u16::from(b'0') + (magnitude % 10) as u16;
                magnitude /= 10;
                if magnitude == 0 {
                    break;
                }
            }
            if negative {
                start -= 1;
                units[start] = u16::from(b'-');
            }
            Ok((units, start as u8, (units.len() - start) as u8))
        }
        (3, RuntimeValue::F32(bits)) => {
            let length = write_kotlin_f32(bits, &mut units)?;
            Ok((units, 0, length))
        }
        (4, RuntimeValue::F64(bits)) => {
            let length = write_kotlin_f64(bits, &mut units)?;
            Ok((units, 0, length))
        }
        (5, RuntimeValue::Bool(value)) => {
            let text: &[u8] = if value { b"true" } else { b"false" };
            for (destination, source) in units.iter_mut().zip(text.iter().copied()) {
                *destination = u16::from(source);
            }
            Ok((units, 0, text.len() as u8))
        }
        (6, RuntimeValue::Char(value)) => {
            units[0] = value;
            Ok((units, 0, 1))
        }
        _ => Err(TextError::Fault(VmFault::InvalidValueType)),
    }
}

fn write_kotlin_f32(bits: u32, units: &mut [u16; INLINE_SCALAR_UNITS]) -> Result<u8, TextError> {
    let value = f32::from_bits(bits);
    if value.is_nan() {
        return write_ascii(units, b"NaN");
    }
    if value == f32::INFINITY {
        return write_ascii(units, b"Infinity");
    }
    if value == f32::NEG_INFINITY {
        return write_ascii(units, b"-Infinity");
    }
    if bits & 0x7fff_ffff == 0 {
        return write_ascii(units, if bits >> 31 == 0 { b"0.0" } else { b"-0.0" });
    }
    let magnitude_bits = bits & 0x7fff_ffff;
    if magnitude_bits < 8 {
        let scaled = (magnitude_bits as u8) * 14;
        let mut tiny = [0_u8; 8];
        let mut length = 0_usize;
        if bits >> 31 != 0 {
            push_ascii(&mut tiny, &mut length, b'-')?;
        }
        push_ascii(&mut tiny, &mut length, b'0' + scaled / 10)?;
        push_ascii(&mut tiny, &mut length, b'.')?;
        push_ascii(&mut tiny, &mut length, b'0' + scaled % 10)?;
        push_ascii(&mut tiny, &mut length, b'E')?;
        push_ascii(&mut tiny, &mut length, b'-')?;
        push_ascii(&mut tiny, &mut length, b'4')?;
        push_ascii(&mut tiny, &mut length, b'5')?;
        return write_ascii(units, &tiny[..length]);
    }

    let mut buffer = ryu::Buffer::new();
    write_kotlin_decimal(buffer.format_finite(value).as_bytes(), units)
}

fn write_kotlin_f64(bits: u64, units: &mut [u16; INLINE_SCALAR_UNITS]) -> Result<u8, TextError> {
    let value = f64::from_bits(bits);
    if value.is_nan() {
        return write_ascii(units, b"NaN");
    }
    if value == f64::INFINITY {
        return write_ascii(units, b"Infinity");
    }
    if value == f64::NEG_INFINITY {
        return write_ascii(units, b"-Infinity");
    }
    if bits & 0x7fff_ffff_ffff_ffff == 0 {
        return write_ascii(units, if bits >> 63 == 0 { b"0.0" } else { b"-0.0" });
    }
    let mut buffer = ryu::Buffer::new();
    let shortest = buffer.format_finite(value).as_bytes();
    let mut digit_count = 0;
    let mut trailing_zeroes = 0;
    for byte in shortest
        .iter()
        .take_while(|byte| **byte != b'e' && **byte != b'E')
    {
        if byte.is_ascii_digit() && (*byte != b'0' || digit_count != 0) {
            digit_count += 1;
            trailing_zeroes = if *byte == b'0' {
                trailing_zeroes + 1
            } else {
                0
            };
        }
    }
    if digit_count - trailing_zeroes == 1 {
        // Java/Kotlin selects the nearest decimal of length one OR two when
        // one digit is enough to round-trip. This matters for subnormals.
        use core::fmt::Write;
        let mut nearest = FixedAscii {
            bytes: [0; INLINE_SCALAR_UNITS],
            length: 0,
        };
        write!(&mut nearest, "{value:.1e}")
            .map_err(|_| TextError::Fault(VmFault::AccountingOverflow))?;
        return write_kotlin_decimal(&nearest.bytes[..nearest.length], units);
    }
    write_kotlin_decimal(shortest, units)
}

struct FixedAscii {
    bytes: [u8; INLINE_SCALAR_UNITS],
    length: usize,
}

impl core::fmt::Write for FixedAscii {
    fn write_str(&mut self, value: &str) -> core::fmt::Result {
        let end = self
            .length
            .checked_add(value.len())
            .ok_or(core::fmt::Error)?;
        let target = self
            .bytes
            .get_mut(self.length..end)
            .ok_or(core::fmt::Error)?;
        target.copy_from_slice(value.as_bytes());
        self.length = end;
        Ok(())
    }
}

fn write_kotlin_decimal(
    shortest: &[u8],
    units: &mut [u16; INLINE_SCALAR_UNITS],
) -> Result<u8, TextError> {
    let mut output = [0_u8; INLINE_SCALAR_UNITS];
    let mut output_length = 0_usize;
    let mut offset = 0_usize;
    if shortest.first() == Some(&b'-') {
        push_ascii(&mut output, &mut output_length, b'-')?;
        offset = 1;
    }
    let exponent_offset = shortest[offset..]
        .iter()
        .position(|byte| *byte == b'e' || *byte == b'E')
        .map(|index| offset + index);
    let mantissa_end = exponent_offset.unwrap_or(shortest.len());
    let explicit_exponent = exponent_offset
        .map(|index| {
            core::str::from_utf8(&shortest[index + 1..])
                .ok()
                .and_then(|value| value.parse::<i32>().ok())
                .ok_or(TextError::Fault(VmFault::InvalidValueType))
        })
        .transpose()?
        .unwrap_or(0);
    let decimal_index = shortest[offset..mantissa_end]
        .iter()
        .position(|byte| *byte == b'.')
        .unwrap_or(mantissa_end - offset);
    let mut digits = [0_u8; 24];
    let mut digit_count = 0_usize;
    for byte in &shortest[offset..mantissa_end] {
        if *byte != b'.' {
            digits[digit_count] = *byte;
            digit_count += 1;
        }
    }
    let first = digits[..digit_count]
        .iter()
        .position(|byte| *byte != b'0')
        .ok_or(TextError::Fault(VmFault::InvalidValueType))?;
    let last = digits[..digit_count]
        .iter()
        .rposition(|byte| *byte != b'0')
        .ok_or(TextError::Fault(VmFault::InvalidValueType))?;
    let significant = &digits[first..=last];
    let scientific_exponent = decimal_index as i32 + explicit_exponent - first as i32 - 1;

    if (-3..=6).contains(&scientific_exponent) {
        let point = scientific_exponent + 1;
        if point <= 0 {
            push_ascii(&mut output, &mut output_length, b'0')?;
            push_ascii(&mut output, &mut output_length, b'.')?;
            for _ in 0..-point {
                push_ascii(&mut output, &mut output_length, b'0')?;
            }
            for byte in significant {
                push_ascii(&mut output, &mut output_length, *byte)?;
            }
        } else {
            let point = point as usize;
            for index in 0..point {
                push_ascii(
                    &mut output,
                    &mut output_length,
                    significant.get(index).copied().unwrap_or(b'0'),
                )?;
            }
            push_ascii(&mut output, &mut output_length, b'.')?;
            if point < significant.len() {
                for byte in &significant[point..] {
                    push_ascii(&mut output, &mut output_length, *byte)?;
                }
            } else {
                push_ascii(&mut output, &mut output_length, b'0')?;
            }
        }
    } else {
        push_ascii(&mut output, &mut output_length, significant[0])?;
        push_ascii(&mut output, &mut output_length, b'.')?;
        if significant.len() == 1 {
            push_ascii(&mut output, &mut output_length, b'0')?;
        } else {
            for byte in &significant[1..] {
                push_ascii(&mut output, &mut output_length, *byte)?;
            }
        }
        push_ascii(&mut output, &mut output_length, b'E')?;
        if scientific_exponent < 0 {
            push_ascii(&mut output, &mut output_length, b'-')?;
        }
        let magnitude = scientific_exponent.unsigned_abs();
        if magnitude >= 100 {
            push_ascii(
                &mut output,
                &mut output_length,
                b'0' + (magnitude / 100) as u8,
            )?;
        }
        if magnitude >= 10 {
            push_ascii(
                &mut output,
                &mut output_length,
                b'0' + ((magnitude / 10) % 10) as u8,
            )?;
        }
        push_ascii(
            &mut output,
            &mut output_length,
            b'0' + (magnitude % 10) as u8,
        )?;
    }
    write_ascii(units, &output[..output_length])
}

fn push_ascii<const N: usize>(
    output: &mut [u8; N],
    length: &mut usize,
    byte: u8,
) -> Result<(), TextError> {
    let slot = output
        .get_mut(*length)
        .ok_or(TextError::Fault(VmFault::AccountingOverflow))?;
    *slot = byte;
    *length += 1;
    Ok(())
}

fn write_ascii(units: &mut [u16; INLINE_SCALAR_UNITS], ascii: &[u8]) -> Result<u8, TextError> {
    if ascii.len() > units.len() {
        return Err(TextError::Fault(VmFault::AccountingOverflow));
    }
    for (unit, byte) in units.iter_mut().zip(ascii) {
        *unit = u16::from(*byte);
    }
    Ok(ascii.len() as u8)
}

#[cfg(test)]
mod double_format_tests {
    use super::{write_kotlin_f64, INLINE_SCALAR_UNITS};

    #[test]
    fn double_decimal_round_trips_finite_values_in_a_fixed_buffer() {
        let mut bits = 0x243f_6a88_85a3_08d3_u64;
        for _ in 0..10000 {
            bits = bits
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let value = f64::from_bits(bits);
            if !value.is_finite() {
                continue;
            }
            let mut units = [0; INLINE_SCALAR_UNITS];
            let length = write_kotlin_f64(bits, &mut units)
                .unwrap_or_else(|_| panic!("formatting failed for {bits:016x}"));
            let text = String::from_utf16(&units[..usize::from(length)]).unwrap();
            let parsed: f64 = text.parse().unwrap();
            assert_eq!(bits, parsed.to_bits(), "{text}");
        }
    }
}

#[path = "checkpoint/text.rs"]
mod checkpoint_state;
