use compukter_vm::{
    AdmissionError, CompilationRequest, ComputerDirectoryListing, ComputerFileChunk,
    ComputerFileKind, ComputerFileMetadata, ComputerFileStat, ComputerResourceSnapshot,
    EntryArgumentLimit, ExecutableRevision, FileSystemLimits, HostFailureKind, HostValueType,
    QuotaKind, RunError, StoreHealth, StoreOpenError, TerminalCell, TerminalChange, TerminalDevice,
    TerminalSnapshot, TerminalUpdate,
};

const MAXIMUM_ADDON_CAPABILITIES: usize = 28;
const MAXIMUM_CAPABILITY_OPERATIONS: usize = 256;
const MAXIMUM_OPERATION_ARGUMENTS: usize = 32;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecodedCapabilitySchema {
    pub namespace: String,
    pub name: String,
    pub abi_major: u16,
    pub abi_minor: u16,
    pub operations: Vec<DecodedOperationSchema>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecodedOperationSchema {
    pub arguments: Vec<HostValueType>,
    pub result: HostValueType,
    pub asynchronous: bool,
    pub result_record: Option<compukter_vm::HostRecordSchema>,
}

pub(crate) fn decode_capability_schemas(bytes: &[u8]) -> Option<Vec<DecodedCapabilitySchema>> {
    let mut decoder = CapabilitySchemaDecoder::new(bytes);
    if bytes.len() > 65_536 {
        return None;
    }
    let version = decoder.u8()?;
    if !matches!(version, 1 | 2) {
        return None;
    }
    let count = usize::from(decoder.u8()?);
    if count > MAXIMUM_ADDON_CAPABILITIES {
        return None;
    }
    let mut schemas = Vec::with_capacity(count);
    for _ in 0..count {
        let namespace = decoder.component()?;
        let name = decoder.component()?;
        let abi_major = decoder.u16()?;
        let abi_minor = decoder.u16()?;
        let operation_count = usize::from(decoder.u16()?);
        if abi_major == 0 || operation_count == 0 || operation_count > MAXIMUM_CAPABILITY_OPERATIONS
        {
            return None;
        }
        if schemas.iter().any(|schema: &DecodedCapabilitySchema| {
            schema.namespace == namespace && schema.name == name && schema.abi_major == abi_major
        }) {
            return None;
        }
        let mut operations = Vec::with_capacity(operation_count);
        for _ in 0..operation_count {
            let asynchronous = match decoder.u8()? {
                0 => false,
                1 => true,
                _ => return None,
            };
            let result = decoder.value_type()?;
            let argument_count = usize::from(decoder.u8()?);
            if argument_count > MAXIMUM_OPERATION_ARGUMENTS {
                return None;
            }
            let mut arguments = Vec::with_capacity(argument_count);
            for _ in 0..argument_count {
                let argument = decoder.value_type()?;
                if argument == HostValueType::Record {
                    return None;
                }
                arguments.push(argument);
            }
            let result_record = if result == HostValueType::Record {
                if version != 2 || !asynchronous {
                    return None;
                }
                let record = decoder.record(1, &mut 0, &mut 0)?;
                if !record.validate() {
                    return None;
                }
                Some(record)
            } else {
                None
            };
            operations.push(DecodedOperationSchema {
                arguments,
                result,
                asynchronous,
                result_record,
            });
        }
        schemas.push(DecodedCapabilitySchema {
            namespace,
            name,
            abi_major,
            abi_minor,
            operations,
        });
    }
    let has_record = schemas.iter().any(|schema| {
        schema
            .operations
            .iter()
            .any(|operation| operation.result_record.is_some())
    });
    (decoder.end() && (version == 2) == has_record).then_some(schemas)
}

struct CapabilitySchemaDecoder<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> CapabilitySchemaDecoder<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn u8(&mut self) -> Option<u8> {
        let value = *self.bytes.get(self.offset)?;
        self.offset += 1;
        Some(value)
    }

    fn u16(&mut self) -> Option<u16> {
        let end = self.offset.checked_add(2)?;
        let value = u16::from_le_bytes(self.bytes.get(self.offset..end)?.try_into().ok()?);
        self.offset = end;
        Some(value)
    }

    fn component(&mut self) -> Option<String> {
        let length = usize::from(self.u8()?);
        if length == 0 || length > 64 {
            return None;
        }
        let end = self.offset.checked_add(length)?;
        let bytes = self.bytes.get(self.offset..end)?;
        let first = *bytes.first()?;
        if !first.is_ascii_lowercase()
            || !bytes
                .iter()
                .all(|value| value.is_ascii_lowercase() || value.is_ascii_digit() || *value == b'-')
        {
            return None;
        }
        self.offset = end;
        String::from_utf8(bytes.to_vec()).ok()
    }

    fn value_type(&mut self) -> Option<HostValueType> {
        Some(match self.u8()? {
            0 => HostValueType::Unit,
            1 => HostValueType::I32,
            2 => HostValueType::I64,
            3 => HostValueType::F32,
            4 => HostValueType::F64,
            5 => HostValueType::Bool,
            6 => HostValueType::Char,
            7 => HostValueType::String,
            8 => HostValueType::Record,
            9 => HostValueType::ByteArray,
            _ => return None,
        })
    }

    fn name(&mut self, qualified: bool) -> Option<String> {
        let length = if qualified {
            usize::from(self.u16()?)
        } else {
            usize::from(self.u8()?)
        };
        if length == 0 || length > if qualified { 256 } else { 64 } {
            return None;
        }
        let end = self.offset.checked_add(length)?;
        let bytes = self.bytes.get(self.offset..end)?;
        self.offset = end;
        let value = std::str::from_utf8(bytes).ok()?;
        fn identifier(value: &str) -> bool {
            let first = value.as_bytes().first().copied().unwrap_or(0);
            (first.is_ascii_alphabetic() || first == b'_')
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        }
        if qualified {
            if !value.contains('.') || !value.split('.').all(identifier) {
                return None;
            }
        } else if !identifier(value) {
            return None;
        }
        Some(value.into())
    }

    fn record(
        &mut self,
        depth: usize,
        nodes: &mut usize,
        fields: &mut usize,
    ) -> Option<compukter_vm::HostRecordSchema> {
        use compukter_vm::{HostRecordField, HostRecordSchema};
        if depth > 8 {
            return None;
        }
        *nodes += 1;
        if *nodes > 32 {
            return None;
        }
        let type_name = self.name(true)?;
        let count = usize::from(self.u8()?);
        *fields += count;
        if count == 0 || *fields > 64 {
            return None;
        }
        let mut members = Vec::with_capacity(count);
        for _ in 0..count {
            let name = self.name(false)?;
            let value_type = self.value_type()?;
            if matches!(value_type, HostValueType::Unit | HostValueType::ByteArray) {
                return None;
            }
            let record = if value_type == HostValueType::Record {
                Some(Box::new(self.record(depth + 1, nodes, fields)?))
            } else {
                None
            };
            if value_type == HostValueType::String {
                *nodes += 1;
                if *nodes > 32 {
                    return None;
                }
            }
            if members
                .iter()
                .any(|field: &HostRecordField| field.name == name)
            {
                return None;
            }
            members.push(HostRecordField {
                name,
                value_type,
                record,
            });
        }
        Some(HostRecordSchema {
            type_name,
            fields: members,
        })
    }

    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let end = self.offset.checked_add(N)?;
        let value = self.bytes.get(self.offset..end)?.try_into().ok()?;
        self.offset = end;
        Some(value)
    }

    fn record_value(
        &mut self,
        depth: usize,
        nodes: &mut usize,
        fields: &mut usize,
        units: &mut usize,
    ) -> Option<compukter_vm::HostRecordValue> {
        use compukter_vm::{HostRecordMember, HostRecordScalar as Value, HostRecordValue};
        if depth > 8 {
            return None;
        }
        *nodes += 1;
        if *nodes > 32 {
            return None;
        }
        let type_name = self.name(true)?;
        let count = usize::from(self.u8()?);
        *fields += count;
        if count == 0 || *fields > 64 {
            return None;
        }
        let mut members = Vec::with_capacity(count);
        for _ in 0..count {
            let name = self.name(false)?;
            let value = match self.u8()? {
                1 => Value::I32(i32::from_le_bytes(self.take()?)),
                2 => Value::I64(i64::from_le_bytes(self.take()?)),
                3 => Value::F32(u32::from_le_bytes(self.take()?)),
                4 => Value::F64(u64::from_le_bytes(self.take()?)),
                5 => match self.u8()? {
                    0 => Value::Bool(false),
                    1 => Value::Bool(true),
                    _ => return None,
                },
                6 => Value::Char(self.u16()?),
                7 => {
                    let count = usize::from(self.u16()?);
                    *units += count;
                    *nodes += 1;
                    if *units > 4096 || *nodes > 32 {
                        return None;
                    }
                    let mut text = Vec::with_capacity(count);
                    for _ in 0..count {
                        text.push(self.u16()?);
                    }
                    Value::String(text)
                }
                8 => Value::Record(Box::new(self.record_value(
                    depth + 1,
                    nodes,
                    fields,
                    units,
                )?)),
                _ => return None,
            };
            if members
                .iter()
                .any(|field: &HostRecordMember| field.name == name)
            {
                return None;
            }
            members.push(HostRecordMember { name, value });
        }
        Some(HostRecordValue {
            type_name,
            fields: members,
        })
    }

    fn end(&self) -> bool {
        self.offset == self.bytes.len()
    }
}

pub(crate) fn encode_resource_snapshot(snapshot: ComputerResourceSnapshot) -> Vec<u8> {
    let values = [
        snapshot.fixed_guest_units,
        snapshot.dynamic_guest_units,
        snapshot.maintenance_units,
        snapshot.entered_blocks,
        snapshot.executed_instructions,
        snapshot.heap_capacity_bytes,
        snapshot.heap_used_bytes,
        snapshot.live_objects,
        snapshot.mutable_execution_resident_bytes,
        snapshot.task_capacity,
        snapshot.live_tasks,
        snapshot.runnable_tasks,
        snapshot.suspended_tasks,
        snapshot.completed_tasks,
        snapshot.filesystem_logical_bytes,
        snapshot.filesystem_logical_capacity_bytes,
    ];
    let jvm_maximum = i64::MAX as u64;
    let saturated = snapshot.counters_saturated || values.iter().any(|value| *value > jvm_maximum);
    let mut encoder = Encoder::new(2);
    encoder.u8(u8::from(saturated));
    for value in values {
        encoder.u64(value.min(jvm_maximum));
    }
    encoder.u32(snapshot.filesystem_nodes);
    encoder.u32(snapshot.filesystem_node_capacity);
    encoder.finish()
}

pub(crate) fn encode_executable_revision(revision: ExecutableRevision) -> Vec<u8> {
    let mut encoder = Encoder::new(1);
    match revision {
        ExecutableRevision::Absent => encoder.u8(0),
        ExecutableRevision::Present(generation) => {
            encoder.u8(1);
            encoder.u64(generation);
        }
    }
    encoder.finish()
}

#[cfg(test)]
use crate::bridge::OwnedMergeEntry;
use crate::bridge::{
    CreateError, OwnedMerge, OwnedOutcome, OwnedRequest, OwnedValue, StoreCreateError,
};
use crate::handle_table::HandleError;
#[cfg(test)]
use compukter_vm::ResidentStorageComponent;

pub(crate) fn encode_create(outcome: Result<u64, CreateError>) -> Vec<u8> {
    let encoder = match outcome {
        Ok(handle) => {
            let mut encoder = Encoder::new(0);
            encoder.u64(handle);
            return encoder.finish();
        }
        Err(CreateError::Verification) => Encoder::new(1),
        Err(CreateError::Admission(error)) => {
            let mut encoder = Encoder::new(2);
            encoder.u16(admission_code(error));
            encoder
        }
        Err(CreateError::Run(error)) => {
            let mut encoder = Encoder::new(3);
            encoder.u16(run_code(error));
            encoder
        }
        Err(CreateError::Process(error)) => {
            let mut encoder = Encoder::new(5);
            encoder.u8(error.code() as u8);
            encoder
        }
        Err(CreateError::Handle(error)) => {
            let mut encoder = Encoder::new(4);
            encoder.u8(handle_code(error));
            encoder
        }
    };
    encoder.finish()
}

pub(crate) fn encode_store_open(outcome: Result<u64, StoreCreateError>) -> Vec<u8> {
    let mut encoder = Encoder::new(1);
    match outcome {
        Ok(handle) => {
            encoder.u8(0);
            encoder.u64(handle);
        }
        Err(StoreCreateError::Open(error)) => encoder.u8(match error {
            StoreOpenError::RootNotAbsolute => 1,
            StoreOpenError::RootNotCanonical => 2,
            StoreOpenError::RootNotDirectory => 3,
            StoreOpenError::Locked => 4,
            StoreOpenError::Io => 5,
        }),
        Err(StoreCreateError::Handle(error)) => {
            encoder.u8(6);
            encoder.u8(handle_code(error));
        }
    }
    encoder.finish()
}

pub(crate) fn encode_store_health(health: StoreHealth) -> Vec<u8> {
    vec![
        1,
        match health {
            StoreHealth::Active => 0,
            StoreHealth::Draining => 1,
            StoreHealth::Faulted => 2,
            StoreHealth::Closed => 3,
        },
    ]
}

pub(crate) fn encode_store_generation(generation: u64) -> Vec<u8> {
    let mut encoder = Encoder::new(1);
    encoder.u64(generation);
    encoder.finish()
}

pub(crate) fn encode_filesystem_stat(stat: &ComputerFileStat) -> Vec<u8> {
    let mut encoder = Encoder::new(1);
    encoder.file_kind(stat.metadata.kind);
    encoder.u8(u8::from(stat.metadata.executable));
    encoder.u8(0);
    encoder.u64(stat.metadata.logical_size);
    encoder.u64(stat.metadata.generation);
    encoder.u64(stat.filesystem_generation);
    encoder.finish()
}

pub(crate) fn encode_filesystem_list(listing: &ComputerDirectoryListing) -> Option<Vec<u8>> {
    let mut encoder = Encoder::new(1);
    encoder.u64(listing.filesystem_generation);
    encoder.u64(listing.directory_generation);
    encoder.u8(u8::from(listing.complete));
    encoder
        .u32(u32::try_from(listing.entries.len()).expect("bounded directory entry count fits u32"));
    for entry in &listing.entries {
        encoder.short_bytes(entry.name.as_bytes())?;
        encoder.file_metadata(&entry.metadata);
    }
    Some(encoder.finish())
}

pub(crate) fn encode_filesystem_chunk(chunk: &ComputerFileChunk) -> Vec<u8> {
    let mut encoder = Encoder::new(1);
    encoder.u64(chunk.generation);
    encoder.u64(chunk.next_offset);
    encoder.u8(u8::from(chunk.eof));
    encoder.bytes(&chunk.bytes);
    encoder.finish()
}

pub(crate) fn decode_filesystem_limits(bytes: &[u8]) -> Option<FileSystemLimits> {
    if bytes.is_empty() {
        return Some(FileSystemLimits::default());
    }
    let mut decoder = LimitsDecoder::new(bytes);
    if decoder.u8()? != 1 {
        return None;
    }
    let limits = FileSystemLimits {
        maximum_path_bytes: decoder.usize()?,
        maximum_component_bytes: decoder.usize()?,
        maximum_components: decoder.usize()?,
        maximum_logical_bytes: decoder.positive_u64()?,
        maximum_file_bytes: decoder.positive_u64()?,
        maximum_nodes: decoder.u32()?,
        maximum_directory_entries: decoder.u32()?,
        maximum_open_handles: decoder.u32()?,
        maximum_io_bytes: decoder.usize()?,
        maximum_system_image_bytes: decoder.usize()?,
        maximum_journal_record_bytes: decoder.usize()?,
        maximum_journal_payload_bytes: decoder.usize()?,
        maximum_checkpoint_bytes: decoder.usize()?,
        maximum_recovery_records: decoder.usize()?,
        maximum_recovery_bytes: decoder.usize()?,
        maximum_persistence_queue_records: decoder.usize()?,
        maximum_persistence_queue_bytes: decoder.usize()?,
    };
    decoder.end().then_some(limits)
}

struct LimitsDecoder<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> LimitsDecoder<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn u8(&mut self) -> Option<u8> {
        let value = *self.bytes.get(self.offset)?;
        self.offset += 1;
        Some(value)
    }

    fn positive_u64(&mut self) -> Option<u64> {
        let end = self.offset.checked_add(8)?;
        let value = u64::from_le_bytes(self.bytes.get(self.offset..end)?.try_into().ok()?);
        self.offset = end;
        (value != 0).then_some(value)
    }

    fn usize(&mut self) -> Option<usize> {
        usize::try_from(self.positive_u64()?).ok()
    }

    fn u32(&mut self) -> Option<u32> {
        u32::try_from(self.positive_u64()?).ok()
    }

    fn end(&self) -> bool {
        self.offset == self.bytes.len()
    }
}

pub(crate) fn encode_outcome(outcome: OwnedOutcome) -> Vec<u8> {
    let encoder = match outcome {
        OwnedOutcome::SliceExhausted => Encoder::new(0),
        OwnedOutcome::ProcessEntered(id) => {
            let mut encoder = Encoder::new(13);
            encoder.u64(id);
            encoder
        }
        OwnedOutcome::ProcessExited(id) => {
            let mut encoder = Encoder::new(14);
            encoder.u64(id);
            encoder
        }
        OwnedOutcome::ProcessReplaced { previous, current } => {
            let mut encoder = Encoder::new(15);
            encoder.u64(previous);
            encoder.u64(current);
            encoder
        }
        OwnedOutcome::WaitingForHostQuota => Encoder::new(11),
        OwnedOutcome::HostRequestBatch(requests) => {
            let mut encoder = Encoder::new(1);
            encoder.u32(u32::try_from(requests.len()).expect("bounded request batch fits u32"));
            for request in &requests {
                encoder.request(request);
            }
            encoder
        }
        OwnedOutcome::AllocationExhausted(value, trace) => {
            let mut encoder = Encoder::new(2);
            encoder.u8(u8::from(value.collection_attempted));
            encoder.bytes(trace.as_bytes());
            encoder
        }
        OwnedOutcome::QuotaExhausted(value) => {
            let mut encoder = Encoder::new(3);
            encoder.u8(match value.kind {
                QuotaKind::HostRequestCodeUnits => 0,
                QuotaKind::HostRequestBytes => 3,
                QuotaKind::HostRequests => 1,
                QuotaKind::AcceptedResponses => 2,
            });
            encoder.u64(value.limit);
            encoder.u64(value.consumed);
            encoder
        }
        OwnedOutcome::Halted(value) => {
            let mut encoder = Encoder::new(4);
            match value {
                Some(value) => {
                    encoder.u8(1);
                    encoder.value(&value);
                }
                None => encoder.u8(0),
            }
            encoder
        }
        OwnedOutcome::Crashed(value, trace) => {
            let mut encoder = Encoder::new(5);
            encoder.u8(value as u8);
            encoder.bytes(trace.as_bytes());
            encoder
        }
        OwnedOutcome::Faulted(value, trace) => {
            let mut encoder = Encoder::new(6);
            encoder.u8(value as u8);
            encoder.bytes(trace.as_bytes());
            encoder
        }
        OwnedOutcome::HostFailed(value) => {
            let mut encoder = Encoder::new(7);
            encoder.u8(host_failure_code(value.kind()));
            encoder.bytes(value.detail().as_bytes());
            encoder
        }
        OwnedOutcome::UncaughtException(diagnostic) => {
            let mut encoder = Encoder::new(12);
            encoder.bytes(diagnostic.as_bytes());
            encoder
        }
        OwnedOutcome::WaitingForTerminalEvent => Encoder::new(9),
        OwnedOutcome::CompilationRequested { token } => {
            let mut encoder = Encoder::new(10);
            encoder.u64(token);
            encoder
        }
    };
    encoder.finish()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CompilationEncodeError;

pub(crate) fn compilation_request_size(request: &CompilationRequest) -> Option<usize> {
    let mut size = 2_usize.checked_add(8)?.checked_add(4)?;
    u32::try_from(request.sources.len()).ok()?;
    for source in &request.sources {
        u32::try_from(source.path.len()).ok()?;
        u32::try_from(source.utf8.len()).ok()?;
        size = size
            .checked_add(4)?
            .checked_add(source.path.len())?
            .checked_add(4)?
            .checked_add(source.utf8.len())?;
    }
    Some(size)
}

pub(crate) fn encode_compilation_request_into(
    output: &mut [u8],
    request: &CompilationRequest,
) -> Result<usize, CompilationEncodeError> {
    let required = compilation_request_size(request).ok_or(CompilationEncodeError)?;
    if output.len() < required {
        return Err(CompilationEncodeError);
    }
    let mut offset = 0;
    write_compilation_bytes(output, &mut offset, &request.version.to_le_bytes())?;
    write_compilation_bytes(output, &mut offset, &request.token.to_le_bytes())?;
    write_compilation_bytes(
        output,
        &mut offset,
        &u32::try_from(request.sources.len())
            .map_err(|_| CompilationEncodeError)?
            .to_le_bytes(),
    )?;
    for source in &request.sources {
        write_compilation_bytes(
            output,
            &mut offset,
            &u32::try_from(source.path.len())
                .map_err(|_| CompilationEncodeError)?
                .to_le_bytes(),
        )?;
        write_compilation_bytes(output, &mut offset, source.path.as_bytes())?;
        write_compilation_bytes(
            output,
            &mut offset,
            &u32::try_from(source.utf8.len())
                .map_err(|_| CompilationEncodeError)?
                .to_le_bytes(),
        )?;
        write_compilation_bytes(output, &mut offset, &source.utf8)?;
    }
    debug_assert_eq!(required, offset);
    Ok(offset)
}

fn write_compilation_bytes(
    output: &mut [u8],
    offset: &mut usize,
    value: &[u8],
) -> Result<(), CompilationEncodeError> {
    let end = offset
        .checked_add(value.len())
        .ok_or(CompilationEncodeError)?;
    output
        .get_mut(*offset..end)
        .ok_or(CompilationEncodeError)?
        .copy_from_slice(value);
    *offset = end;
    Ok(())
}

#[cfg(test)]
fn encode_terminal_full(snapshot: TerminalSnapshot) -> Vec<u8> {
    let mut encoder = Encoder::new(2);
    encoder.u64(snapshot.revision());
    encoder.u16(compukter_vm::TERMINAL_WIDTH);
    encoder.u16(compukter_vm::TERMINAL_HEIGHT);
    encoder.u32(u32::try_from(snapshot.cells().len()).expect("terminal cell count fits u32"));
    for cell in snapshot.cells() {
        encoder.cell(*cell);
    }
    encoder.u16(snapshot.cursor_position().x());
    encoder.u16(snapshot.cursor_position().y());
    encoder.u8(u8::from(snapshot.cursor_visible()));
    encoder.u64(snapshot.history_start());
    encoder.u32(snapshot.history_cells().len() as u32);
    for cell in snapshot.history_cells() {
        encoder.cell(*cell);
    }
    encoder.finish()
}

#[cfg(test)]
fn encode_terminal_update(update: TerminalUpdate) -> Vec<u8> {
    match update {
        TerminalUpdate::Unchanged { revision } => {
            let mut encoder = Encoder::new(0);
            encoder.u64(revision);
            encoder.finish()
        }
        TerminalUpdate::Delta(delta) => {
            let mut encoder = Encoder::new(1);
            encoder.u64(delta.base_revision());
            encoder.u64(delta.target_revision());
            encoder
                .u32(u32::try_from(delta.changes().len()).expect("terminal change count fits u32"));
            for change in delta.changes() {
                encoder.change(change);
            }
            encoder.finish()
        }
        TerminalUpdate::Full(snapshot) => encode_terminal_full(snapshot),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TerminalEncodeError;

pub(crate) fn encode_terminal_full_into(
    output: &mut [u8],
    terminal: &TerminalDevice,
) -> Result<usize, TerminalEncodeError> {
    encode_terminal_cells_into(
        output,
        terminal.revision(),
        terminal.logical_cells(),
        terminal.cursor_position(),
        terminal.cursor_visible(),
        terminal.history_start(),
        terminal.history_cells(),
    )
}

fn encode_terminal_snapshot_into(
    output: &mut [u8],
    snapshot: &TerminalSnapshot,
) -> Result<usize, TerminalEncodeError> {
    encode_terminal_cells_into(
        output,
        snapshot.revision(),
        snapshot.cells().iter().copied(),
        snapshot.cursor_position(),
        snapshot.cursor_visible(),
        snapshot.history_start(),
        snapshot.history_cells().iter().copied(),
    )
}

fn encode_terminal_cells_into(
    output: &mut [u8],
    revision: u64,
    cells: impl ExactSizeIterator<Item = TerminalCell>,
    cursor: compukter_vm::TerminalPosition,
    cursor_visible: bool,
    history_start: u64,
    history_cells: impl ExactSizeIterator<Item = TerminalCell>,
) -> Result<usize, TerminalEncodeError> {
    let mut encoder = SliceEncoder::new(output, 2)?;
    encoder.u64(revision)?;
    encoder.u16(compukter_vm::TERMINAL_WIDTH)?;
    encoder.u16(compukter_vm::TERMINAL_HEIGHT)?;
    encoder.u32(u32::try_from(cells.len()).expect("terminal cell count fits u32"))?;
    for cell in cells {
        encoder.cell(cell)?;
    }
    encoder.u16(cursor.x())?;
    encoder.u16(cursor.y())?;
    encoder.u8(u8::from(cursor_visible))?;
    encoder.u64(history_start)?;
    encoder.u32(history_cells.len() as u32)?;
    for cell in history_cells {
        encoder.cell(cell)?;
    }
    Ok(encoder.finish())
}

pub(crate) fn encode_terminal_update_into(
    output: &mut [u8],
    update: &TerminalUpdate,
) -> Result<usize, TerminalEncodeError> {
    match update {
        TerminalUpdate::Unchanged { revision } => {
            let mut encoder = SliceEncoder::new(output, 0)?;
            encoder.u64(*revision)?;
            Ok(encoder.finish())
        }
        TerminalUpdate::Delta(delta) => {
            let mut encoder = SliceEncoder::new(output, 1)?;
            encoder.u64(delta.base_revision())?;
            encoder.u64(delta.target_revision())?;
            encoder.u32(
                u32::try_from(delta.changes().len()).expect("terminal change count fits u32"),
            )?;
            for change in delta.changes() {
                encoder.change(change)?;
            }
            Ok(encoder.finish())
        }
        TerminalUpdate::Full(snapshot) => encode_terminal_snapshot_into(output, snapshot),
    }
}

struct SliceEncoder<'a> {
    bytes: &'a mut [u8],
    offset: usize,
}

impl<'a> SliceEncoder<'a> {
    fn new(bytes: &'a mut [u8], tag: u8) -> Result<Self, TerminalEncodeError> {
        let mut encoder = Self { bytes, offset: 0 };
        encoder.u8(tag)?;
        Ok(encoder)
    }

    const fn finish(self) -> usize {
        self.offset
    }

    fn write(&mut self, value: &[u8]) -> Result<(), TerminalEncodeError> {
        let end = self
            .offset
            .checked_add(value.len())
            .ok_or(TerminalEncodeError)?;
        let destination = self
            .bytes
            .get_mut(self.offset..end)
            .ok_or(TerminalEncodeError)?;
        destination.copy_from_slice(value);
        self.offset = end;
        Ok(())
    }

    fn u8(&mut self, value: u8) -> Result<(), TerminalEncodeError> {
        self.write(&[value])
    }

    fn u16(&mut self, value: u16) -> Result<(), TerminalEncodeError> {
        self.write(&value.to_le_bytes())
    }

    fn u32(&mut self, value: u32) -> Result<(), TerminalEncodeError> {
        self.write(&value.to_le_bytes())
    }

    fn u64(&mut self, value: u64) -> Result<(), TerminalEncodeError> {
        self.write(&value.to_le_bytes())
    }

    fn cell(&mut self, cell: TerminalCell) -> Result<(), TerminalEncodeError> {
        self.u32(cell.code_point())?;
        self.u8(cell.foreground())?;
        self.u8(cell.background())
    }

    fn change(&mut self, change: &TerminalChange) -> Result<(), TerminalEncodeError> {
        match change {
            TerminalChange::Patch { start, cells } => {
                self.u8(0)?;
                self.u16(*start)?;
                self.u16(u16::try_from(cells.len()).expect("terminal patch length fits u16"))?;
                for cell in cells {
                    self.cell(*cell)?;
                }
                Ok(())
            }
            TerminalChange::Fill {
                x,
                y,
                width,
                height,
                cell,
            } => {
                self.u8(1)?;
                self.u16(*x)?;
                self.u16(*y)?;
                self.u16(*width)?;
                self.u16(*height)?;
                self.cell(*cell)
            }
            TerminalChange::Scroll { rows, fill } => {
                self.u8(2)?;
                self.u16(*rows)?;
                self.cell(*fill)
            }
            TerminalChange::Cursor { position, visible } => {
                self.u8(3)?;
                self.u16(position.x())?;
                self.u16(position.y())?;
                self.u8(u8::from(*visible))
            }
            TerminalChange::Reset => self.u8(4),
            TerminalChange::HistoryAppend { first_row, cells }
            | TerminalChange::HistoryReplace { first_row, cells } => {
                self.u8(if matches!(change, TerminalChange::HistoryAppend { .. }) {
                    5
                } else {
                    6
                })?;
                self.u64(*first_row)?;
                self.u32(cells.len() as u32)?;
                for cell in cells {
                    self.cell(*cell)?;
                }
                Ok(())
            }
        }
    }
}

struct Encoder {
    bytes: Vec<u8>,
}

impl Encoder {
    fn new(tag: u8) -> Self {
        Self { bytes: vec![tag] }
    }

    fn finish(self) -> Vec<u8> {
        self.bytes
    }

    fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn u16(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn bytes(&mut self, value: &[u8]) {
        self.u32(u32::try_from(value.len()).expect("bounded bridge value length fits u32"));
        self.bytes.extend_from_slice(value);
    }

    fn short_bytes(&mut self, value: &[u8]) -> Option<()> {
        self.u16(u16::try_from(value.len()).ok()?);
        self.bytes.extend_from_slice(value);
        Some(())
    }

    fn file_metadata(&mut self, metadata: &ComputerFileMetadata) {
        self.file_kind(metadata.kind);
        self.u8(u8::from(metadata.executable));
        self.u64(metadata.logical_size);
        self.u64(metadata.generation);
    }

    fn file_kind(&mut self, kind: ComputerFileKind) {
        self.u8(match kind {
            ComputerFileKind::File => 0,
            ComputerFileKind::Directory => 1,
        });
    }

    fn request(&mut self, request: &OwnedRequest) {
        if request.scope != 0 {
            self.u32(0);
            self.u64(request.scope);
        }
        self.u32(request.task_id);
        self.u64(request.id);
        self.bytes(request.namespace.as_bytes());
        self.bytes(request.name.as_bytes());
        self.u16(request.abi_major);
        self.u16(request.abi_minor);
        self.u32(request.operation);
        self.u32(
            u32::try_from(request.arguments.len()).expect("bounded host argument count fits u32"),
        );
        for argument in &request.arguments {
            self.value(argument);
        }
        match &request.merge {
            OwnedMerge::Ordinary => self.u8(0),
            OwnedMerge::LastWriteWins { group, entries } => {
                self.u8(1);
                self.u32(*group);
                self.u32(u32::try_from(entries.len()).expect("bounded merge entry count fits u32"));
                for entry in entries {
                    self.u32(entry.key);
                    self.u32(entry.value);
                }
            }
        }
    }

    fn value(&mut self, value: &OwnedValue) {
        match value {
            OwnedValue::I32(value) => {
                self.u8(1);
                self.bytes.extend_from_slice(&value.to_le_bytes());
            }
            OwnedValue::I64(value) => {
                self.u8(2);
                self.bytes.extend_from_slice(&value.to_le_bytes());
            }
            OwnedValue::F32(value) => {
                self.u8(3);
                self.u32(*value);
            }
            OwnedValue::F64(value) => {
                self.u8(4);
                self.u64(*value);
            }
            OwnedValue::Bool(value) => {
                self.u8(5);
                self.u8(u8::from(*value));
            }
            OwnedValue::Char(value) => {
                self.u8(6);
                self.u16(*value);
            }
            OwnedValue::ByteArray(value) => {
                self.u8(9);
                self.u32(u32::try_from(value.len()).expect("bounded byte array length fits u32"));
                self.bytes.extend_from_slice(value);
            }
            OwnedValue::String(value) => {
                self.u8(7);
                self.u32(u32::try_from(value.len()).expect("bounded UTF-16 length fits u32"));
                for unit in value {
                    self.u16(*unit);
                }
            }
        }
    }

    #[cfg(test)]
    fn cell(&mut self, cell: TerminalCell) {
        self.u32(cell.code_point());
        self.u8(cell.foreground());
        self.u8(cell.background());
    }

    #[cfg(test)]
    fn change(&mut self, change: &TerminalChange) {
        match change {
            TerminalChange::Patch { start, cells } => {
                self.u8(0);
                self.u16(*start);
                self.u16(u16::try_from(cells.len()).expect("terminal patch length fits u16"));
                for cell in cells {
                    self.cell(*cell);
                }
            }
            TerminalChange::Fill {
                x,
                y,
                width,
                height,
                cell,
            } => {
                self.u8(1);
                self.u16(*x);
                self.u16(*y);
                self.u16(*width);
                self.u16(*height);
                self.cell(*cell);
            }
            TerminalChange::Scroll { rows, fill } => {
                self.u8(2);
                self.u16(*rows);
                self.cell(*fill);
            }
            TerminalChange::Cursor { position, visible } => {
                self.u8(3);
                self.u16(position.x());
                self.u16(position.y());
                self.u8(u8::from(*visible));
            }
            TerminalChange::Reset => self.u8(4),
            TerminalChange::HistoryAppend { first_row, cells }
            | TerminalChange::HistoryReplace { first_row, cells } => {
                self.u8(if matches!(change, TerminalChange::HistoryAppend { .. }) {
                    5
                } else {
                    6
                });
                self.u64(*first_row);
                self.u32(cells.len() as u32);
                for cell in cells {
                    self.cell(*cell);
                }
            }
        }
    }
}

fn admission_code(error: AdmissionError) -> u16 {
    match error {
        AdmissionError::CompilerAbiMismatch => 0,
        AdmissionError::PlatformAbiMismatch => 1,
        AdmissionError::MissingCapability { .. } => 2,
        AdmissionError::HeapLimit { .. } => 3,
        AdmissionError::InvalidHeapSize { .. } => 4,
        AdmissionError::FrameStorageLimit { .. } => 5,
        AdmissionError::CallDepthLimit { .. } => 6,
        AdmissionError::CoroutineLimit { .. } => 7,
        AdmissionError::ChannelLimit { .. } => 19,
        AdmissionError::ChannelValueLimit { .. } => 20,
        AdmissionError::HostRequestLimit { .. } => 8,
        AdmissionError::EventLimit { .. } => 9,
        AdmissionError::SliceLimit { .. } => 10,
        AdmissionError::StoragePlanOverflow => 11,
        AdmissionError::AllocationFailed => 12,
        AdmissionError::InvalidEntry => 13,
        AdmissionError::DuplicateCapabilityBinding => 14,
        AdmissionError::CapabilityOperationCount { .. } => 15,
        AdmissionError::CapabilitySchema { .. } => 16,
        AdmissionError::SynchronousCapabilityUnsupported => 17,
        AdmissionError::ResidentStorageOverflow { .. } => 18,
    }
}

fn run_code(error: RunError) -> u16 {
    match error {
        RunError::AlreadyStarted => 0,
        RunError::NotStarted => 1,
        RunError::NotRunnable => 2,
        RunError::InvalidSliceBudget { .. } => 3,
        RunError::EntryArity { .. } => 4,
        RunError::EntryType { .. } => 5,
        RunError::ForeignReference { .. } => 6,
        RunError::DeadReference { .. } => 7,
        RunError::EntryArgumentLimit(EntryArgumentLimit::Count) => 8,
        RunError::EntryArgumentLimit(EntryArgumentLimit::ArgumentCodeUnits) => 9,
        RunError::EntryArgumentLimit(EntryArgumentLimit::TotalCodeUnits) => 10,
        RunError::EntryAllocationFailed => 11,
    }
}

pub(crate) fn handle_code(error: HandleError) -> u8 {
    match error {
        HandleError::Invalid => 0,
        HandleError::Stale => 1,
        HandleError::Busy => 2,
        HandleError::Exhausted => 3,
        HandleError::Poisoned => 4,
    }
}

pub(crate) fn host_failure_code(kind: HostFailureKind) -> u8 {
    match kind {
        HostFailureKind::EndOfFile => 0,
        HostFailureKind::Unavailable => 1,
        HostFailureKind::InputOutput => 2,
        HostFailureKind::Cancelled => 3,
        HostFailureKind::Other => 4,
    }
}

#[cfg(test)]
mod tests {
    use compukter_vm::{
        CompilationRequest, CompilationSource, GuestTrap, HostFailure, HostFailureKind,
        OwnedHostFailure, QuotaExhaustion, TerminalDevice, VmFault,
    };

    use super::*;

    #[test]
    fn capability_schema_wire_decodes_exact_types_and_flags() {
        let bytes = [
            1, 1, 6, b'c', b'r', b'e', b'a', b't', b'e', 8, b'k', b'i', b'n', b'e', b't', b'i',
            b'c', b's', 1, 0, 0, 0, 1, 0, 1, 3, 2, 1, 3,
        ];

        assert_eq!(
            Some(vec![DecodedCapabilitySchema {
                namespace: "create".to_owned(),
                name: "kinetics".to_owned(),
                abi_major: 1,
                abi_minor: 0,
                operations: vec![DecodedOperationSchema {
                    arguments: vec![HostValueType::I32, HostValueType::F32],
                    result: HostValueType::F32,
                    asynchronous: true,
                    result_record: None,
                }],
            }]),
            decode_capability_schemas(&bytes),
        );
        assert_eq!(Some(Vec::new()), decode_capability_schemas(&[1, 0]));
    }

    #[test]
    fn capability_schema_wire_rejects_noncanonical_or_unbounded_inputs() {
        let valid = [1, 1, 1, b'a', 1, b'b', 1, 0, 0, 0, 1, 0, 0, 0, 0];
        for malformed in [
            Vec::new(),
            vec![2, 0],
            vec![1, 0, 0],
            vec![1, 29],
            {
                let mut value = valid.to_vec();
                value[3] = b'A';
                value
            },
            {
                let mut value = valid.to_vec();
                value[6] = 0;
                value
            },
            {
                let mut value = valid.to_vec();
                value[12] = 2;
                value
            },
            {
                let mut value = valid.to_vec();
                value[13] = 8;
                value
            },
        ] {
            assert_eq!(None, decode_capability_schemas(&malformed));
        }

        let mut duplicate = vec![1, 2];
        duplicate.extend_from_slice(&valid[2..]);
        duplicate.extend_from_slice(&valid[2..]);
        assert_eq!(None, decode_capability_schemas(&duplicate));
    }

    #[test]
    fn create_handle_has_a_fixed_little_endian_wire_form() {
        assert_eq!(
            vec![0, 8, 7, 6, 5, 4, 3, 2, 1],
            encode_create(Ok(0x0102_0304_0506_0708)),
        );
    }

    #[test]
    fn entry_argument_start_failures_have_stable_wire_codes() {
        assert_eq!(
            vec![3, 8, 0],
            encode_create(Err(CreateError::Run(RunError::EntryArgumentLimit(
                EntryArgumentLimit::Count,
            )))),
        );
        assert_eq!(
            vec![3, 9, 0],
            encode_create(Err(CreateError::Run(RunError::EntryArgumentLimit(
                EntryArgumentLimit::ArgumentCodeUnits,
            )))),
        );
        assert_eq!(
            vec![3, 10, 0],
            encode_create(Err(CreateError::Run(RunError::EntryArgumentLimit(
                EntryArgumentLimit::TotalCodeUnits,
            )))),
        );
        assert_eq!(
            vec![3, 11, 0],
            encode_create(Err(CreateError::Run(RunError::EntryAllocationFailed))),
        );
    }

    #[test]
    fn resident_storage_overflow_has_a_stable_wire_code() {
        assert_eq!(
            vec![2, 18, 0],
            encode_create(Err(CreateError::Admission(
                AdmissionError::ResidentStorageOverflow {
                    component: ResidentStorageComponent::FrameArena,
                },
            ))),
        );
    }

    #[test]
    fn channel_admission_limits_have_append_only_wire_codes() {
        assert_eq!(
            vec![2, 19, 0],
            encode_create(Err(CreateError::Admission(AdmissionError::ChannelLimit {
                required: 2,
                available: 1,
            }))),
        );
        assert_eq!(
            vec![2, 20, 0],
            encode_create(Err(CreateError::Admission(
                AdmissionError::ChannelValueLimit {
                    required: 2,
                    available: 1,
                },
            ))),
        );
    }

    #[test]
    fn filesystem_limits_wire_is_versioned_exact_and_positive() {
        let limits = FileSystemLimits::testing();
        let mut bytes = vec![1];
        for value in [
            limits.maximum_path_bytes as u64,
            limits.maximum_component_bytes as u64,
            limits.maximum_components as u64,
            limits.maximum_logical_bytes,
            limits.maximum_file_bytes,
            u64::from(limits.maximum_nodes),
            u64::from(limits.maximum_directory_entries),
            u64::from(limits.maximum_open_handles),
            limits.maximum_io_bytes as u64,
            limits.maximum_system_image_bytes as u64,
            limits.maximum_journal_record_bytes as u64,
            limits.maximum_journal_payload_bytes as u64,
            limits.maximum_checkpoint_bytes as u64,
            limits.maximum_recovery_records as u64,
            limits.maximum_recovery_bytes as u64,
            limits.maximum_persistence_queue_records as u64,
            limits.maximum_persistence_queue_bytes as u64,
        ] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }

        assert_eq!(Some(limits), decode_filesystem_limits(&bytes));
        assert_eq!(
            Some(FileSystemLimits::default()),
            decode_filesystem_limits(&[])
        );
        bytes[0] = 2;
        assert_eq!(None, decode_filesystem_limits(&bytes));
        bytes[0] = 1;
        bytes[1..9].fill(0);
        assert_eq!(None, decode_filesystem_limits(&bytes));
        bytes[1] = 1;
        bytes.push(0);
        assert_eq!(None, decode_filesystem_limits(&bytes));
    }

    #[test]
    fn request_wire_form_owns_exact_utf16_code_units() {
        let outcome = OwnedOutcome::HostRequestBatch(vec![OwnedRequest {
            scope: 0,
            task_id: 1,
            id: 9,
            namespace: "c".to_owned(),
            name: "t".to_owned(),
            abi_major: 1,
            abi_minor: 0,
            operation: 2,
            arguments: vec![OwnedValue::String(vec![0x0041, 0xd800, 0xdc00])],
            merge: OwnedMerge::Ordinary,
        }]);

        assert_eq!(
            vec![
                1, 1, 0, 0, 0, 1, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, b'c', 1, 0, 0, 0,
                b't', 1, 0, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 7, 3, 0, 0, 0, 0x41, 0x00, 0x00, 0xd8,
                0x00, 0xdc, 0,
            ],
            encode_outcome(outcome),
        );
    }

    #[test]
    fn request_batch_wire_keeps_lww_group_and_entries() {
        let outcome = OwnedOutcome::HostRequestBatch(vec![OwnedRequest {
            scope: 0,
            task_id: 2,
            id: 11,
            namespace: "c".to_owned(),
            name: "r".to_owned(),
            abi_major: 1,
            abi_minor: 0,
            operation: 7,
            arguments: Vec::new(),
            merge: OwnedMerge::LastWriteWins {
                group: 3,
                entries: vec![
                    OwnedMergeEntry { key: 2, value: 7 },
                    OwnedMergeEntry { key: 4, value: 15 },
                ],
            },
        }]);

        let encoded = encode_outcome(outcome);
        assert_eq!(
            &[1, 3, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 7, 0, 0, 0, 4, 0, 0, 0, 15, 0, 0, 0],
            &encoded[encoded.len() - 25..]
        );
    }

    #[test]
    fn terminal_failure_variants_have_stable_scalar_wire_forms() {
        assert_eq!(
            vec![12, 3, 0, 0, 0, b'E', b'r', b'r'],
            encode_outcome(OwnedOutcome::UncaughtException("Err".to_owned()))
        );
        assert_eq!(
            vec![5, 0, 0, 0, 0, 0],
            encode_outcome(OwnedOutcome::Crashed(
                GuestTrap::DivisionByZero,
                String::new()
            ))
        );
        assert_eq!(
            vec![5, 7, 0, 0, 0, 0],
            encode_outcome(OwnedOutcome::Crashed(
                GuestTrap::InvalidArgument,
                String::new()
            ))
        );
        assert_eq!(
            vec![6, 7, 0, 0, 0, 0],
            encode_outcome(OwnedOutcome::Faulted(
                VmFault::HandleExhausted,
                String::new()
            ))
        );
        assert_eq!(
            vec![
                7, 1, 11, 0, 0, 0, b'U', b'n', b'a', b'v', b'a', b'i', b'l', b'a', b'b', b'l', b'e'
            ],
            encode_outcome(OwnedOutcome::HostFailed(OwnedHostFailure::copy_from(
                HostFailure::new(HostFailureKind::Unavailable, "Unavailable"),
            )))
        );
        assert_eq!(
            vec![3, 1, 4, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0],
            encode_outcome(OwnedOutcome::QuotaExhausted(QuotaExhaustion {
                kind: QuotaKind::HostRequests,
                limit: 4,
                consumed: 3,
            })),
        );
    }

    #[test]
    fn terminal_event_wait_has_a_distinct_stable_wire_tag() {
        assert_eq!(
            vec![9],
            encode_outcome(OwnedOutcome::WaitingForTerminalEvent)
        );
    }

    #[test]
    fn process_lifecycle_has_distinct_tags_and_little_endian_identity() {
        let id = 0x0102_0304_0506_0708;
        assert_eq!(
            vec![13, 8, 7, 6, 5, 4, 3, 2, 1],
            encode_outcome(OwnedOutcome::ProcessEntered(id))
        );
        assert_eq!(
            vec![14, 8, 7, 6, 5, 4, 3, 2, 1],
            encode_outcome(OwnedOutcome::ProcessExited(id))
        );
        assert_eq!(
            vec![15, 0, 0, 0, 0, 0, 0, 0, 0, 8, 7, 6, 5, 4, 3, 2, 1],
            encode_outcome(OwnedOutcome::ProcessReplaced {
                previous: 0,
                current: id
            })
        );
    }

    #[test]
    fn waiting_for_host_quota_has_a_stable_outcome_tag() {
        assert_eq!(vec![11], encode_outcome(OwnedOutcome::WaitingForHostQuota));
    }

    #[test]
    fn compilation_request_uses_a_versioned_exact_bounded_wire() {
        let request = CompilationRequest {
            version: 1,
            token: 0x0102_0304_0506_0708,
            sources: vec![CompilationSource {
                path: "/home/main.kt".into(),
                utf8: b"fun main() = 42\n".to_vec().into(),
            }]
            .into_boxed_slice(),
        };
        let required = compilation_request_size(&request).unwrap();
        let mut exact = vec![0; required];
        assert_eq!(
            Ok(required),
            encode_compilation_request_into(&mut exact, &request)
        );
        assert_eq!(&[1, 0], &exact[..2]);
        assert_eq!(request.token.to_le_bytes(), exact[2..10]);
        assert_eq!(1_u32.to_le_bytes(), exact[10..14]);
        assert!(exact
            .windows(b"/home/main.kt".len())
            .any(|value| value == b"/home/main.kt"));
        assert!(!exact
            .windows(b"/home/main".len())
            .any(|value| value == b"/home/main\0"));

        let mut short = vec![0; required - 1];
        assert_eq!(
            Err(CompilationEncodeError),
            encode_compilation_request_into(&mut short, &request)
        );
        assert_eq!(
            vec![10, 8, 7, 6, 5, 4, 3, 2, 1],
            encode_outcome(OwnedOutcome::CompilationRequested {
                token: request.token
            })
        );
    }

    #[test]
    fn terminal_slice_encoder_matches_vector_wire_and_rejects_short_output() {
        let mut terminal = TerminalDevice::default();
        assert_terminal_slice_encoding(terminal.changes_since(0));

        terminal.write_utf16(&['A' as u16]).unwrap();
        terminal.commit();
        assert_terminal_slice_encoding(terminal.changes_since(0));
        assert_terminal_slice_encoding(terminal.changes_since(u64::MAX));
        for _ in 0..600 {
            terminal.write_utf16(&[65, 10]).unwrap();
        }
        terminal.commit();
        assert_terminal_slice_encoding(terminal.changes_since(0));
        assert_terminal_slice_encoding(terminal.changes_since(u64::MAX));
    }

    fn assert_terminal_slice_encoding(update: TerminalUpdate) {
        let expected = encode_terminal_update(update.clone());
        let mut exact = vec![0; expected.len()];

        assert_eq!(
            Ok(expected.len()),
            encode_terminal_update_into(&mut exact, &update)
        );
        assert_eq!(expected, exact);

        let mut short = vec![0; expected.len() - 1];
        assert_eq!(
            Err(TerminalEncodeError),
            encode_terminal_update_into(&mut short, &update)
        );
    }
}

/// Decode completely before touching a pending request. Unknown versions/tags and trailing bytes are rejected.
pub(crate) fn decode_response(bytes: &[u8]) -> Option<crate::bridge::OwnedResponse> {
    use crate::bridge::OwnedResponse;
    if bytes.len() < 2 || bytes.len() > 65_536 || bytes[0] != 1 {
        return None;
    }
    if bytes[1] == 8 {
        let mut decoder = CapabilitySchemaDecoder::new(&bytes[2..]);
        let value = decoder.record_value(1, &mut 0, &mut 0, &mut 0)?;
        return decoder.end().then_some(OwnedResponse::SuccessRecord(value));
    }
    let value = &bytes[2..];
    Some(match bytes[1] {
        0 if value.is_empty() => OwnedResponse::SuccessUnit,
        1 => OwnedResponse::SuccessI32(i32::from_le_bytes(value.try_into().ok()?)),
        2 => OwnedResponse::SuccessI64(i64::from_le_bytes(value.try_into().ok()?)),
        3 => OwnedResponse::SuccessF32(u32::from_le_bytes(value.try_into().ok()?)),
        4 => OwnedResponse::SuccessF64(u64::from_le_bytes(value.try_into().ok()?)),
        5 if value.len() == 1 && value[0] <= 1 => OwnedResponse::SuccessBool(value[0] != 0),
        6 => OwnedResponse::SuccessChar(u16::from_le_bytes(value.try_into().ok()?)),
        9 if value.len() >= 4 => {
            let length = u32::from_le_bytes(value[..4].try_into().ok()?) as usize;
            if length > compukter_vm::MAXIMUM_HOST_BYTE_ARRAY_BYTES || value.len() != 4 + length {
                return None;
            }
            OwnedResponse::SuccessByteArray(value[4..].to_vec())
        }
        7 if value.len() >= 2 => {
            let length = usize::from(u16::from_le_bytes(value[..2].try_into().ok()?));
            if length > 4096 || value.len() != 2 + 2 * length {
                return None;
            }
            OwnedResponse::SuccessString(
                value[2..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect(),
            )
        }
        _ => return None,
    })
}

#[cfg(test)]
mod response_tests {
    use super::decode_response;
    use crate::bridge::OwnedResponse;

    #[test]
    fn byte_array_response_wire_preserves_raw_bytes_and_rejects_malformed_lengths() {
        assert_eq!(
            Some(OwnedResponse::SuccessByteArray(vec![0, 128, 255])),
            decode_response(&[1, 9, 3, 0, 0, 0, 0, 128, 255])
        );
        assert_eq!(
            Some(OwnedResponse::SuccessByteArray(vec![])),
            decode_response(&[1, 9, 0, 0, 0, 0])
        );
        for bytes in [
            &[1, 9][..],
            &[1, 9, 3, 0, 0, 0, 1],
            &[1, 9, 0, 0, 0, 0, 1],
            &[1, 9, 1, 16, 0, 0],
        ] {
            assert_eq!(None, decode_response(bytes));
        }
        let mut largest = vec![1, 9, 0, 16, 0, 0];
        largest.extend(vec![255; 4096]);
        assert_eq!(
            Some(OwnedResponse::SuccessByteArray(vec![255; 4096])),
            decode_response(&largest)
        );
    }
    #[test]
    fn scalar_response_wire_preserves_signed_values_ieee_payloads_and_utf16() {
        for value in [i64::MIN, i64::MAX, -1, 0] {
            let mut payload = vec![1, 2];
            payload.extend_from_slice(&value.to_le_bytes());
            assert_eq!(
                Some(OwnedResponse::SuccessI64(value)),
                decode_response(&payload)
            );
        }
        for bits in [
            (-0.0_f64).to_bits(),
            f64::INFINITY.to_bits(),
            0x7ff0_0000_0000_0042,
        ] {
            let mut payload = vec![1, 4];
            payload.extend_from_slice(&bits.to_le_bytes());
            assert_eq!(
                Some(OwnedResponse::SuccessF64(bits)),
                decode_response(&payload)
            );
        }
        assert_eq!(
            Some(OwnedResponse::SuccessChar(0xd800)),
            decode_response(&[1, 6, 0, 216])
        );
        assert_eq!(
            Some(OwnedResponse::SuccessString(vec![0xd800, 65])),
            decode_response(&[1, 7, 2, 0, 0, 216, 65, 0])
        );
        let mut oversized = vec![1, 7, 1, 16];
        oversized.resize(2 + 2 + 2 * 4097, 0);
        assert_eq!(None, decode_response(&oversized));
    }
}

#[cfg(test)]
mod record_wire_tests {
    use super::*;
    use compukter_vm::{HostRecordMember, HostRecordScalar, HostRecordValue};

    fn record_name(bytes: &mut Vec<u8>, name: &str) {
        bytes.extend_from_slice(&(name.len() as u16).to_le_bytes());
        bytes.extend_from_slice(name.as_bytes());
    }

    #[test]
    fn record_schema_requires_version_two_and_checked_field_identity() {
        let mut bytes = vec![2, 1, 1, b'a', 1, b'b', 1, 0, 0, 0, 1, 0, 1, 8, 0];
        record_name(&mut bytes, "fixture.Vector");
        bytes.extend_from_slice(&[1, 1, b'x', 4]);
        let schema = decode_capability_schemas(&bytes).unwrap();
        assert_eq!(HostValueType::Record, schema[0].operations[0].result);
        assert_eq!(
            "fixture.Vector",
            schema[0].operations[0]
                .result_record
                .as_ref()
                .unwrap()
                .type_name
        );
        let mut legacy = bytes.clone();
        legacy[0] = 1;
        assert_eq!(None, decode_capability_schemas(&legacy));
        for end in 0..bytes.len() {
            assert_eq!(None, decode_capability_schemas(&bytes[..end]));
        }
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert_eq!(None, decode_capability_schemas(&trailing));
        let mut wrong_type = bytes.clone();
        *wrong_type.last_mut().unwrap() = 0;
        assert_eq!(None, decode_capability_schemas(&wrong_type));
    }

    #[test]
    fn record_response_is_bounded_copied_and_preserves_raw_ieee_bits() {
        let mut bytes = vec![1, 8];
        record_name(&mut bytes, "fixture.Vector");
        bytes.extend_from_slice(&[1, 1, b'x', 4]);
        bytes.extend_from_slice(&0x7ff0000000000042u64.to_le_bytes());
        let decoded = decode_response(&bytes);
        assert_eq!(
            Some(crate::bridge::OwnedResponse::SuccessRecord(
                HostRecordValue {
                    type_name: "fixture.Vector".into(),
                    fields: vec![HostRecordMember {
                        name: "x".into(),
                        value: HostRecordScalar::F64(0x7ff0000000000042)
                    }],
                }
            )),
            decoded
        );
        for end in 0..bytes.len() {
            assert_eq!(None, decode_response(&bytes[..end]));
        }
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert_eq!(None, decode_response(&trailing));
        let mut duplicate = vec![1, 8];
        record_name(&mut duplicate, "fixture.Vector");
        duplicate.push(2);
        for _ in 0..2 {
            duplicate.extend_from_slice(&[1, b'x', 1, 0, 0, 0, 0]);
        }
        assert_eq!(None, decode_response(&duplicate));
        let mut deep = vec![1, 8];
        for _ in 0..9 {
            record_name(&mut deep, "fixture.Vector");
            deep.extend_from_slice(&[1, 1, b'x', 8]);
        }
        assert_eq!(None, decode_response(&deep));
    }
}
