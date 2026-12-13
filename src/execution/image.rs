use crate::artifact::{MathBinaryOperation, MathUnaryOperation, MatrixOperation};
use std::sync::Arc;

use crate::artifact::{
    ByteRange, Constant, DecodedArtifact, FunctionValue, Instruction, NominalType, PhysicalAtom,
    SwitchCase, TypeId, ValueType,
};
use crate::VerifiedArtifact;

use super::{
    channel::ChannelArena,
    error::{AdmissionError, ResidentStorageComponent},
    external_roots::ExternalRootTable,
    frame::{FrameLayout, FrameValueAccess, SafepointMap},
    heap::Heap,
    host::{HostValueType, ResolvedCapability},
    layout::{
        object_layout, FieldSpec, HeaderFormat, RuntimeTypeLayout, StorageCharges, StoragePlan,
        ValueWidth,
    },
    machine::{Frame, Machine, TypeInitializationState},
    task::TaskScheduler,
    value::{Ref32, RuntimeValue},
    FunctionKey, TypeKey,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct AdmittedReference {
    pub ty: TypeKey,
    pub handle: u32,
    pub generation: u32,
    pub live: bool,
}

#[derive(Clone, Debug)]
pub(super) struct ExecutionProfile {
    pub heap_bytes: u32,
    pub frame_storage_bytes: u64,
    pub maximum_call_depth: u32,
    pub maximum_coroutines: u32,
    pub maximum_channels: u32,
    pub maximum_channel_values: u32,
    pub maximum_host_requests: u32,
    pub maximum_events: u32,
    pub maximum_slice_budget: u32,
    pub compiler_abi: [u8; 32],
    pub platform_abi: [u8; 32],
    pub capability_mask: u32,
    pub host_references: Box<[AdmittedReference]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ResolvedValueType {
    pub kind: u8,
    pub nullable: bool,
    pub nominal: Option<TypeKey>,
}

#[derive(Debug)]
pub(super) struct ResolvedFunction {
    pub key: FunctionKey,
    pub register_count: usize,
    pub parameter_count: usize,
    pub registers: Box<[ResolvedValueType]>,
    pub register_accesses: Box<[FrameValueAccess]>,
    pub frame_layout: FrameLayout,
    pub safepoints: Box<[ResolvedSafepoint]>,
    pub result: ResolvedValueType,
    pub first_block: usize,
    pub block_count: usize,
    pub static_owner: Option<TypeKey>,
    pub handlers: Box<[ResolvedExceptionHandler]>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ResolvedExceptionHandler {
    pub protected_start: usize,
    pub protected_end: usize,
    pub catch_type: Option<TypeKey>,
    pub handler_block: usize,
    pub exception_register: u16,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ResolvedSafepoint {
    pub block: usize,
    pub instruction_boundary: u32,
    pub map: SafepointMap,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ResolvedSwitchCase {
    pub value: i32,
    pub target: usize,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct DispatchEntry {
    actual_type: usize,
    declaration: usize,
    implementation: usize,
}

#[derive(Clone, Debug)]
pub(super) enum ResolvedInstruction {
    InlineConstruct {
        dst: u16,
        components: Box<[u16]>,
    },
    InlineComponent {
        dst: u16,
        src: u16,
        component: u16,
    },
    Nop,
    Move {
        dst: u16,
        src: u16,
    },
    Const {
        dst: u16,
        constant: usize,
    },
    Null {
        dst: u16,
    },
    MatrixMath {
        operation: MatrixOperation,
        dst: u16,
        lhs: u16,
        rhs: Option<u16>,
    },
    MathUnary {
        form: u8,
        operation: MathUnaryOperation,
        dst: u16,
        src: u16,
    },
    MathBinary {
        form: u8,
        operation: MathBinaryOperation,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    Convert {
        form: u8,
        dst: u16,
        src: u16,
    },
    Add {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    Sub {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    Mul {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    Div {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    Rem {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    Neg {
        form: u8,
        dst: u16,
        src: u16,
    },
    BitAnd {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    BitOr {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    BitXor {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    ShiftLeft {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    ShiftRight {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    ShiftUnsigned {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    Equal {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    NotEqual {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    Less {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    LessEqual {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    Greater {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    GreaterEqual {
        form: u8,
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    RefEqual {
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    RefNotEqual {
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    StringLength {
        dst: u16,
        string: u16,
    },
    StringGet {
        dst: u16,
        string: u16,
        index: u16,
    },
    StringEquals {
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    StringCompare {
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    StringHash {
        dst: u16,
        string: u16,
    },
    StringConcat {
        dst: u16,
        lhs: u16,
        rhs: u16,
    },
    ValueHash {
        form: u8,
        dst: u16,
        source: u16,
    },
    StringValueOf {
        form: u8,
        dst: u16,
        source: u16,
    },
    StringSubstring {
        dst: u16,
        string: u16,
        start: u16,
        end: u16,
    },
    StringFromCharArray {
        dst: u16,
        array: u16,
        start: u16,
        end: u16,
    },
    NewObject {
        dst: u16,
        ty: TypeKey,
    },
    NewArray {
        dst: u16,
        ty: TypeKey,
        length: u16,
    },
    StaticGet {
        dst: u16,
        field: ResolvedField,
    },
    StaticSet {
        field: ResolvedField,
        value: u16,
    },
    FieldGet {
        dst: u16,
        receiver: u16,
        field: ResolvedField,
    },
    FieldSet {
        receiver: u16,
        field: ResolvedField,
        value: u16,
    },
    IsType {
        dst: u16,
        value: u16,
        ty: TypeKey,
    },
    ArrayLength {
        dst: u16,
        array: u16,
    },
    ArrayLoad {
        dst: u16,
        array: u16,
        index: u16,
    },
    ArrayStore {
        array: u16,
        index: u16,
        value: u16,
    },
    ArrayCopy {
        source: u16,
        destination: u16,
        source_start: u16,
        destination_start: u16,
        length: u16,
    },
    CheckedCast {
        dst: u16,
        value: u16,
        ty: TypeKey,
    },
    CallDirect {
        dst: u16,
        target: usize,
        args: Box<[u16]>,
    },
    PreparedCall {
        dst: u16,
        target: usize,
        transfers_start: u32,
        transfers_count: u32,
        // usize::MAX means the next instruction in the current block.
        resume_block: usize,
    },
    // The prepared transfers belong only to this receiver type. Retain the
    // original register list for a different implementation and frame layout.
    PreparedDispatch {
        dst: u16,
        declaration: usize,
        args: Box<[u16]>,
        expected: TypeKey,
        target: usize,
        transfers_start: u32,
        transfers_count: u32,
    },
    PreparedReturn {
        value: u16,
        access: FrameValueAccess,
    },
    CallVirtual {
        dst: u16,
        declaration: usize,
        args: Box<[u16]>,
    },
    CallInterface {
        dst: u16,
        declaration: usize,
        args: Box<[u16]>,
    },
    CallSuspend {
        dst: u16,
        target: usize,
        args: Box<[u16]>,
        resume_block: usize,
    },
    TaskSpawn {
        dst: u16,
        target: usize,
        args: Box<[u16]>,
    },
    TaskJoin {
        task: u16,
        resume_block: usize,
    },
    ChannelCreate {
        dst: u16,
        capacity: u16,
    },
    ChannelSend {
        channel: u16,
        value: u16,
        resume_block: usize,
    },
    ChannelReceive {
        dst: u16,
        channel: u16,
        resume_block: usize,
    },
    CapabilityCallSync {
        dst: u16,
        capability: u32,
        operation: u32,
        args: Box<[u16]>,
    },
    CapabilityCallAsync {
        dst: u16,
        capability: u32,
        operation: u32,
        args: Box<[u16]>,
        resume_block: usize,
    },
    Jump {
        target: usize,
    },
    Branch {
        condition: u16,
        true_block: usize,
        false_block: usize,
    },
    SwitchI32 {
        key: u16,
        default_block: usize,
        cases: Box<[ResolvedSwitchCase]>,
    },
    Return {
        value: u16,
    },
    Throw {
        exception: u16,
    },
    Unreachable,
}

#[derive(Debug)]
pub(super) struct ResolvedBlock {
    pub function: usize,
    pub fixed_cost: u32,
    pub code_start: usize,
    pub instruction_count: usize,
}

#[derive(Debug)]
pub(super) struct ResolvedHostReference {
    pub value: Ref32,
    pub generation: u32,
    pub ty: TypeKey,
    pub live: bool,
    pub assignable_to: Box<[TypeKey]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ResolvedField {
    pub owner: TypeKey,
    pub value_type: ResolvedValueType,
    pub offset: Option<u32>,
    pub static_slot: Option<u32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ResolvedLiteral {
    pub bytes: ByteRange,
    pub code_units: u32,
}

type ResolvedLiterals = (Box<[ResolvedLiteral]>, Box<[usize]>);

#[derive(Clone, Debug)]
pub(super) struct ExecutionImage {
    // Keep the immutable hot-code handle direct: admission adds no pointer hop.
    program: Arc<PreparedProgram>,
    admission: Arc<ExecutionImageInner>,
}

#[derive(Debug)]
struct ExecutionImageInner {
    // Keeps the canonical verification identity and its derived program alive.
    artifact: VerifiedArtifact,
    host_references: Box<[ResolvedHostReference]>,
    type_layouts: Arc<[RuntimeTypeLayout]>,
    record_layouts: std::collections::HashMap<TypeKey, super::record::RecordLayout>,
    storage_plan: StoragePlan,
    maximum_slice_budget: u32,
}

/// Artifact-derived immutable code. No capabilities, heap profile or machine state.
#[derive(Debug)]
pub(crate) struct PreparedProgram {
    content_hash: [u8; 32],
    artifact_bytes: Arc<[u8]>,
    _bytes_owner: crate::shared_bytes::SharedBytes,
    entry: usize,
    functions: Box<[ResolvedFunction]>,
    dispatch_entries: Box<[DispatchEntry]>,
    dispatch_offsets: Box<[usize]>,
    blocks: Box<[ResolvedBlock]>,
    code: super::prepared::PreparedCode,
    constants: Box<[RuntimeValue]>,
    type_offsets: Box<[usize]>,
    type_keys: Box<[TypeKey]>,
    type_name_indices: Box<[usize]>,
    type_names: Box<[Box<[u16]>]>,
    type_initializers: Box<[Option<usize>]>,
    type_superclasses: Box<[Option<TypeKey>]>,
    class_types: Box<[bool]>,
    assignable_types: Box<[Box<[TypeKey]>]>,
    array_element_types: Box<[Option<ResolvedValueType>]>,
    literals: Box<[ResolvedLiteral]>,
    literal_ids: Box<[usize]>,
    string_type: Option<TypeKey>,
    runtime_exception_types: [Option<TypeKey>; 8],
    registers_per_frame: usize,
    maximum_call_depth: usize,
    maximum_coroutines: usize,
    maximum_channels: usize,
    maximum_channel_values: usize,
    external_root_capacity: u32,
    minimum_slice_cost: u32,
    fields: Box<[ResolvedField]>,
    static_layout: FrameLayout,
    field_offsets: Box<[usize]>,
    host_calls: Box<[(usize, usize)]>,
    // Allocation layouts depend on header width, not the heap's compact bit packing.
    // Keep both variants bounded by this program's lifetime, with no admission state.
    allocation_layouts: [std::sync::OnceLock<Arc<[RuntimeTypeLayout]>>; 2],
    #[cfg(feature = "execution-prototype")]
    prototypes: [std::sync::OnceLock<Arc<super::prototype::PreparedExecution>>; 5],
}

impl PreparedProgram {
    fn allocation_layouts(
        &self,
        decoded: &DecodedArtifact,
        header_format: HeaderFormat,
    ) -> Result<Arc<[RuntimeTypeLayout]>, AdmissionError> {
        let index = match header_format {
            HeaderFormat::Legacy => 0,
            HeaderFormat::Compact { .. } => 1,
        };
        let slot = &self.allocation_layouts[index];
        if let Some(layouts) = slot.get() {
            return Ok(Arc::clone(layouts));
        }
        let layouts = derive_type_layouts(
            decoded,
            &self.type_offsets,
            &self.field_offsets,
            header_format,
        )?;
        // A racing admission can prepare a candidate; all readers use the winner.
        let _ = slot.set(Arc::from(layouts));
        Ok(Arc::clone(
            slot.get().expect("allocation layouts were published"),
        ))
    }
}

#[cfg(feature = "guest-benchmark")]
impl PreparedProgram {
    pub(crate) fn code_statistics(&self) -> [usize; 7] {
        let mut statistics = [0; 7];
        statistics[..6].copy_from_slice(&self.code.statistics());
        statistics[6] = core::mem::size_of_val(self.blocks.as_ref());
        statistics
    }
}

impl ExecutionImage {
    #[cfg(feature = "program-sharing-benchmark")]
    pub(super) fn allocation_layout_statistics(&self) -> (usize, usize, u32) {
        let layouts = &self.admission.type_layouts;
        let bytes = core::mem::size_of_val(layouts.as_ref())
            + layouts
                .iter()
                .map(|layout| match layout {
                    RuntimeTypeLayout::Object(object) => {
                        core::mem::size_of_val(object.fields.as_ref())
                            + core::mem::size_of_val(object.reference_offsets.as_ref())
                    }
                    _ => 0,
                })
                .sum::<usize>();
        (
            layouts.as_ptr() as usize,
            bytes,
            self.admission.storage_plan.header_format.bytes(),
        )
    }

    #[cfg(feature = "execution-prototype")]
    pub(super) fn prepare_execution(
        &self,
        mode: super::prototype::ExecutionMode,
    ) -> Result<Arc<super::prototype::PreparedExecution>, AdmissionError> {
        use super::prototype::{ExecutionMode, PreparedExecution};
        let index = match mode {
            ExecutionMode::Packed => 0,
            ExecutionMode::Slots => 1,
            ExecutionMode::PackedBatch => 2,
            ExecutionMode::PackedSimd => 3,
            ExecutionMode::Offsets => 4,
        };
        let slot = &self.program.prototypes[index];
        if let Some(prepared) = slot.get() {
            return Ok(Arc::clone(prepared));
        }
        let prepared = Arc::new(PreparedExecution::new(
            &self.program.blocks,
            &self.program.functions,
            &self.program.code,
            mode,
        )?);
        let _ = slot.set(prepared);
        Ok(Arc::clone(slot.get().expect("prepared code was published")))
    }

    pub(super) fn admit(
        artifact: VerifiedArtifact,
        profile: ExecutionProfile,
    ) -> Result<Self, AdmissionError> {
        Self::admit_with_capabilities(artifact, profile, &[])
    }

    pub(super) fn admit_with_capabilities(
        artifact: VerifiedArtifact,
        profile: ExecutionProfile,
        capabilities: &[Option<ResolvedCapability>],
    ) -> Result<Self, AdmissionError> {
        let decoded = artifact.decoded();
        check_profile(decoded, &profile)?;
        let program = artifact.prepared_program()?;
        let type_offsets = &program.type_offsets;
        let field_offsets = &program.field_offsets;
        let header_format = HeaderFormat::select(profile.heap_bytes, program.type_keys.len());
        let type_layouts = program.allocation_layouts(decoded, header_format)?;
        let fields = &program.fields;
        let static_layout = &program.static_layout;
        let runtime_exception_types = program.runtime_exception_types;
        let maximum_call_depth = u64::from(decoded.manifest.maximum_call_depth);
        let frame_arena_bytes = u64::from(decoded.manifest.required_stack_bytes);
        let maximum_coroutines = u64::from(decoded.manifest.maximum_coroutines);
        let frame_record_bytes = (core::mem::size_of::<Frame>() as u64)
            .checked_mul(maximum_call_depth)
            .and_then(|bytes| bytes.checked_mul(maximum_coroutines.checked_add(1)?))
            .and_then(|bytes| {
                bytes.checked_add(
                    maximum_coroutines.checked_mul(core::mem::size_of::<Vec<Frame>>() as u64)?,
                )
            })
            .ok_or(AdmissionError::ResidentStorageOverflow {
                component: ResidentStorageComponent::FrameRecords,
            })?;
        let task_scheduler_bytes = TaskScheduler::resident_bytes(maximum_coroutines)
            .and_then(|bytes| {
                Machine::task_failure_bytes(
                    maximum_coroutines,
                    runtime_exception_types[7].is_some(),
                )?
                .checked_add(bytes)
            })
            .ok_or(AdmissionError::ResidentStorageOverflow {
                component: ResidentStorageComponent::TaskScheduler,
            })?;
        let channel_bytes = ChannelArena::resident_bytes(
            u64::from(decoded.manifest.maximum_channels),
            u64::from(decoded.manifest.maximum_channel_values),
            maximum_coroutines,
        )
        .ok_or(AdmissionError::ResidentStorageOverflow {
            component: ResidentStorageComponent::Channels,
        })?;
        let static_bytes = align_u64(u64::from(static_layout.byte_len), 8)?;
        let type_initialization_bytes = (core::mem::size_of::<TypeInitializationState>() as u64)
            .checked_mul(checked_u32(type_layouts.len())?.into())
            .ok_or(AdmissionError::ResidentStorageOverflow {
                component: ResidentStorageComponent::TypeInitialization,
            })?;
        let external_root_bytes =
            ExternalRootTable::resident_bytes(decoded.manifest.maximum_host_requests)?;
        let storage_plan = StoragePlan::checked(StorageCharges {
            heap_arena_bytes: u64::from(profile.heap_bytes),
            heap_allocator_bytes: Heap::allocator_resident_bytes(),
            frame_arena_bytes,
            frame_record_bytes,
            task_scheduler_bytes,
            channel_bytes,
            static_bytes,
            type_initialization_bytes,
            external_root_bytes,
            pending_state_bytes: Machine::pending_state_bytes(),
            machine_fixed_bytes: Machine::fixed_state_bytes(),
        })?
        .with_header_format(header_format);

        let mut host_references = reserved(profile.host_references.len())?;
        for (index, reference) in profile.host_references.iter().enumerate() {
            if !type_exists(decoded, reference.ty)
                || profile.host_references[..index]
                    .iter()
                    .any(|prior| prior.handle == reference.handle)
            {
                return Err(AdmissionError::InvalidEntry);
            }
            let assignable_to = assignable_types(decoded, reference.ty)?;
            host_references.push(ResolvedHostReference {
                value: Ref32::external(reference.handle)
                    .ok_or(AdmissionError::StoragePlanOverflow)?,
                generation: reference.generation,
                ty: reference.ty,
                live: reference.live,
                assignable_to,
            });
        }

        let record_layouts = std::cell::RefCell::new(std::collections::HashMap::new());
        let resolution = CapabilityResolution {
            artifact: decoded,
            functions: &program.functions,
            capabilities,
            fields,
            field_offsets,
            type_offsets,
            type_layouts: &type_layouts,
            string_type: program.string_type,
            record_layouts: &record_layouts,
        };
        for &(block, instruction) in &program.host_calls {
            let block = &program.blocks[block];
            match program
                .code
                .get(block.code_start + instruction)
                .ok_or(AdmissionError::InvalidEntry)?
            {
                ResolvedInstruction::CapabilityCallSync {
                    dst,
                    capability,
                    operation,
                    args,
                } => validate_capability_call(
                    &resolution,
                    block.function,
                    *dst,
                    *capability,
                    *operation,
                    args,
                    false,
                )?,
                ResolvedInstruction::CapabilityCallAsync {
                    dst,
                    capability,
                    operation,
                    args,
                    ..
                } => validate_capability_call(
                    &resolution,
                    block.function,
                    *dst,
                    *capability,
                    *operation,
                    args,
                    true,
                )?,
                _ => return Err(AdmissionError::InvalidEntry),
            }
        }
        Ok(Self {
            program,
            admission: Arc::new(ExecutionImageInner {
                artifact,
                host_references: host_references.into_boxed_slice(),
                type_layouts,
                record_layouts: record_layouts.into_inner(),
                storage_plan,
                maximum_slice_budget: profile.maximum_slice_budget,
            }),
        })
    }

    #[cfg(feature = "program-sharing-benchmark")]
    pub(super) fn shared_program_identity(&self) -> usize {
        Arc::as_ptr(&self.program) as usize
    }

    pub(super) fn entry(&self) -> FunctionKey {
        self.program.functions[self.program.entry].key
    }

    pub(super) fn functions(&self) -> &[ResolvedFunction] {
        &self.program.functions
    }

    pub(super) fn registers_per_frame(&self) -> usize {
        self.program.registers_per_frame
    }

    pub(super) fn entry_index(&self) -> usize {
        self.program.entry
    }

    pub(super) fn function(&self, index: usize) -> Option<&ResolvedFunction> {
        self.program.functions.get(index)
    }

    pub(super) fn dispatch_target(&self, actual: TypeKey, declaration: usize) -> Option<usize> {
        let actual_type = self.type_index(actual)?;
        lookup_dispatch(
            &self.program.dispatch_entries,
            &self.program.dispatch_offsets,
            actual_type,
            declaration,
        )
    }

    pub(super) fn code(&self) -> &super::prepared::PreparedCode {
        &self.program.code
    }

    #[inline(always)]
    pub(super) fn operation(
        &self,
        block: usize,
        instruction: usize,
    ) -> Option<super::prepared::Operation> {
        let block = self.block(block)?;
        (instruction < block.instruction_count)
            .then(|| {
                self.program
                    .code
                    .operation(block.code_start + instruction)
                    .copied()
            })
            .flatten()
    }

    pub(super) fn instruction(
        &self,
        block: usize,
        instruction: usize,
    ) -> Option<&ResolvedInstruction> {
        self.instruction_for_execution(block, instruction, false)
    }

    #[inline]
    pub(super) fn instruction_for_execution(
        &self,
        block: usize,
        instruction: usize,
        reference: bool,
    ) -> Option<&ResolvedInstruction> {
        let block = self.block(block)?;
        (instruction < block.instruction_count)
            .then(|| {
                self.program
                    .code
                    .get_for_execution(block.code_start + instruction, reference)
            })
            .flatten()
    }

    pub(super) fn block(&self, index: usize) -> Option<&ResolvedBlock> {
        self.program.blocks.get(index)
    }

    pub(super) fn safepoint_map(
        &self,
        function: usize,
        block: usize,
        instruction_boundary: u32,
    ) -> Option<&SafepointMap> {
        self.program
            .functions
            .get(function)?
            .safepoints
            .binary_search_by_key(&(block, instruction_boundary), |safepoint| {
                (safepoint.block, safepoint.instruction_boundary)
            })
            .ok()
            .map(|index| &self.program.functions[function].safepoints[index].map)
    }

    #[cfg(test)]
    pub(super) fn test_replace_safepoint_offsets(
        &mut self,
        function: usize,
        block: usize,
        instruction_boundary: u32,
        offsets: Box<[u32]>,
    ) {
        let inner = Arc::get_mut(&mut self.admission).expect("test image must be uniquely owned");
        let mut program = prepare_program(&inner.artifact).expect("test program preparation");
        let safepoint = program.functions[function]
            .safepoints
            .iter_mut()
            .find(|safepoint| {
                safepoint.block == block && safepoint.instruction_boundary == instruction_boundary
            })
            .expect("test safepoint must exist");
        safepoint.map.reference_offsets = offsets;
        self.program = Arc::new(program);
    }

    #[cfg(test)]
    pub(super) fn test_remove_safepoints(&mut self, function: usize) {
        let inner = Arc::get_mut(&mut self.admission).expect("test image must be uniquely owned");
        let mut program = prepare_program(&inner.artifact).expect("test program preparation");
        program.functions[function].safepoints = Box::default();
        self.program = Arc::new(program);
    }

    pub(super) fn constant(&self, index: usize) -> Option<RuntimeValue> {
        self.program.constants.get(index).copied()
    }

    pub(super) fn content_hash(&self) -> [u8; 32] {
        self.program.content_hash
    }

    pub(super) fn maximum_call_depth(&self) -> usize {
        self.program.maximum_call_depth
    }

    pub(super) fn maximum_coroutines(&self) -> usize {
        self.program.maximum_coroutines
    }

    pub(super) fn maximum_channels(&self) -> usize {
        self.program.maximum_channels
    }

    pub(super) fn maximum_channel_values(&self) -> usize {
        self.program.maximum_channel_values
    }

    pub(super) fn external_root_capacity(&self) -> u32 {
        self.program.external_root_capacity
    }

    pub(super) fn minimum_slice_cost(&self) -> u32 {
        self.program.minimum_slice_cost
    }

    pub(super) fn maximum_slice_budget(&self) -> u32 {
        self.admission.maximum_slice_budget
    }

    pub(super) fn host_reference(&self, value: Ref32) -> Option<&ResolvedHostReference> {
        self.admission
            .host_references
            .iter()
            .find(|reference| reference.value == value)
    }

    pub(super) fn reference_type(&self, value: Ref32) -> Option<TypeKey> {
        match value.domain() {
            super::value::ReferenceDomain::External => self
                .host_reference(value)
                .filter(|entry| entry.live)
                .map(|entry| entry.ty),
            super::value::ReferenceDomain::Image => {
                self.literal_reference(value).and(self.program.string_type)
            }
            super::value::ReferenceDomain::Managed | super::value::ReferenceDomain::Reserved => {
                None
            }
        }
    }

    pub(super) fn storage_plan(&self) -> StoragePlan {
        self.admission.storage_plan
    }

    pub(super) fn type_name(&self, index: usize) -> Option<&[u16]> {
        let name = *self.program.type_name_indices.get(index)?;
        self.program
            .type_names
            .get(name)
            .map(|units| units.as_ref())
    }

    pub(super) fn type_layout(&self, key: TypeKey) -> Option<&RuntimeTypeLayout> {
        let index = checked_global_index(&self.program.type_offsets, key)?;
        self.admission.type_layouts.get(index)
    }

    pub(super) fn type_count(&self) -> usize {
        self.admission.type_layouts.len()
    }

    pub(super) fn type_index(&self, key: TypeKey) -> Option<usize> {
        checked_global_index(&self.program.type_offsets, key)
    }

    pub(super) fn type_id(&self, key: TypeKey) -> Option<u32> {
        u32::try_from(self.type_index(key)?).ok()
    }

    pub(super) fn type_key(&self, index: usize) -> Option<TypeKey> {
        self.program.type_keys.get(index).copied()
    }

    pub(super) fn is_class(&self, key: TypeKey) -> bool {
        self.type_index(key)
            .and_then(|index| self.program.class_types.get(index))
            .copied()
            .unwrap_or(false)
    }

    pub(super) fn type_initializer(&self, key: TypeKey) -> Option<usize> {
        let index = self.type_index(key)?;
        self.program.type_initializers.get(index).copied().flatten()
    }

    pub(super) fn type_superclass(&self, key: TypeKey) -> Option<TypeKey> {
        let index = self.type_index(key)?;
        self.program.type_superclasses.get(index).copied().flatten()
    }

    pub(super) fn is_assignable(&self, actual: TypeKey, target: TypeKey) -> bool {
        checked_global_index(&self.program.type_offsets, actual)
            .and_then(|index| self.program.assignable_types.get(index))
            .is_some_and(|types| types.contains(&target))
    }

    pub(super) fn array_element_type(&self, array: TypeKey) -> Option<ResolvedValueType> {
        let index = checked_global_index(&self.program.type_offsets, array)?;
        self.program
            .array_element_types
            .get(index)
            .copied()
            .flatten()
    }

    pub(super) fn field(&self, index: usize) -> Option<&ResolvedField> {
        self.program.fields.get(index)
    }

    pub(super) fn record_layout(&self, ty: TypeKey) -> Option<&super::record::RecordLayout> {
        self.admission.record_layouts.get(&ty)
    }

    pub(super) fn fields(&self) -> &[ResolvedField] {
        &self.program.fields
    }

    pub(super) fn static_layout(&self) -> &FrameLayout {
        &self.program.static_layout
    }

    pub(super) fn literal(&self, index: usize) -> Option<&ResolvedLiteral> {
        let canonical = *self.program.literal_ids.get(index)?;
        self.program.literals.get(canonical)
    }

    pub(super) fn literal_bytes(&self, literal: ResolvedLiteral) -> &[u8] {
        literal.bytes.slice(&self.program.artifact_bytes)
    }

    pub(super) fn literal_reference(&self, value: Ref32) -> Option<ResolvedLiteral> {
        (value.domain() == super::value::ReferenceDomain::Image)
            .then(|| self.program.literals.get(value.payload() as usize).copied())
            .flatten()
    }

    pub(super) fn string_type(&self) -> Option<TypeKey> {
        self.program.string_type
    }

    pub(super) fn runtime_exception_type(&self, tag: u8) -> Option<TypeKey> {
        self.program
            .runtime_exception_types
            .get(tag.checked_sub(1)? as usize)
            .copied()
            .flatten()
    }

    pub(super) fn empty_string(&self) -> Option<RuntimeValue> {
        let index = self
            .program
            .literals
            .iter()
            .position(|literal| literal.code_units == 0)?;
        Some(RuntimeValue::Reference(Ref32::image(index as u32)?))
    }
}

pub(crate) fn prepare_program(
    artifact: &VerifiedArtifact,
) -> Result<PreparedProgram, AdmissionError> {
    let decoded = artifact.decoded();
    let function_offsets = offsets(decoded.modules.iter().map(|module| module.functions.len()))?;
    let block_offsets = offsets(decoded.modules.iter().map(|module| module.blocks.len()))?;
    let constant_offsets = offsets(decoded.modules.iter().map(|module| module.constants.len()))?;
    let type_offsets = offsets(decoded.modules.iter().map(|module| module.types.len()))?;
    let type_keys = resolve_type_keys(&type_offsets)?;
    let field_offsets = offsets(decoded.modules.iter().map(|module| module.fields.len()))?;
    let literal_offsets = offsets(
        decoded
            .modules
            .iter()
            .map(|module| module.utf16_literals.len()),
    )?;
    // Only payload-relative offsets are retained. Header size affects allocation
    // charges, which are independently derived for each admitted machine.
    let field_layouts =
        derive_type_layouts(decoded, &type_offsets, &field_offsets, HeaderFormat::Legacy)?;
    let (fields, _static_slot_count) =
        resolve_fields(decoded, &type_offsets, &field_offsets, &field_layouts)?;
    let static_atoms = fields
        .iter()
        .filter(|field| field.static_slot.is_some())
        .map(|field| physical_atom(field.value_type))
        .collect::<Result<Vec<_>, _>>()?;
    let static_layout = FrameLayout::derive_scalars(&static_atoms)
        .map_err(|_| AdmissionError::StoragePlanOverflow)?;
    let total_types = *type_offsets.last().ok_or(AdmissionError::InvalidEntry)?;
    let mut type_initializers = reserved(total_types)?;
    let mut type_superclasses = reserved(total_types)?;
    let mut class_types = reserved(total_types)?;
    for (module_id, module) in decoded.modules.iter().enumerate() {
        for nominal in &module.types {
            if let NominalType::Class {
                super_type,
                initializer,
                ..
            } = nominal
            {
                type_initializers.push(
                    initializer
                        .map(|initializer| {
                            function_offsets[module_id]
                                .checked_add(initializer.0 as usize)
                                .filter(|index| *index < function_offsets[module_id + 1])
                                .ok_or(AdmissionError::InvalidEntry)
                        })
                        .transpose()?,
                );
                type_superclasses.push(resolve_type(decoded, module_id, *super_type));
                class_types.push(true);
            } else {
                type_initializers.push(None);
                type_superclasses.push(None);
                class_types.push(false);
            }
        }
    }
    let mut assignable_type_sets =
        reserved(*type_offsets.last().ok_or(AdmissionError::InvalidEntry)?)?;
    for (module, nominal_types) in decoded.modules.iter().enumerate() {
        for ty in 0..nominal_types.types.len() {
            assignable_type_sets.push(assignable_types(
                decoded,
                TypeKey {
                    module: checked_u32(module)?,
                    ty: checked_u32(ty)?,
                },
            )?);
        }
    }
    let mut array_element_types =
        reserved(*type_offsets.last().ok_or(AdmissionError::InvalidEntry)?)?;
    for (module, nominal_types) in decoded.modules.iter().enumerate() {
        for nominal in &nominal_types.types {
            array_element_types.push(match nominal {
                NominalType::Array { element, .. } => {
                    Some(resolve_value_type(decoded, module, *element)?)
                }
                _ => None,
            });
        }
    }
    let string_type = resolve_standard_string_type(decoded)?;
    let mut runtime_exception_types = [None; 8];
    for (module_id, module) in decoded.modules.iter().enumerate() {
        for (type_id, nominal) in module.types.iter().enumerate() {
            if let NominalType::Class { flags, .. } = nominal {
                let tag = flags >> 3;
                if tag != 0 {
                    runtime_exception_types[tag as usize - 1] = Some(TypeKey {
                        module: module_id as u32,
                        ty: type_id as u32,
                    });
                }
            }
        }
    }
    let (mut literals, literal_ids) = resolve_literals(decoded, &literal_offsets)?;
    if string_type.is_some() && !literals.iter().any(|literal| literal.code_units == 0) {
        let mut with_empty = literals.into_vec();
        with_empty
            .try_reserve_exact(1)
            .map_err(|_| AdmissionError::AllocationFailed)?;
        with_empty.push(ResolvedLiteral {
            bytes: ByteRange { start: 0, end: 0 },
            code_units: 0,
        });
        literals = with_empty.into_boxed_slice();
    }
    let mut constants = reserved(
        *constant_offsets
            .last()
            .ok_or(AdmissionError::InvalidEntry)?,
    )?;
    for (module_id, module) in decoded.modules.iter().enumerate() {
        for constant in &module.constants {
            constants.push(resolve_constant(
                constant,
                module_id,
                &literal_offsets,
                &literal_ids,
            )?);
        }
    }

    let total_functions = *function_offsets
        .last()
        .ok_or(AdmissionError::InvalidEntry)?;
    let mut functions = reserved(total_functions)?;
    let mut registers_per_frame = 0_usize;
    for (module_id, module) in decoded.modules.iter().enumerate() {
        for (function_id, function) in module.functions.iter().enumerate() {
            let signature_key = resolve_type(decoded, module_id, function.signature)
                .ok_or(AdmissionError::InvalidEntry)?;
            let NominalType::Function { result, .. } =
                &decoded.modules[signature_key.module as usize].types[signature_key.ty as usize]
            else {
                return Err(AdmissionError::InvalidEntry);
            };
            let mut registers = reserved(function.values.len())?;
            for value in &function.values {
                registers.push(resolve_value_type(decoded, module_id, value.semantic_type)?);
            }
            let frame_layout = FrameLayout::derive(&function.values)
                .map_err(|_| AdmissionError::StoragePlanOverflow)?;
            let mut register_accesses = reserved(registers.len())?;
            for (register, value_type) in registers.iter().enumerate() {
                register_accesses.push(frame_layout.value_access(value_type.kind, register));
            }
            let local_roots = module
                .safepoint_roots
                .iter()
                .filter(|roots| roots.function.0 as usize == function_id);
            let mut safepoints = Vec::new();
            let first_block = function.first_block.0 as usize;
            let block_end = first_block
                .checked_add(function.block_count as usize)
                .ok_or(AdmissionError::StoragePlanOverflow)?;
            let expected_safepoints = (first_block..block_end)
                .try_fold(0_usize, |total, block| {
                    total.checked_add(module.code.get(block)?.instructions.len())
                })
                .ok_or(AdmissionError::InvalidEntry)?;
            safepoints
                .try_reserve_exact(expected_safepoints)
                .map_err(|_| AdmissionError::AllocationFailed)?;
            for roots in local_roots {
                let local_block = roots.block.0 as usize;
                let code = module
                    .code
                    .get(local_block)
                    .ok_or(AdmissionError::InvalidEntry)?;
                if module
                    .blocks
                    .get(local_block)
                    .is_none_or(|block| block.owner_function.0 as usize != function_id)
                    || roots.instruction_boundary as usize >= code.instructions.len()
                {
                    return Err(AdmissionError::InvalidEntry);
                }
                let block = block_offsets[module_id]
                    .checked_add(local_block)
                    .ok_or(AdmissionError::StoragePlanOverflow)?;
                if safepoints
                    .last()
                    .is_some_and(|previous: &ResolvedSafepoint| {
                        (previous.block, previous.instruction_boundary)
                            >= (block, roots.instruction_boundary)
                    })
                {
                    return Err(AdmissionError::InvalidEntry);
                }
                safepoints.push(ResolvedSafepoint {
                    block,
                    instruction_boundary: roots.instruction_boundary,
                    map: SafepointMap::derive(&frame_layout, &roots.references)
                        .map_err(|_| AdmissionError::InvalidEntry)?,
                });
            }
            if safepoints.len() != expected_safepoints {
                return Err(AdmissionError::InvalidEntry);
            }
            registers_per_frame = registers_per_frame.max(registers.len());
            let exception_start = function.first_exception as usize;
            let exception_end = exception_start
                .checked_add(function.exception_count as usize)
                .ok_or(AdmissionError::InvalidEntry)?;
            let entries = module
                .exceptions
                .get(exception_start..exception_end)
                .ok_or(AdmissionError::InvalidEntry)?;
            let mut handlers = reserved(entries.len())?;
            for entry in entries {
                let protected_start = block_offsets[module_id]
                    .checked_add(entry.first_protected_block.0 as usize)
                    .ok_or(AdmissionError::StoragePlanOverflow)?;
                handlers.push(ResolvedExceptionHandler {
                    protected_start,
                    protected_end: protected_start
                        .checked_add(entry.protected_block_count as usize)
                        .ok_or(AdmissionError::StoragePlanOverflow)?,
                    catch_type: if entry.catch_type.0 == u32::MAX {
                        None
                    } else {
                        Some(
                            resolve_type(decoded, module_id, entry.catch_type)
                                .ok_or(AdmissionError::InvalidEntry)?,
                        )
                    },
                    handler_block: block_offsets[module_id]
                        .checked_add(entry.handler_block.0 as usize)
                        .ok_or(AdmissionError::StoragePlanOverflow)?,
                    exception_register: entry.exception_register,
                });
            }
            // Stable ordering preserves source order for catches of the same region.
            handlers.sort_by_key(|handler| handler.protected_end - handler.protected_start);
            functions.push(ResolvedFunction {
                key: FunctionKey {
                    module: module_id as u32,
                    function: function_id as u32,
                },
                register_count: function.register_count as usize,
                parameter_count: function.parameter_count as usize,
                registers: registers.into_boxed_slice(),
                register_accesses: register_accesses.into_boxed_slice(),
                frame_layout,
                safepoints: safepoints.into_boxed_slice(),
                handlers: handlers.into_boxed_slice(),
                result: resolve_value_type(decoded, signature_key.module as usize, *result)?,
                first_block: block_offsets[module_id]
                    .checked_add(function.first_block.0 as usize)
                    .ok_or(AdmissionError::StoragePlanOverflow)?,
                block_count: function.block_count as usize,
                static_owner: if function.flags & (1 << 1) != 0 {
                    resolve_type(decoded, module_id, function.owner).filter(|owner| {
                        matches!(
                            decoded.modules[owner.module as usize].types[owner.ty as usize],
                            NominalType::Class { .. }
                        )
                    })
                } else {
                    None
                },
            });
        }
    }

    let dispatch_entries = resolve_dispatch_entries(
        decoded,
        &function_offsets,
        &type_offsets,
        &assignable_type_sets,
        &functions,
    )?;

    let dispatch_offsets = resolve_dispatch_offsets(&dispatch_entries, type_keys.len())?;
    // One linear pass per program, never a scan of all classes per call.
    // Prefer a concrete declared receiver. For an interface, use the sole
    // receiver in this image if one exists. Both choices require a guard.
    let mut sole = reserved(functions.len())?;
    sole.resize(functions.len(), None);
    for entry in &dispatch_entries {
        let slot = &mut sole[entry.declaration];
        *slot = Some(if slot.is_none() {
            entry.actual_type
        } else {
            usize::MAX
        });
    }
    let dispatch_hint = |receiver: TypeKey, declaration: usize| {
        let declared = checked_global_index(&type_offsets, receiver)?;
        let lookup = |id: usize| {
            let key = *type_keys.get(id)?;
            let target = lookup_dispatch(&dispatch_entries, &dispatch_offsets, id, declaration)?;
            Some((key, target))
        };
        lookup(declared).or_else(|| lookup((*sole.get(declaration)?)?))
    };

    let mut blocks = reserved(*block_offsets.last().ok_or(AdmissionError::InvalidEntry)?)?;
    let instruction_resolution = InstructionResolution {
        function_offsets: &function_offsets,
        block_offsets: &block_offsets,
        constant_offsets: &constant_offsets,
        fields: &fields,
        field_offsets: &field_offsets,
    };
    let mut host_calls = Vec::new();
    let mut prepared_code = super::prepared::CodeBuilder::default();
    for (module_id, module) in decoded.modules.iter().enumerate() {
        for (block_id, block) in module.blocks.iter().enumerate() {
            let function = function_offsets[module_id]
                .checked_add(block.owner_function.0 as usize)
                .ok_or(AdmissionError::StoragePlanOverflow)?;
            let code = module
                .code
                .get(block_id)
                .ok_or(AdmissionError::InvalidEntry)?;
            let mut instructions = reserved(code.instructions.len())?;
            for (instruction_id, instruction) in code.instructions.iter().enumerate() {
                if matches!(
                    instruction,
                    Instruction::CapabilityCallSync { .. }
                        | Instruction::CapabilityCallAsync { .. }
                ) {
                    host_calls
                        .try_reserve(1)
                        .map_err(|_| AdmissionError::AllocationFailed)?;
                    host_calls.push((blocks.len(), instruction_id));
                }
                instructions.push(resolve_instruction(
                    decoded,
                    module_id,
                    &instruction_resolution,
                    instruction,
                )?);
            }
            let instruction_count = instructions.len();
            let code_start = prepared_code.push_block(
                instructions,
                &functions[function],
                &functions,
                &constants,
                dispatch_hint,
                &type_offsets,
            )?;
            blocks.push(ResolvedBlock {
                function,
                fixed_cost: code.fixed_cost,
                code_start,
                instruction_count,
            });
        }
    }

    // Deduplicate by the verified metadata identity, so repeated type names do not amplify storage.
    // The shared UTF-16 pool is bounded by twice the source metadata bytes plus one index per type.
    let mut name_ids = std::collections::HashMap::new();
    name_ids
        .try_reserve(type_keys.len())
        .map_err(|_| AdmissionError::StoragePlanOverflow)?;
    let mut type_names = reserved(type_keys.len())?;
    let mut type_name_indices = reserved(type_keys.len())?;
    for (module_id, module) in decoded.modules.iter().enumerate() {
        for ty in &module.types {
            let name = match ty {
                NominalType::Class { name, .. }
                | NominalType::Interface { name, .. }
                | NominalType::Array { name, .. }
                | NominalType::Function { name, .. }
                | NominalType::InlineValue { name, .. } => *name,
            };
            let index = if let Some(index) = name_ids.get(&(module_id, name)) {
                *index
            } else {
                let bytes = module
                    .strings
                    .get(name as usize)
                    .ok_or(AdmissionError::InvalidEntry)?
                    .slice(&decoded.bytes);
                let text = std::str::from_utf8(bytes).map_err(|_| AdmissionError::InvalidEntry)?;
                let index = type_names.len();
                let mut units = reserved(text.encode_utf16().count())?;
                units.extend(text.encode_utf16());
                type_names.push(units.into_boxed_slice());
                name_ids.insert((module_id, name), index);
                index
            };
            type_name_indices.push(index);
        }
    }

    let entry_key = artifact.entry();
    let entry = function_offsets
        .get(entry_key.module as usize)
        .and_then(|offset| offset.checked_add(entry_key.function as usize))
        .filter(|entry| *entry < functions.len())
        .ok_or(AdmissionError::InvalidEntry)?;
    Ok(PreparedProgram {
        content_hash: artifact.content_hash(),
        artifact_bytes: decoded.bytes.clone(),
        _bytes_owner: crate::shared_bytes::SharedBytes::new(Arc::clone(&decoded.bytes)),
        entry,
        functions: functions.into_boxed_slice(),
        dispatch_entries,
        dispatch_offsets,
        blocks: blocks.into_boxed_slice(),
        code: prepared_code.finish()?,
        constants: constants.into_boxed_slice(),
        type_offsets,
        type_keys,
        type_name_indices: type_name_indices.into_boxed_slice(),
        type_names: type_names.into_boxed_slice(),
        type_initializers: type_initializers.into_boxed_slice(),
        type_superclasses: type_superclasses.into_boxed_slice(),
        class_types: class_types.into_boxed_slice(),
        assignable_types: assignable_type_sets.into_boxed_slice(),
        array_element_types: array_element_types.into_boxed_slice(),
        literals,
        literal_ids,
        string_type,
        runtime_exception_types,
        registers_per_frame,
        maximum_call_depth: decoded.manifest.maximum_call_depth as usize,
        maximum_coroutines: decoded.manifest.maximum_coroutines as usize,
        maximum_channels: decoded.manifest.maximum_channels as usize,
        maximum_channel_values: decoded.manifest.maximum_channel_values as usize,
        external_root_capacity: decoded.manifest.maximum_host_requests,
        minimum_slice_cost: decoded.manifest.minimum_slice_cost,
        fields,
        static_layout,
        field_offsets,
        host_calls: host_calls.into_boxed_slice(),
        allocation_layouts: std::array::from_fn(|_| std::sync::OnceLock::new()),
        #[cfg(feature = "execution-prototype")]
        prototypes: std::array::from_fn(|_| std::sync::OnceLock::new()),
    })
}

fn resolve_standard_string_type(
    artifact: &DecodedArtifact,
) -> Result<Option<TypeKey>, AdmissionError> {
    let mut found = None;
    for (module_id, module) in artifact.modules.iter().enumerate() {
        if module.flags != 2 {
            continue;
        }
        for export in &module.exports {
            let is_string = export.kind == 0
                && export.visibility == 1
                && module
                    .strings
                    .get(export.name as usize)
                    .is_some_and(|name| name.slice(&artifact.bytes) == b"kotlin.String");
            if !is_string {
                continue;
            }
            let candidate = TypeKey {
                module: checked_u32(module_id)?,
                ty: export.local_symbol,
            };
            if found.replace(candidate).is_some() {
                return Err(AdmissionError::InvalidEntry);
            }
        }
    }
    Ok(found)
}

fn derive_type_layouts(
    artifact: &DecodedArtifact,
    type_offsets: &[usize],
    field_offsets: &[usize],
    header_format: HeaderFormat,
) -> Result<Box<[RuntimeTypeLayout]>, AdmissionError> {
    let total = *type_offsets.last().ok_or(AdmissionError::InvalidEntry)?;
    let mut layouts = reserved(total)?;
    layouts.resize_with(total, || None);
    let mut visiting = reserved(total)?;
    visiting.resize(total, false);
    for (module, module_types) in artifact.modules.iter().enumerate() {
        for ty in 0..module_types.types.len() {
            derive_type_layout(
                artifact,
                type_offsets,
                field_offsets,
                header_format,
                TypeKey {
                    module: checked_u32(module)?,
                    ty: checked_u32(ty)?,
                },
                &mut layouts,
                &mut visiting,
            )?;
        }
    }
    let mut resolved = reserved(total)?;
    for layout in layouts {
        resolved.push(layout.ok_or(AdmissionError::InvalidEntry)?);
    }
    Ok(resolved.into_boxed_slice())
}

fn derive_type_layout(
    artifact: &DecodedArtifact,
    type_offsets: &[usize],
    field_offsets: &[usize],
    header_format: HeaderFormat,
    key: TypeKey,
    layouts: &mut [Option<RuntimeTypeLayout>],
    visiting: &mut [bool],
) -> Result<(), AdmissionError> {
    let index = global_index(type_offsets, key)?;
    if layouts[index].is_some() {
        return Ok(());
    }
    if core::mem::replace(&mut visiting[index], true) {
        return Err(AdmissionError::InvalidEntry);
    }
    let module = artifact
        .modules
        .get(key.module as usize)
        .ok_or(AdmissionError::InvalidEntry)?;
    let nominal = module
        .types
        .get(key.ty as usize)
        .ok_or(AdmissionError::InvalidEntry)?;
    let layout = match nominal {
        NominalType::Class {
            super_type,
            field_start,
            field_count,
            ..
        } => {
            let superclass = resolve_type(artifact, key.module as usize, *super_type);
            let inherited = if let Some(superclass) = superclass {
                derive_type_layout(
                    artifact,
                    type_offsets,
                    field_offsets,
                    header_format,
                    superclass,
                    layouts,
                    visiting,
                )?;
                match layouts[global_index(type_offsets, superclass)?].as_ref() {
                    Some(RuntimeTypeLayout::Object(layout)) => Some(layout),
                    _ => return Err(AdmissionError::InvalidEntry),
                }
            } else {
                None
            };
            let start = *field_start as usize;
            let count = *field_count as usize;
            let end = start
                .checked_add(count)
                .ok_or(AdmissionError::StoragePlanOverflow)?;
            let declared = module
                .fields
                .get(start..end)
                .ok_or(AdmissionError::InvalidEntry)?;
            let mut specs = reserved(declared.len())?;
            for (relative, field) in declared.iter().enumerate() {
                if field.flags & 2 != 0 {
                    continue;
                }
                let local_field = start
                    .checked_add(relative)
                    .ok_or(AdmissionError::StoragePlanOverflow)?;
                let field = field_offsets[key.module as usize]
                    .checked_add(local_field)
                    .ok_or(AdmissionError::StoragePlanOverflow)?;
                specs.push(FieldSpec {
                    field: checked_u32(field)?,
                    width: value_width(field_value_type(module, local_field)?)?,
                });
            }
            RuntimeTypeLayout::Object(object_layout(inherited, &specs, header_format)?)
        }
        NominalType::Array {
            element, storage, ..
        } => RuntimeTypeLayout::Array {
            element: match storage {
                1 => ValueWidth::I8,
                2 => ValueWidth::I16,
                3 => ValueWidth::U8,
                4 => ValueWidth::U16,
                _ => value_width(*element)?,
            },
        },
        NominalType::Interface { .. }
        | NominalType::Function { .. }
        | NominalType::InlineValue { .. } => RuntimeTypeLayout::NonHeap,
    };
    visiting[index] = false;
    layouts[index] = Some(layout);
    Ok(())
}

fn field_value_type(
    module: &crate::artifact::DecodedModule,
    local_field: usize,
) -> Result<ValueType, AdmissionError> {
    module
        .fields
        .get(local_field)
        .map(|field| field.value_type)
        .ok_or(AdmissionError::InvalidEntry)
}

fn resolve_fields(
    artifact: &DecodedArtifact,
    type_offsets: &[usize],
    field_offsets: &[usize],
    type_layouts: &[RuntimeTypeLayout],
) -> Result<(Box<[ResolvedField]>, u32), AdmissionError> {
    let total = *field_offsets.last().ok_or(AdmissionError::InvalidEntry)?;
    let mut fields = reserved(total)?;
    let mut static_slot_count = 0_u32;
    for (module_id, module) in artifact.modules.iter().enumerate() {
        for (local_field, field) in module.fields.iter().enumerate() {
            let owner = resolve_type(artifact, module_id, field.owner)
                .ok_or(AdmissionError::InvalidEntry)?;
            let global_field = field_offsets[module_id]
                .checked_add(local_field)
                .ok_or(AdmissionError::StoragePlanOverflow)?;
            let is_static = field.flags & 2 != 0;
            let static_slot = if is_static {
                let slot = static_slot_count;
                static_slot_count = static_slot_count
                    .checked_add(1)
                    .ok_or(AdmissionError::StoragePlanOverflow)?;
                Some(slot)
            } else {
                None
            };
            let offset = if is_static {
                None
            } else {
                match type_layouts.get(global_index(type_offsets, owner)?) {
                    Some(RuntimeTypeLayout::Object(layout)) => layout
                        .fields
                        .iter()
                        .find(|layout| layout.field as usize == global_field)
                        .map(|layout| layout.offset),
                    _ => None,
                }
                .ok_or(AdmissionError::InvalidEntry)
                .map(Some)?
            };
            fields.push(ResolvedField {
                owner,
                value_type: resolve_value_type(artifact, module_id, field.value_type)?,
                offset,
                static_slot,
            });
        }
    }
    Ok((fields.into_boxed_slice(), static_slot_count))
}

fn resolve_literals(
    artifact: &DecodedArtifact,
    literal_offsets: &[usize],
) -> Result<ResolvedLiterals, AdmissionError> {
    let total = *literal_offsets.last().ok_or(AdmissionError::InvalidEntry)?;
    let mut ranges = reserved(total)?;
    for module in &artifact.modules {
        for range in &module.utf16_literals {
            ranges.push(*range);
        }
    }
    deduplicate_literal_ranges(&artifact.bytes, &ranges)
}

pub(super) fn deduplicate_literal_ranges(
    bytes: &[u8],
    ranges: &[ByteRange],
) -> Result<ResolvedLiterals, AdmissionError> {
    let mut order = reserved(ranges.len())?;
    order.extend(0..ranges.len());
    order.sort_unstable_by(|left, right| {
        ranges[*left]
            .slice(bytes)
            .cmp(ranges[*right].slice(bytes))
            .then_with(|| left.cmp(right))
    });

    let mut unique_count = 0_usize;
    let mut previous: Option<&[u8]> = None;
    for index in &order {
        let raw = ranges[*index].slice(bytes);
        if previous != Some(raw) {
            unique_count = unique_count
                .checked_add(1)
                .ok_or(AdmissionError::StoragePlanOverflow)?;
            previous = Some(raw);
        }
    }

    let mut literals: Vec<ResolvedLiteral> = reserved(unique_count)?;
    let mut literal_ids = reserved(ranges.len())?;
    literal_ids.resize(ranges.len(), usize::MAX);
    for source_id in order {
        let range = ranges[source_id];
        let raw = range.slice(bytes);
        if literals
            .last()
            .is_none_or(|literal| literal.bytes.slice(bytes) != raw)
        {
            let code_units = checked_u32(raw.len() / 2)?;
            literals.push(ResolvedLiteral {
                bytes: range,
                code_units,
            });
        }
        literal_ids[source_id] = literals.len() - 1;
    }
    Ok((literals.into_boxed_slice(), literal_ids.into_boxed_slice()))
}

fn global_index(offsets: &[usize], key: TypeKey) -> Result<usize, AdmissionError> {
    checked_global_index(offsets, key).ok_or(AdmissionError::InvalidEntry)
}

pub(super) fn checked_global_index(offsets: &[usize], key: TypeKey) -> Option<usize> {
    let module = key.module as usize;
    let start = *offsets.get(module)?;
    let end = *offsets.get(module.checked_add(1)?)?;
    start
        .checked_add(key.ty as usize)
        .filter(|index| *index < end)
}

fn checked_u32(value: usize) -> Result<u32, AdmissionError> {
    u32::try_from(value).map_err(|_| AdmissionError::StoragePlanOverflow)
}

fn align_u64(value: u64, alignment: u64) -> Result<u64, AdmissionError> {
    value
        .checked_add(alignment - 1)
        .map(|value| value & !(alignment - 1))
        .ok_or(AdmissionError::StoragePlanOverflow)
}

fn value_width(value: ValueType) -> Result<ValueWidth, AdmissionError> {
    match value.kind {
        1 => Ok(ValueWidth::I32),
        2 => Ok(ValueWidth::I64),
        3 => Ok(ValueWidth::F32),
        4 => Ok(ValueWidth::F64),
        5 => Ok(ValueWidth::Bool),
        6 => Ok(ValueWidth::Char),
        7 => Ok(ValueWidth::Ref),
        _ => Err(AdmissionError::InvalidEntry),
    }
}

pub(super) fn frame_charge(values: &[FunctionValue]) -> Result<u64, AdmissionError> {
    let layout = FrameLayout::derive(values).map_err(|_| AdmissionError::StoragePlanOverflow)?;
    align_u64(u64::from(layout.byte_len), 8)
}

fn check_profile(
    artifact: &DecodedArtifact,
    profile: &ExecutionProfile,
) -> Result<(), AdmissionError> {
    if profile.heap_bytes < 32 || !profile.heap_bytes.is_multiple_of(16) {
        return Err(AdmissionError::InvalidHeapSize {
            supplied: profile.heap_bytes,
        });
    }
    let manifest = artifact.manifest;
    if manifest.compiler_abi != profile.compiler_abi {
        return Err(AdmissionError::CompilerAbiMismatch);
    }
    if manifest.platform_abi != profile.platform_abi {
        return Err(AdmissionError::PlatformAbiMismatch);
    }
    if manifest.required_capabilities & !profile.capability_mask != 0 {
        return Err(AdmissionError::MissingCapability {
            index: (manifest.required_capabilities & !profile.capability_mask).trailing_zeros()
                as u8,
        });
    }
    check_limit(
        manifest.required_heap_bytes,
        profile.heap_bytes,
        |required, available| AdmissionError::HeapLimit {
            required,
            available,
        },
    )?;
    check_limit(
        manifest.maximum_call_depth,
        profile.maximum_call_depth,
        |required, available| AdmissionError::CallDepthLimit {
            required,
            available,
        },
    )?;
    check_limit(
        manifest.maximum_coroutines,
        profile.maximum_coroutines,
        |required, available| AdmissionError::CoroutineLimit {
            required,
            available,
        },
    )?;
    check_limit(
        manifest.maximum_channels,
        profile.maximum_channels,
        |required, available| AdmissionError::ChannelLimit {
            required,
            available,
        },
    )?;
    check_limit(
        manifest.maximum_channel_values,
        profile.maximum_channel_values,
        |required, available| AdmissionError::ChannelValueLimit {
            required,
            available,
        },
    )?;
    check_limit(
        manifest.maximum_host_requests,
        profile.maximum_host_requests,
        |required, available| AdmissionError::HostRequestLimit {
            required,
            available,
        },
    )?;
    check_limit(
        manifest.maximum_events,
        profile.maximum_events,
        |required, available| AdmissionError::EventLimit {
            required,
            available,
        },
    )?;
    check_limit(
        manifest.minimum_slice_cost,
        profile.maximum_slice_budget,
        |required, available| AdmissionError::SliceLimit {
            required,
            available,
        },
    )?;
    let largest_frame_charge = artifact
        .modules
        .iter()
        .flat_map(|module| &module.functions)
        .filter(|function| function.flags & (1 << 3) == 0)
        .map(|function| frame_charge(&function.values))
        .try_fold(0_u64, |largest, charge| {
            charge.map(|charge| largest.max(charge))
        })?;
    let reservation = largest_frame_charge
        .checked_mul(u64::from(manifest.maximum_call_depth))
        .ok_or(AdmissionError::StoragePlanOverflow)?;
    if u64::from(manifest.required_stack_bytes) < reservation {
        return Err(AdmissionError::FrameStorageLimit {
            required: reservation,
            available: u64::from(manifest.required_stack_bytes),
        });
    }
    if profile.frame_storage_bytes < reservation {
        return Err(AdmissionError::FrameStorageLimit {
            required: reservation,
            available: profile.frame_storage_bytes,
        });
    }
    Ok(())
}

fn check_limit<F>(required: u32, available: u32, error: F) -> Result<(), AdmissionError>
where
    F: FnOnce(u32, u32) -> AdmissionError,
{
    if required > available {
        Err(error(required, available))
    } else {
        Ok(())
    }
}

// Managed headers carry global type IDs. Resolve the reverse mapping once in
// the shared immutable image instead of searching module offsets at each access.
fn resolve_type_keys(type_offsets: &[usize]) -> Result<Box<[TypeKey]>, AdmissionError> {
    if type_offsets.first() != Some(&0) {
        return Err(AdmissionError::InvalidEntry);
    }
    let mut keys = reserved(*type_offsets.last().ok_or(AdmissionError::InvalidEntry)?)?;
    for (module, offsets) in type_offsets.windows(2).enumerate() {
        let count = offsets[1]
            .checked_sub(offsets[0])
            .ok_or(AdmissionError::InvalidEntry)?;
        let module = checked_u32(module)?;
        for ty in 0..count {
            keys.push(TypeKey {
                module,
                ty: checked_u32(ty)?,
            });
        }
    }
    Ok(keys.into_boxed_slice())
}

fn offsets(lengths: impl Iterator<Item = usize>) -> Result<Box<[usize]>, AdmissionError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(lengths.size_hint().0 + 1)
        .map_err(|_| AdmissionError::AllocationFailed)?;
    values.push(0_usize);
    for length in lengths {
        let next = values
            .last()
            .and_then(|value| value.checked_add(length))
            .ok_or(AdmissionError::StoragePlanOverflow)?;
        values.push(next);
    }
    Ok(values.into_boxed_slice())
}

fn reserved<T>(capacity: usize) -> Result<Vec<T>, AdmissionError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(capacity)
        .map_err(|_| AdmissionError::AllocationFailed)?;
    Ok(values)
}

fn resolve_constant(
    value: &Constant,
    module_id: usize,
    literal_offsets: &[usize],
    literal_ids: &[usize],
) -> Result<RuntimeValue, AdmissionError> {
    Ok(match value {
        Constant::I32(value) => RuntimeValue::I32(*value),
        Constant::I64(value) => RuntimeValue::I64(*value),
        Constant::F32(bits) => RuntimeValue::F32(*bits),
        Constant::F64(bits) => RuntimeValue::F64(*bits),
        Constant::Bool(value) => RuntimeValue::Bool(*value),
        Constant::Char(value) => RuntimeValue::Char(*value),
        Constant::Null => RuntimeValue::Null,
        Constant::String(literal) => {
            let source = literal_offsets
                .get(module_id)
                .and_then(|offset| offset.checked_add(literal.0 as usize))
                .ok_or(AdmissionError::InvalidEntry)?;
            let canonical = *literal_ids
                .get(source)
                .ok_or(AdmissionError::InvalidEntry)?;
            RuntimeValue::Reference(
                Ref32::image(
                    u32::try_from(canonical).map_err(|_| AdmissionError::StoragePlanOverflow)?,
                )
                .ok_or(AdmissionError::StoragePlanOverflow)?,
            )
        }
    })
}

fn resolve_value_type(
    artifact: &DecodedArtifact,
    module: usize,
    value: ValueType,
) -> Result<ResolvedValueType, AdmissionError> {
    Ok(ResolvedValueType {
        kind: value.kind,
        nullable: value.flags & 1 != 0,
        nominal: if value.kind == 7 || value.kind == 8 {
            Some(
                resolve_type(artifact, module, value.nominal_type)
                    .ok_or(AdmissionError::InvalidEntry)?,
            )
        } else {
            None
        },
    })
}

fn physical_atom(value: ResolvedValueType) -> Result<PhysicalAtom, AdmissionError> {
    match value.kind {
        1 | 5 | 6 => Ok(PhysicalAtom::I32),
        2 => Ok(PhysicalAtom::I64),
        3 => Ok(PhysicalAtom::F32),
        4 => Ok(PhysicalAtom::F64),
        7 => Ok(PhysicalAtom::Ref32),
        _ => Err(AdmissionError::InvalidEntry),
    }
}

pub(super) fn resolve_type(
    artifact: &DecodedArtifact,
    module: usize,
    reference: TypeId,
) -> Option<TypeKey> {
    if reference.0 == u32::MAX {
        return None;
    }
    if reference.0 & 0x8000_0000 == 0 {
        let ty = reference.0 as usize;
        return (ty < artifact.modules.get(module)?.types.len()).then_some(TypeKey {
            module: module as u32,
            ty: reference.0,
        });
    }
    let import = artifact
        .modules
        .get(module)?
        .imports
        .get((reference.0 & 0x7fff_ffff) as usize)?;
    if import.kind != 0 {
        return None;
    }
    let target_module = import.target_module.0 as usize;
    let target = artifact.modules.get(target_module)?;
    let name = import.target_name as usize;
    let import_name = artifact
        .modules
        .get(module)?
        .strings
        .get(name)?
        .slice(&artifact.bytes);
    target
        .exports
        .iter()
        .find(|export| {
            export.kind == 0
                && target
                    .strings
                    .get(export.name as usize)
                    .is_some_and(|range| range.slice(&artifact.bytes) == import_name)
        })
        .map(|export| TypeKey {
            module: target_module as u32,
            ty: export.local_symbol,
        })
}

fn resolve_function(
    artifact: &DecodedArtifact,
    module: usize,
    reference: u32,
) -> Option<FunctionKey> {
    if reference == u32::MAX {
        return None;
    }
    if reference & 0x8000_0000 == 0 {
        return artifact
            .modules
            .get(module)?
            .functions
            .get(reference as usize)
            .map(|_| FunctionKey {
                module: module as u32,
                function: reference,
            });
    }
    let import = artifact
        .modules
        .get(module)?
        .imports
        .get((reference & 0x7fff_ffff) as usize)?;
    if import.kind != 1 {
        return None;
    }
    let target_module = import.target_module.0 as usize;
    let target = artifact.modules.get(target_module)?;
    let import_name = artifact
        .modules
        .get(module)?
        .strings
        .get(import.target_name as usize)?
        .slice(&artifact.bytes);
    target
        .exports
        .iter()
        .find(|export| {
            export.kind == 1
                && target
                    .strings
                    .get(export.name as usize)
                    .is_some_and(|range| range.slice(&artifact.bytes) == import_name)
                && crate::verify::modules::signatures_match(
                    artifact,
                    module,
                    import.expected_signature.0,
                    target_module,
                    export.signature.0,
                )
        })
        .and_then(|export| {
            target
                .functions
                .get(export.local_symbol as usize)
                .map(|_| FunctionKey {
                    module: target_module as u32,
                    function: export.local_symbol,
                })
        })
}

fn resolve_field_index(
    artifact: &DecodedArtifact,
    module: usize,
    field_offsets: &[usize],
    reference: u32,
) -> Result<usize, AdmissionError> {
    let (target_module, local_field) = if reference & 0x8000_0000 == 0 {
        (module, reference)
    } else {
        let import = artifact
            .modules
            .get(module)
            .and_then(|module| module.imports.get((reference & 0x7fff_ffff) as usize))
            .filter(|import| import.kind == 2)
            .ok_or(AdmissionError::InvalidEntry)?;
        let target_module = import.target_module.0 as usize;
        let target = artifact
            .modules
            .get(target_module)
            .ok_or(AdmissionError::InvalidEntry)?;
        let import_name = artifact
            .modules
            .get(module)
            .ok_or(AdmissionError::InvalidEntry)?
            .strings
            .get(import.target_name as usize)
            .ok_or(AdmissionError::InvalidEntry)?
            .slice(&artifact.bytes);
        let export = target
            .exports
            .iter()
            .find(|export| {
                export.kind == 2
                    && target
                        .strings
                        .get(export.name as usize)
                        .is_some_and(|range| range.slice(&artifact.bytes) == import_name)
            })
            .ok_or(AdmissionError::InvalidEntry)?;
        (target_module, export.local_symbol)
    };
    let start = *field_offsets
        .get(target_module)
        .ok_or(AdmissionError::InvalidEntry)?;
    let end = *field_offsets
        .get(target_module + 1)
        .ok_or(AdmissionError::InvalidEntry)?;
    start
        .checked_add(local_field as usize)
        .filter(|index| *index < end)
        .ok_or(AdmissionError::InvalidEntry)
}

struct InstructionResolution<'a> {
    fields: &'a [ResolvedField],
    function_offsets: &'a [usize],
    block_offsets: &'a [usize],
    constant_offsets: &'a [usize],
    field_offsets: &'a [usize],
}

struct CapabilityResolution<'a> {
    fields: &'a [ResolvedField],
    field_offsets: &'a [usize],
    functions: &'a [ResolvedFunction],
    capabilities: &'a [Option<ResolvedCapability>],
    string_type: Option<TypeKey>,
    artifact: &'a DecodedArtifact,
    type_offsets: &'a [usize],
    type_layouts: &'a [RuntimeTypeLayout],
    record_layouts:
        &'a std::cell::RefCell<std::collections::HashMap<TypeKey, super::record::RecordLayout>>,
}

fn resolve_instruction(
    artifact: &DecodedArtifact,
    module: usize,
    resolution: &InstructionResolution<'_>,
    instruction: &Instruction,
) -> Result<ResolvedInstruction, AdmissionError> {
    macro_rules! binary {
        ($variant:ident, $form:expr, $dst:expr, $lhs:expr, $rhs:expr) => {
            ResolvedInstruction::$variant {
                form: *$form,
                dst: *$dst,
                lhs: *$lhs,
                rhs: *$rhs,
            }
        };
    }
    let block = |target: u32| {
        resolution.block_offsets[module]
            .checked_add(target as usize)
            .ok_or(AdmissionError::StoragePlanOverflow)
    };
    Ok(match instruction {
        Instruction::InlineConstruct { dst, components } => ResolvedInstruction::InlineConstruct {
            dst: *dst,
            components: components.clone(),
        },
        Instruction::InlineComponent {
            dst,
            src,
            component,
        } => ResolvedInstruction::InlineComponent {
            dst: *dst,
            src: *src,
            component: *component,
        },
        Instruction::Nop => ResolvedInstruction::Nop,
        Instruction::Move { dst, src } => ResolvedInstruction::Move {
            dst: *dst,
            src: *src,
        },
        Instruction::Const { dst, constant } => ResolvedInstruction::Const {
            dst: *dst,
            constant: resolution.constant_offsets[module]
                .checked_add(*constant as usize)
                .ok_or(AdmissionError::StoragePlanOverflow)?,
        },
        Instruction::Null { dst } => ResolvedInstruction::Null { dst: *dst },
        Instruction::MatrixMath {
            operation,
            dst,
            lhs,
            rhs,
        } => ResolvedInstruction::MatrixMath {
            operation: *operation,
            dst: *dst,
            lhs: *lhs,
            rhs: *rhs,
        },
        Instruction::MathUnary {
            form,
            operation,
            dst,
            src,
        } => ResolvedInstruction::MathUnary {
            form: *form,
            operation: *operation,
            dst: *dst,
            src: *src,
        },
        Instruction::MathBinary {
            form,
            operation,
            dst,
            lhs,
            rhs,
        } => ResolvedInstruction::MathBinary {
            form: *form,
            operation: *operation,
            dst: *dst,
            lhs: *lhs,
            rhs: *rhs,
        },
        Instruction::Convert { form, dst, src } => ResolvedInstruction::Convert {
            form: *form,
            dst: *dst,
            src: *src,
        },
        Instruction::Add {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(Add, form, dst, lhs, rhs),
        Instruction::Sub {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(Sub, form, dst, lhs, rhs),
        Instruction::Mul {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(Mul, form, dst, lhs, rhs),
        Instruction::Div {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(Div, form, dst, lhs, rhs),
        Instruction::Rem {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(Rem, form, dst, lhs, rhs),
        Instruction::Neg { form, dst, src } => ResolvedInstruction::Neg {
            form: *form,
            dst: *dst,
            src: *src,
        },
        Instruction::BitAnd {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(BitAnd, form, dst, lhs, rhs),
        Instruction::BitOr {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(BitOr, form, dst, lhs, rhs),
        Instruction::BitXor {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(BitXor, form, dst, lhs, rhs),
        Instruction::ShiftLeft {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(ShiftLeft, form, dst, lhs, rhs),
        Instruction::ShiftRight {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(ShiftRight, form, dst, lhs, rhs),
        Instruction::ShiftUnsigned {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(ShiftUnsigned, form, dst, lhs, rhs),
        Instruction::Equal {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(Equal, form, dst, lhs, rhs),
        Instruction::NotEqual {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(NotEqual, form, dst, lhs, rhs),
        Instruction::Less {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(Less, form, dst, lhs, rhs),
        Instruction::LessEqual {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(LessEqual, form, dst, lhs, rhs),
        Instruction::Greater {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(Greater, form, dst, lhs, rhs),
        Instruction::GreaterEqual {
            form,
            dst,
            lhs,
            rhs,
        } => binary!(GreaterEqual, form, dst, lhs, rhs),
        Instruction::RefEqual { dst, lhs, rhs } => ResolvedInstruction::RefEqual {
            dst: *dst,
            lhs: *lhs,
            rhs: *rhs,
        },
        Instruction::RefNotEqual { dst, lhs, rhs } => ResolvedInstruction::RefNotEqual {
            dst: *dst,
            lhs: *lhs,
            rhs: *rhs,
        },
        Instruction::StringLength { dst, string } => ResolvedInstruction::StringLength {
            dst: *dst,
            string: *string,
        },
        Instruction::StringGet { dst, string, index } => ResolvedInstruction::StringGet {
            dst: *dst,
            string: *string,
            index: *index,
        },
        Instruction::StringEquals { dst, lhs, rhs } => ResolvedInstruction::StringEquals {
            dst: *dst,
            lhs: *lhs,
            rhs: *rhs,
        },
        Instruction::StringCompare { dst, lhs, rhs } => ResolvedInstruction::StringCompare {
            dst: *dst,
            lhs: *lhs,
            rhs: *rhs,
        },
        Instruction::StringHash { dst, string } => ResolvedInstruction::StringHash {
            dst: *dst,
            string: *string,
        },
        Instruction::StringConcat { dst, lhs, rhs } => ResolvedInstruction::StringConcat {
            dst: *dst,
            lhs: *lhs,
            rhs: *rhs,
        },
        Instruction::ValueHash { form, dst, source } => ResolvedInstruction::ValueHash {
            form: *form,
            dst: *dst,
            source: *source,
        },
        Instruction::StringValueOf { form, dst, source } => ResolvedInstruction::StringValueOf {
            form: *form,
            dst: *dst,
            source: *source,
        },
        Instruction::StringSubstring {
            dst,
            string,
            start,
            end,
        } => ResolvedInstruction::StringSubstring {
            dst: *dst,
            string: *string,
            start: *start,
            end: *end,
        },
        Instruction::StringFromCharArray {
            dst,
            array,
            start,
            end,
        } => ResolvedInstruction::StringFromCharArray {
            dst: *dst,
            array: *array,
            start: *start,
            end: *end,
        },
        Instruction::NewObject { dst, type_ref } => ResolvedInstruction::NewObject {
            dst: *dst,
            ty: resolve_type(artifact, module, TypeId(*type_ref))
                .ok_or(AdmissionError::InvalidEntry)?,
        },
        Instruction::NewArray {
            dst,
            type_ref,
            length,
        } => ResolvedInstruction::NewArray {
            dst: *dst,
            ty: resolve_type(artifact, module, TypeId(*type_ref))
                .ok_or(AdmissionError::InvalidEntry)?,
            length: *length,
        },
        Instruction::StaticGet { dst, field_ref } => ResolvedInstruction::StaticGet {
            dst: *dst,
            field: *resolution
                .fields
                .get(resolve_field_index(
                    artifact,
                    module,
                    resolution.field_offsets,
                    *field_ref,
                )?)
                .ok_or(AdmissionError::InvalidEntry)?,
        },
        Instruction::StaticSet { field_ref, value } => ResolvedInstruction::StaticSet {
            field: *resolution
                .fields
                .get(resolve_field_index(
                    artifact,
                    module,
                    resolution.field_offsets,
                    *field_ref,
                )?)
                .ok_or(AdmissionError::InvalidEntry)?,
            value: *value,
        },
        Instruction::FieldGet {
            dst,
            receiver,
            field_ref,
        } => ResolvedInstruction::FieldGet {
            dst: *dst,
            receiver: *receiver,
            field: *resolution
                .fields
                .get(resolve_field_index(
                    artifact,
                    module,
                    resolution.field_offsets,
                    *field_ref,
                )?)
                .ok_or(AdmissionError::InvalidEntry)?,
        },
        Instruction::FieldSet {
            receiver,
            field_ref,
            value,
        } => ResolvedInstruction::FieldSet {
            receiver: *receiver,
            field: *resolution
                .fields
                .get(resolve_field_index(
                    artifact,
                    module,
                    resolution.field_offsets,
                    *field_ref,
                )?)
                .ok_or(AdmissionError::InvalidEntry)?,
            value: *value,
        },
        Instruction::IsType {
            dst,
            value,
            type_ref,
        } => ResolvedInstruction::IsType {
            dst: *dst,
            value: *value,
            ty: resolve_type(artifact, module, TypeId(*type_ref))
                .ok_or(AdmissionError::InvalidEntry)?,
        },
        Instruction::ArrayCopy {
            source,
            destination,
            source_start,
            destination_start,
            length,
        } => ResolvedInstruction::ArrayCopy {
            source: *source,
            destination: *destination,
            source_start: *source_start,
            destination_start: *destination_start,
            length: *length,
        },
        Instruction::ArrayLength { dst, array } => ResolvedInstruction::ArrayLength {
            dst: *dst,
            array: *array,
        },
        Instruction::ArrayLoad { dst, array, index } => ResolvedInstruction::ArrayLoad {
            dst: *dst,
            array: *array,
            index: *index,
        },
        Instruction::ArrayStore {
            array,
            index,
            value,
        } => ResolvedInstruction::ArrayStore {
            array: *array,
            index: *index,
            value: *value,
        },
        Instruction::CheckedCast {
            dst,
            value,
            type_ref,
        } => ResolvedInstruction::CheckedCast {
            dst: *dst,
            value: *value,
            ty: resolve_type(artifact, module, TypeId(*type_ref))
                .ok_or(AdmissionError::InvalidEntry)?,
        },
        Instruction::CallDirect {
            dst,
            function_ref,
            args,
        } => {
            let key = resolve_function(artifact, module, *function_ref)
                .ok_or(AdmissionError::InvalidEntry)?;
            let target = resolution.function_offsets[key.module as usize]
                .checked_add(key.function as usize)
                .ok_or(AdmissionError::StoragePlanOverflow)?;
            ResolvedInstruction::CallDirect {
                dst: *dst,
                target,
                args: args.clone(),
            }
        }
        Instruction::CallVirtual {
            dst,
            function_ref,
            args,
        } => {
            let key = resolve_function(artifact, module, *function_ref)
                .ok_or(AdmissionError::InvalidEntry)?;
            let declaration = resolution.function_offsets[key.module as usize]
                .checked_add(key.function as usize)
                .ok_or(AdmissionError::StoragePlanOverflow)?;
            ResolvedInstruction::CallVirtual {
                dst: *dst,
                declaration,
                args: args.clone(),
            }
        }
        Instruction::CallInterface {
            dst,
            function_ref,
            args,
        } => {
            let key = resolve_function(artifact, module, *function_ref)
                .ok_or(AdmissionError::InvalidEntry)?;
            let declaration = resolution.function_offsets[key.module as usize]
                .checked_add(key.function as usize)
                .ok_or(AdmissionError::StoragePlanOverflow)?;
            ResolvedInstruction::CallInterface {
                dst: *dst,
                declaration,
                args: args.clone(),
            }
        }
        Instruction::CallSuspend {
            dst,
            function_ref,
            args,
            resume_block,
        } => {
            let key = resolve_function(artifact, module, *function_ref)
                .ok_or(AdmissionError::InvalidEntry)?;
            let target = resolution.function_offsets[key.module as usize]
                .checked_add(key.function as usize)
                .ok_or(AdmissionError::StoragePlanOverflow)?;
            ResolvedInstruction::CallSuspend {
                dst: *dst,
                target,
                args: args.clone(),
                resume_block: block(*resume_block)?,
            }
        }
        Instruction::CoroutineSpawn {
            dst,
            function_ref,
            args,
        } => {
            let key = resolve_function(artifact, module, *function_ref)
                .ok_or(AdmissionError::InvalidEntry)?;
            let target = resolution.function_offsets[key.module as usize]
                .checked_add(key.function as usize)
                .ok_or(AdmissionError::StoragePlanOverflow)?;
            ResolvedInstruction::TaskSpawn {
                dst: *dst,
                target,
                args: args.clone(),
            }
        }
        Instruction::CoroutineJoin {
            dst,
            coroutine,
            resume_block,
        } => {
            if *dst != u16::MAX {
                return Err(AdmissionError::InvalidEntry);
            }
            ResolvedInstruction::TaskJoin {
                task: *coroutine,
                resume_block: block(*resume_block)?,
            }
        }
        Instruction::ChannelCreate { dst, capacity } => ResolvedInstruction::ChannelCreate {
            dst: *dst,
            capacity: *capacity,
        },
        Instruction::ChannelSend {
            channel,
            value,
            resume_block,
        } => ResolvedInstruction::ChannelSend {
            channel: *channel,
            value: *value,
            resume_block: block(*resume_block)?,
        },
        Instruction::ChannelReceive {
            dst,
            channel,
            resume_block,
        } => ResolvedInstruction::ChannelReceive {
            dst: *dst,
            channel: *channel,
            resume_block: block(*resume_block)?,
        },
        Instruction::CapabilityCallSync {
            dst,
            capability,
            operation,
            args,
        } => ResolvedInstruction::CapabilityCallSync {
            dst: *dst,
            capability: *capability,
            operation: *operation,
            args: args.clone(),
        },
        Instruction::CapabilityCallAsync {
            dst,
            capability,
            operation,
            args,
            resume_block,
        } => ResolvedInstruction::CapabilityCallAsync {
            dst: *dst,
            capability: *capability,
            operation: *operation,
            args: args.clone(),
            resume_block: block(*resume_block)?,
        },
        Instruction::Jump { target } => ResolvedInstruction::Jump {
            target: block(*target)?,
        },
        Instruction::Branch {
            condition,
            true_block,
            false_block,
        } => ResolvedInstruction::Branch {
            condition: *condition,
            true_block: block(*true_block)?,
            false_block: block(*false_block)?,
        },
        Instruction::SwitchI32 {
            key,
            default_block,
            cases,
        } => {
            let mut resolved = reserved(cases.len())?;
            for SwitchCase { value, target } in cases.iter() {
                resolved.push(ResolvedSwitchCase {
                    value: *value,
                    target: block(*target)?,
                });
            }
            ResolvedInstruction::SwitchI32 {
                key: *key,
                default_block: block(*default_block)?,
                cases: resolved.into_boxed_slice(),
            }
        }
        Instruction::Return { value } => ResolvedInstruction::Return { value: *value },
        Instruction::Throw { exception } => ResolvedInstruction::Throw {
            exception: *exception,
        },
        Instruction::Unreachable => ResolvedInstruction::Unreachable,
        _ => return Err(AdmissionError::InvalidEntry),
    })
}

fn validate_capability_call(
    resolution: &CapabilityResolution<'_>,
    function: usize,
    destination: u16,
    capability: u32,
    operation: u32,
    arguments: &[u16],
    asynchronous: bool,
) -> Result<(), AdmissionError> {
    let resolved_capability = resolution
        .capabilities
        .get(capability as usize)
        .and_then(Option::as_ref)
        .ok_or(AdmissionError::MissingCapability {
            index: u8::try_from(capability).unwrap_or(u8::MAX),
        })?;
    let schema = resolved_capability
        .operations
        .get(operation as usize)
        .ok_or(AdmissionError::CapabilityOperationCount {
            capability,
            required: operation.saturating_add(1),
            available: u32::try_from(resolved_capability.operations.len()).unwrap_or(u32::MAX),
        })?;
    let resolved_function = resolution
        .functions
        .get(function)
        .ok_or(AdmissionError::InvalidEntry)?;
    let arguments_match = arguments.len() == schema.arguments.len()
        && arguments
            .iter()
            .zip(schema.arguments.iter())
            .all(|(register, expected)| {
                resolved_function
                    .registers
                    .get(*register as usize)
                    .is_some_and(|actual| host_type_matches(*actual, *expected, resolution))
            });
    let result_matches = match schema.result {
        HostValueType::Unit => destination == u16::MAX,
        HostValueType::Record => {
            let actual = resolved_function.registers.get(destination as usize);
            match (actual, schema.result_record.as_ref()) {
                (Some(actual), Some(record))
                    if (actual.kind == 7
                        || actual.kind == 8 && resolution.artifact.header.runtime_minor >= 20)
                        && !actual.nullable
                        && resolution.artifact.header.runtime_minor >= 13 =>
                {
                    actual
                        .nominal
                        .and_then(|ty| {
                            let layout = super::record::admit_record(
                                resolution.artifact,
                                ty,
                                record,
                                resolution.fields,
                                resolution.field_offsets,
                                resolution.string_type,
                            )?;
                            fn physical(
                                layout: &super::record::RecordLayout,
                                resolution: &CapabilityResolution<'_>,
                            ) -> Option<()> {
                                let index =
                                    checked_global_index(resolution.type_offsets, layout.ty)?;
                                if layout.inline {
                                    return Some(());
                                }
                                let RuntimeTypeLayout::Object(object) =
                                    resolution.type_layouts.get(index)?
                                else {
                                    return None;
                                };
                                if object.fields.len() != layout.fields.len() {
                                    return None;
                                }
                                for field in &layout.fields {
                                    if let Some(child) = &field.record {
                                        physical(child, resolution)?;
                                    }
                                }
                                Some(())
                            }
                            physical(&layout, resolution)?;
                            resolution.record_layouts.borrow_mut().insert(ty, layout);
                            Some(())
                        })
                        .is_some()
                }
                _ => false,
            }
        }
        expected => {
            destination != u16::MAX
                && resolved_function
                    .registers
                    .get(destination as usize)
                    .is_some_and(|actual| host_type_matches(*actual, expected, resolution))
        }
    };
    if schema.asynchronous != asynchronous || !arguments_match || !result_matches {
        return Err(AdmissionError::CapabilitySchema {
            capability,
            operation,
        });
    }
    Ok(())
}

fn host_type_matches(
    actual: ResolvedValueType,
    expected: HostValueType,
    resolution: &CapabilityResolution<'_>,
) -> bool {
    match expected {
        HostValueType::Unit | HostValueType::Record => false,
        HostValueType::I32 => actual.kind == 1,
        HostValueType::I64 => actual.kind == 2,
        HostValueType::F32 => actual.kind == 3,
        HostValueType::F64 => actual.kind == 4,
        HostValueType::Bool => actual.kind == 5,
        HostValueType::Char => actual.kind == 6,
        HostValueType::String => {
            actual.kind == 7 && !actual.nullable && actual.nominal == resolution.string_type
        }
        HostValueType::ByteArray => {
            actual.kind == 7
                && !actual.nullable
                && actual
                    .nominal
                    .and_then(|ty| global_index(resolution.type_offsets, ty).ok())
                    .and_then(|index| resolution.type_layouts.get(index))
                    .is_some_and(|layout| {
                        matches!(
                            layout,
                            RuntimeTypeLayout::Array {
                                element: ValueWidth::I8
                            }
                        )
                    })
        }
        HostValueType::CharArrayRange { .. } => {
            actual.kind == 7
                && !actual.nullable
                && actual
                    .nominal
                    .and_then(|ty| global_index(resolution.type_offsets, ty).ok())
                    .and_then(|index| resolution.type_layouts.get(index))
                    .is_some_and(|layout| {
                        matches!(
                            layout,
                            RuntimeTypeLayout::Array {
                                element: ValueWidth::Char
                            }
                        )
                    })
        }
    }
}

// Entries are emitted in global type order, then declaration order. Index the
// immutable table once so calls search only methods applicable to their receiver.
fn lookup_dispatch(
    entries: &[DispatchEntry],
    offsets: &[usize],
    actual_type: usize,
    declaration: usize,
) -> Option<usize> {
    let start = *offsets.get(actual_type)?;
    let end = *offsets.get(actual_type + 1)?;
    let entries = entries.get(start..end)?;
    let index = entries
        .binary_search_by_key(&declaration, |entry| entry.declaration)
        .ok()?;
    Some(entries[index].implementation)
}

fn resolve_dispatch_offsets(
    entries: &[DispatchEntry],
    type_count: usize,
) -> Result<Box<[usize]>, AdmissionError> {
    let capacity = type_count
        .checked_add(1)
        .ok_or(AdmissionError::StoragePlanOverflow)?;
    let mut offsets = reserved(capacity)?;
    let mut cursor = 0;
    for actual_type in 0..type_count {
        offsets.push(cursor);
        while entries
            .get(cursor)
            .is_some_and(|entry| entry.actual_type == actual_type)
        {
            cursor += 1;
        }
    }
    if cursor != entries.len() {
        return Err(AdmissionError::InvalidEntry);
    }
    offsets.push(cursor);
    Ok(offsets.into_boxed_slice())
}

fn resolve_dispatch_entries(
    artifact: &DecodedArtifact,
    function_offsets: &[usize],
    type_offsets: &[usize],
    assignable_types: &[Box<[TypeKey]>],
    functions: &[ResolvedFunction],
) -> Result<Box<[DispatchEntry]>, AdmissionError> {
    let mut declarations = reserved(functions.len())?;
    for (declaration, resolved) in functions.iter().enumerate() {
        let module = &artifact.modules[resolved.key.module as usize];
        let function = &module.functions[resolved.key.function as usize];
        let owner = resolve_type(artifact, resolved.key.module as usize, function.owner);
        let interface_owner = owner.is_some_and(|owner| {
            matches!(
                artifact.modules[owner.module as usize].types[owner.ty as usize],
                NominalType::Interface { .. }
            )
        });
        if function.flags & (1 << 2) != 0 || interface_owner {
            declarations.push((declaration, owner.ok_or(AdmissionError::InvalidEntry)?));
        }
    }

    let capacity = type_offsets
        .last()
        .copied()
        .ok_or(AdmissionError::InvalidEntry)?
        .checked_mul(declarations.len())
        .ok_or(AdmissionError::StoragePlanOverflow)?;
    let mut entries = reserved(capacity)?;
    for (module_id, module) in artifact.modules.iter().enumerate() {
        for (local_type, nominal) in module.types.iter().enumerate() {
            let flags = match nominal {
                NominalType::Class { flags, .. } => *flags,
                NominalType::Array { .. } => 0,
                _ => continue,
            };
            let actual = TypeKey {
                module: checked_u32(module_id)?,
                ty: checked_u32(local_type)?,
            };
            let actual_type = global_index(type_offsets, actual)?;
            for &(declaration, owner) in &declarations {
                if !assignable_types[actual_type].contains(&owner) {
                    continue;
                }
                if let Some(implementation) = find_method_implementation(
                    artifact,
                    function_offsets,
                    type_offsets,
                    assignable_types,
                    functions,
                    actual,
                    declaration,
                )? {
                    entries.push(DispatchEntry {
                        actual_type,
                        declaration,
                        implementation,
                    });
                } else if flags & 1 == 0 {
                    return Err(AdmissionError::InvalidEntry);
                }
            }
        }
    }
    Ok(entries.into_boxed_slice())
}

fn find_method_implementation(
    artifact: &DecodedArtifact,
    function_offsets: &[usize],
    type_offsets: &[usize],
    assignable_types: &[Box<[TypeKey]>],
    functions: &[ResolvedFunction],
    actual: TypeKey,
    declaration: usize,
) -> Result<Option<usize>, AdmissionError> {
    let mut current = Some(actual);
    while let Some(owner) = current {
        let module = &artifact.modules[owner.module as usize];
        if let NominalType::Array { super_type, .. } = &module.types[owner.ty as usize] {
            current = super_type.and_then(|ty| resolve_type(artifact, owner.module as usize, ty));
            continue;
        }
        let NominalType::Class {
            super_type,
            method_start,
            method_count,
            ..
        } = &module.types[owner.ty as usize]
        else {
            return Err(AdmissionError::InvalidEntry);
        };
        let end = method_start
            .checked_add(*method_count)
            .ok_or(AdmissionError::StoragePlanOverflow)?;
        for local_method in *method_start..end {
            let candidate = function_offsets[owner.module as usize]
                .checked_add(local_method as usize)
                .ok_or(AdmissionError::StoragePlanOverflow)?;
            let decoded = module
                .functions
                .get(local_method as usize)
                .ok_or(AdmissionError::InvalidEntry)?;
            if same_method_shape(
                artifact,
                functions,
                type_offsets,
                assignable_types,
                declaration,
                candidate,
            )? {
                return Ok((decoded.flags & (1 << 3) == 0).then_some(candidate));
            }
        }
        current = resolve_type(artifact, owner.module as usize, *super_type);
    }

    let actual_type = global_index(type_offsets, actual)?;
    let mut candidates = reserved(functions.len())?;
    for &owner in &*assignable_types[actual_type] {
        let module = &artifact.modules[owner.module as usize];
        let NominalType::Interface {
            method_start,
            method_count,
            ..
        } = &module.types[owner.ty as usize]
        else {
            continue;
        };
        let end = method_start
            .checked_add(*method_count)
            .ok_or(AdmissionError::StoragePlanOverflow)?;
        for local_method in *method_start..end {
            let candidate = function_offsets[owner.module as usize]
                .checked_add(local_method as usize)
                .ok_or(AdmissionError::StoragePlanOverflow)?;
            if same_method_shape(
                artifact,
                functions,
                type_offsets,
                assignable_types,
                declaration,
                candidate,
            )? {
                candidates.push((owner, candidate));
            }
        }
    }

    let selected = most_specific_interface_method(&candidates, type_offsets, assignable_types)?;
    Ok(selected.filter(|&candidate| {
        let key = functions[candidate].key;
        artifact.modules[key.module as usize].functions[key.function as usize].flags & (1 << 3) == 0
    }))
}

fn most_specific_interface_method(
    candidates: &[(TypeKey, usize)],
    type_offsets: &[usize],
    assignable_types: &[Box<[TypeKey]>],
) -> Result<Option<usize>, AdmissionError> {
    let mut selected = None;
    for &(owner, candidate) in candidates {
        let mut shadowed = false;
        for &(other, _) in candidates {
            if other != owner
                && assignable_types[global_index(type_offsets, other)?].contains(&owner)
            {
                shadowed = true;
                break;
            }
        }
        if shadowed {
            continue;
        }
        if selected.is_some() {
            return Ok(None);
        }
        selected = Some(candidate);
    }
    Ok(selected)
}

fn same_method_shape(
    artifact: &DecodedArtifact,
    functions: &[ResolvedFunction],
    type_offsets: &[usize],
    assignable_types: &[Box<[TypeKey]>],
    declaration: usize,
    candidate: usize,
) -> Result<bool, AdmissionError> {
    let declaration = functions
        .get(declaration)
        .ok_or(AdmissionError::InvalidEntry)?;
    let candidate = functions
        .get(candidate)
        .ok_or(AdmissionError::InvalidEntry)?;
    let declaration_module = &artifact.modules[declaration.key.module as usize];
    let candidate_module = &artifact.modules[candidate.key.module as usize];
    let declaration_record = &declaration_module.functions[declaration.key.function as usize];
    let candidate_record = &candidate_module.functions[candidate.key.function as usize];
    let declaration_name =
        declaration_module.strings[declaration_record.name as usize].slice(&artifact.bytes);
    let candidate_name =
        candidate_module.strings[candidate_record.name as usize].slice(&artifact.bytes);
    if declaration_name != candidate_name
        || !covariant_result(
            declaration.result,
            candidate.result,
            type_offsets,
            assignable_types,
        )?
        || declaration.parameter_count == 0
        || candidate.parameter_count != declaration.parameter_count
    {
        return Ok(false);
    }
    Ok(declaration.registers[1..declaration.parameter_count]
        == candidate.registers[1..candidate.parameter_count])
}

fn covariant_result(
    declaration: ResolvedValueType,
    candidate: ResolvedValueType,
    type_offsets: &[usize],
    assignable_types: &[Box<[TypeKey]>],
) -> Result<bool, AdmissionError> {
    if declaration == candidate {
        return Ok(true);
    }
    if declaration.kind != 7 || candidate.kind != 7 || (candidate.nullable && !declaration.nullable)
    {
        return Ok(false);
    }
    let (Some(expected), Some(actual)) = (declaration.nominal, candidate.nominal) else {
        return Ok(false);
    };
    Ok(assignable_types
        .get(global_index(type_offsets, actual)?)
        .ok_or(AdmissionError::InvalidEntry)?
        .contains(&expected))
}

fn type_exists(artifact: &DecodedArtifact, key: TypeKey) -> bool {
    artifact
        .modules
        .get(key.module as usize)
        .and_then(|module| module.types.get(key.ty as usize))
        .is_some()
}

fn assignable_types(
    artifact: &DecodedArtifact,
    actual: TypeKey,
) -> Result<Box<[TypeKey]>, AdmissionError> {
    let mut result = reserved(
        artifact
            .modules
            .iter()
            .map(|module| module.types.len())
            .sum(),
    )?;
    let mut pending = reserved(result.capacity().max(1))?;
    pending.push(actual);
    while let Some(current) = pending.pop() {
        if result.contains(&current) {
            continue;
        }
        result.push(current);
        match &artifact.modules[current.module as usize].types[current.ty as usize] {
            NominalType::Class {
                super_type,
                interfaces,
                ..
            }
            | NominalType::Interface {
                super_type,
                interfaces,
                ..
            } => {
                if let Some(parent) = resolve_type(artifact, current.module as usize, *super_type) {
                    if !result.contains(&parent) && !pending.contains(&parent) {
                        pending.push(parent);
                    }
                }
                for interface in interfaces {
                    let interface = resolve_type(artifact, current.module as usize, *interface)
                        .ok_or(AdmissionError::InvalidEntry)?;
                    if !result.contains(&interface) && !pending.contains(&interface) {
                        pending.push(interface);
                    }
                }
            }
            NominalType::Array { super_type, .. } => {
                if let Some(parent) = super_type
                    .and_then(|parent| resolve_type(artifact, current.module as usize, parent))
                {
                    if !result.contains(&parent) && !pending.contains(&parent) {
                        pending.push(parent);
                    }
                }
            }
            NominalType::Function { .. } | NominalType::InlineValue { .. } => {}
        }
    }
    Ok(result.into_boxed_slice())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::{error::AdmissionError, fixtures, FunctionKey};

    #[test]
    fn allocation_layouts_share_header_width_without_sharing_heap_packing() {
        let artifact = fixtures::object_allocation_artifact(2);
        let mut small = fixtures::profile();
        small.heap_bytes = 512;
        let first = ExecutionImage::admit(artifact.clone(), small).unwrap();
        let mut larger = fixtures::profile();
        larger.heap_bytes = 1024;
        let second = ExecutionImage::admit(artifact, larger).unwrap();
        assert!(Arc::ptr_eq(
            &first.admission.type_layouts,
            &second.admission.type_layouts
        ));
        assert_ne!(
            first.storage_plan().header_format,
            second.storage_plan().header_format
        );
        for image in [first, second] {
            let mut machine = Machine::new(image).unwrap();
            machine.start(&[]).unwrap();
            assert!(matches!(
                machine.run_slice(64, 0).unwrap(),
                super::super::error::Outcome::Halted(Some(RuntimeValue::Reference(_)))
            ));
            assert_eq!(16, machine.resource_snapshot().heap_used_bytes);
        }
    }

    #[test]
    fn allocation_layouts_separate_header_widths_and_preserve_field_execution() {
        let artifact = fixtures::field_roundtrip_artifact();
        let mut compact = ExecutionImage::admit(artifact.clone(), fixtures::profile()).unwrap();
        let mut large = fixtures::profile();
        large.heap_bytes = 1 << 31;
        let mut legacy = ExecutionImage::admit(artifact, large).unwrap();
        assert!(!Arc::ptr_eq(
            &compact.admission.type_layouts,
            &legacy.admission.type_layouts
        ));
        for image in [&mut compact, &mut legacy] {
            let expected = derive_type_layouts(
                image.admission.artifact.decoded(),
                &image.program.type_offsets,
                &image.program.field_offsets,
                image.storage_plan().header_format,
            )
            .unwrap();
            assert_eq!(&*expected, &*image.admission.type_layouts);
            // Exercise legacy execution without allocating the 2 GiB admission profile.
            let admission = Arc::get_mut(&mut image.admission).unwrap();
            admission.storage_plan = admission.storage_plan.with_heap_arena_bytes(1024);
            let mut machine = Machine::new(image.clone()).unwrap();
            machine.start(&[]).unwrap();
            assert_eq!(
                super::super::error::Outcome::Halted(Some(RuntimeValue::I32(42))),
                machine.run_slice(64, 0).unwrap()
            );
        }
    }

    #[test]
    fn allocation_layouts_do_not_alias_distinct_programs_with_the_same_type_keys() {
        let first = ExecutionImage::admit(
            fixtures::object_allocation_artifact(37),
            fixtures::profile(),
        )
        .unwrap();
        let second = ExecutionImage::admit(
            fixtures::object_allocation_artifact(38),
            fixtures::profile(),
        )
        .unwrap();
        assert!(!Arc::ptr_eq(&first.program, &second.program));
        assert!(!Arc::ptr_eq(
            &first.admission.type_layouts,
            &second.admission.type_layouts
        ));
        let key = TypeKey { module: 0, ty: 1 };
        let Some(RuntimeTypeLayout::Object(first)) = first.type_layout(key) else {
            panic!("object")
        };
        let Some(RuntimeTypeLayout::Object(second)) = second.type_layout(key) else {
            panic!("object")
        };
        assert_eq!(148, first.payload_bytes);
        assert_eq!(152, second.payload_bytes);
    }

    #[test]
    fn shared_program_keeps_heap_layout_and_limits_per_admission() {
        let artifact = fixtures::field_roundtrip_artifact();
        let first = ExecutionImage::admit(artifact.clone(), fixtures::profile()).unwrap();
        let mut large = fixtures::profile();
        large.heap_bytes = 1 << 31;
        large.maximum_slice_budget -= 1;
        let second = ExecutionImage::admit(artifact.clone(), large).unwrap();
        assert!(Arc::ptr_eq(&first.program, &second.program));
        assert!(!Arc::ptr_eq(&first.admission, &second.admission));
        assert!(std::ptr::eq(first.functions(), second.functions()));
        assert!(std::ptr::eq(first.fields(), second.fields()));
        assert_eq!(8, first.storage_plan().header_format.bytes());
        assert_eq!(12, second.storage_plan().header_format.bytes());
        assert_eq!(1 << 20, first.storage_plan().heap_arena_bytes);
        assert_eq!(1 << 31, second.storage_plan().heap_arena_bytes);
        assert_ne!(first.maximum_slice_budget(), second.maximum_slice_budget());
        for rejected in fixtures::profiles_below_each_manifest_limit() {
            assert!(ExecutionImage::admit(artifact.clone(), rejected).is_err());
        }
    }

    #[test]
    fn concurrent_admission_publishes_one_program_and_releases_last_owner() {
        let artifact = fixtures::scalar_hash_artifact(1, crate::artifact::Constant::I32(0x80501));
        let barrier = std::sync::Barrier::new(8);
        let images = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    let artifact = artifact.clone();
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        ExecutionImage::admit(artifact, fixtures::profile()).unwrap()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        let weak = Arc::downgrade(&images[0].program);
        let weak_layouts = Arc::downgrade(&images[0].admission.type_layouts);
        for image in &images {
            assert!(Arc::ptr_eq(&images[0].program, &image.program));
            assert!(Arc::ptr_eq(
                &images[0].admission.type_layouts,
                &image.admission.type_layouts
            ));
        }
        drop(artifact);
        assert!(weak.upgrade().is_some());
        drop(images);
        assert!(weak.upgrade().is_none());
        assert!(weak_layouts.upgrade().is_none());
    }

    #[cfg(feature = "execution-prototype")]
    #[test]
    fn typed_code_is_shared_by_program_and_mode() {
        use super::super::prototype::ExecutionMode;
        let artifact = fixtures::scalar_hash_artifact(1, crate::artifact::Constant::I32(0x80502));
        let first = ExecutionImage::admit(artifact.clone(), fixtures::profile()).unwrap();
        let second = ExecutionImage::admit(artifact.clone(), fixtures::profile()).unwrap();
        let mut weak = Vec::new();
        for mode in [
            ExecutionMode::Packed,
            ExecutionMode::Slots,
            ExecutionMode::PackedBatch,
            ExecutionMode::PackedSimd,
            ExecutionMode::Offsets,
        ] {
            let a = first.prepare_execution(mode).unwrap();
            let b = second.prepare_execution(mode).unwrap();
            assert!(Arc::ptr_eq(&a, &b));
            weak.push(Arc::downgrade(&a));
        }
        drop(artifact);
        drop(first);
        drop(second);
        assert!(weak.iter().all(|entry| entry.upgrade().is_none()));
    }

    #[test]
    fn method_results_allow_only_assignable_reference_covariance() {
        let base = TypeKey { module: 0, ty: 0 };
        let child = TypeKey { module: 0, ty: 1 };
        let foreign = TypeKey { module: 1, ty: 0 };
        let offsets = [0, 2, 3];
        let types: Vec<Box<[TypeKey]>> = vec![
            vec![base].into(),
            vec![child, base].into(),
            vec![foreign].into(),
        ];
        let reference = |nominal, nullable| ResolvedValueType {
            kind: 7,
            nullable,
            nominal: Some(nominal),
        };
        let accepts =
            |expected, actual| covariant_result(expected, actual, &offsets, &types).unwrap();
        assert!(accepts(reference(base, false), reference(child, false)));
        assert!(accepts(reference(base, true), reference(child, false)));
        assert!(accepts(reference(base, true), reference(child, true)));
        assert!(!accepts(reference(base, false), reference(child, true)));
        assert!(!accepts(reference(child, false), reference(base, false)));
        assert!(!accepts(reference(base, false), reference(foreign, false)));
        let scalar = |kind| ResolvedValueType {
            kind,
            nullable: false,
            nominal: None,
        };
        assert!(accepts(scalar(1), scalar(1)));
        assert!(!accepts(scalar(1), scalar(2)));
        assert!(!accepts(reference(base, false), scalar(1)));
    }

    #[test]
    fn global_type_ids_preserve_module_identity_across_empty_modules() {
        let offsets = [0, 0, 2, 2, 3, 3];
        let keys = resolve_type_keys(&offsets).unwrap();
        assert_eq!(
            &*keys,
            &[
                TypeKey { module: 1, ty: 0 },
                TypeKey { module: 1, ty: 1 },
                TypeKey { module: 3, ty: 0 },
            ]
        );
        for (index, key) in keys.iter().enumerate() {
            assert_eq!(Some(index), checked_global_index(&offsets, *key));
        }
        assert_eq!(None, keys.get(3));
        assert!(resolve_type_keys(&[0, 0, 0]).unwrap().is_empty());
        assert!(matches!(
            resolve_type_keys(&[1, 2]),
            Err(AdmissionError::InvalidEntry)
        ));
        assert!(matches!(
            resolve_type_keys(&[0, 2, 1]),
            Err(AdmissionError::InvalidEntry)
        ));
    }

    #[test]
    fn admitted_type_ids_round_trip_and_reject_unknown_ids() {
        let image = ExecutionImage::admit(
            fixtures::reference_array_roundtrip_artifact(),
            fixtures::profile(),
        )
        .unwrap();
        for id in 0..image.admission.type_layouts.len() {
            assert_eq!(Some(id), image.type_index(image.type_key(id).unwrap()));
        }
        assert_eq!(None, image.type_key(image.admission.type_layouts.len()));
        assert_eq!(None, image.type_key(usize::MAX));
    }

    #[test]
    fn dispatch_lookup_matches_all_admitted_methods_and_rejects_missing_targets() {
        let image =
            ExecutionImage::admit(fixtures::dynamic_dispatch_artifact(), fixtures::profile())
                .unwrap();
        assert!(!image.program.dispatch_entries.is_empty());
        for actual_type in 0..image.type_count() {
            let key = image.type_key(actual_type).unwrap();
            for declaration in 0..image.functions().len() {
                let expected = image
                    .program
                    .dispatch_entries
                    .iter()
                    .find(|entry| {
                        entry.actual_type == actual_type && entry.declaration == declaration
                    })
                    .map(|entry| entry.implementation);
                assert_eq!(expected, image.dispatch_target(key, declaration));
            }
            assert_eq!(None, image.dispatch_target(key, usize::MAX));
        }
        assert_eq!(
            None,
            image.dispatch_target(
                TypeKey {
                    module: u32::MAX,
                    ty: 0
                },
                0
            )
        );
        assert_eq!(
            None,
            image.dispatch_target(
                TypeKey {
                    module: 0,
                    ty: u32::MAX
                },
                0
            )
        );
    }

    #[test]
    fn dispatch_ranges_preserve_empty_types_and_table_boundaries() {
        let entries = [
            DispatchEntry {
                actual_type: 1,
                declaration: 4,
                implementation: 7,
            },
            DispatchEntry {
                actual_type: 1,
                declaration: 9,
                implementation: 8,
            },
            DispatchEntry {
                actual_type: 3,
                declaration: 4,
                implementation: 10,
            },
        ];
        assert_eq!(
            &*resolve_dispatch_offsets(&entries, 5).unwrap(),
            &[0, 0, 2, 2, 3, 3]
        );
        assert_eq!(&*resolve_dispatch_offsets(&[], 0).unwrap(), &[0]);
        assert_eq!(&*resolve_dispatch_offsets(&[], 2).unwrap(), &[0, 0, 0]);
        assert!(matches!(
            resolve_dispatch_offsets(&entries, 3),
            Err(AdmissionError::InvalidEntry)
        ));
        assert!(matches!(
            resolve_dispatch_offsets(&entries, usize::MAX),
            Err(AdmissionError::StoragePlanOverflow)
        ));
    }

    #[test]
    fn interface_defaults_choose_most_specific_or_reject_conflicts() {
        let root = TypeKey { module: 0, ty: 0 };
        let branch = TypeKey { module: 0, ty: 1 };
        let unrelated = TypeKey { module: 0, ty: 2 };
        let assignable: [Box<[TypeKey]>; 3] = [
            vec![root].into_boxed_slice(),
            vec![branch, root].into_boxed_slice(),
            vec![unrelated].into_boxed_slice(),
        ];
        let offsets = [0, 3];

        assert_eq!(
            Some(11),
            most_specific_interface_method(&[(root, 10), (branch, 11)], &offsets, &assignable)
                .unwrap()
        );
        assert_eq!(
            None,
            most_specific_interface_method(&[(root, 10), (unrelated, 12)], &offsets, &assignable)
                .unwrap()
        );
        assert_eq!(
            None,
            most_specific_interface_method(&[(root, 10), (root, 11)], &offsets, &assignable)
                .unwrap()
        );
    }

    #[test]
    fn portable_frame_charge_uses_physical_shapes() {
        let i32_value = crate::artifact::scalar_values(vec![ValueType {
            kind: 1,
            flags: 0,
            nominal_type: TypeId(u32::MAX),
        }]);
        let i64_value = crate::artifact::scalar_values(vec![ValueType {
            kind: 2,
            flags: 0,
            nominal_type: TypeId(u32::MAX),
        }]);
        assert_eq!(8, frame_charge(&i32_value).unwrap());
        assert_eq!(8, frame_charge(&i64_value).unwrap());
        let mixed = crate::artifact::scalar_values(vec![
            ValueType {
                kind: 1,
                flags: 0,
                nominal_type: TypeId(u32::MAX),
            },
            ValueType {
                kind: 2,
                flags: 0,
                nominal_type: TypeId(u32::MAX),
            },
        ]);
        assert_eq!(16, frame_charge(&mixed).unwrap());
    }

    #[test]
    fn admission_resolves_entry_and_exception_handlers() {
        let artifact = fixtures::scalar_artifact();
        let image = ExecutionImage::admit(artifact, fixtures::profile()).unwrap();
        assert_eq!(
            image.entry(),
            FunctionKey {
                module: 0,
                function: 0
            }
        );
        assert!(image
            .functions()
            .iter()
            .all(|function| function.register_count <= image.registers_per_frame()));

        let artifact = fixtures::artifact_with_new_object();
        let image = ExecutionImage::admit(artifact, fixtures::profile()).unwrap();
        assert_eq!(1, image.functions()[0].handlers.len());
    }

    #[test]
    fn admission_is_atomic_across_profile_limits_and_identities() {
        for profile in fixtures::profiles_below_each_manifest_limit() {
            assert!(ExecutionImage::admit(fixtures::scalar_artifact(), profile).is_err());
        }
        let mut profile = fixtures::profile();
        profile.frame_storage_bytes = 7;
        assert!(
            ExecutionImage::admit(fixtures::scalar_cases().remove(0).artifact, profile).is_err()
        );
    }

    #[test]
    fn admission_installs_compact_frame_and_safepoint_layouts() {
        let mut decoded = crate::decode::records::decode_artifact(
            Arc::from(crate::test_support::minimal_vector()),
            &crate::ArtifactLimits::default(),
        )
        .unwrap();
        decoded.manifest.required_stack_bytes = 80;
        let primitive = |kind| crate::artifact::ValueType {
            kind,
            flags: 0,
            nominal_type: crate::artifact::TypeId(u32::MAX),
        };
        decoded.modules[0].functions[0].register_count = 3;
        decoded.modules[0].functions[0].values = vec![
            crate::artifact::FunctionValue {
                semantic_type: primitive(1),
                components: vec![crate::artifact::PhysicalAtom::I32],
            },
            crate::artifact::FunctionValue {
                semantic_type: primitive(2),
                components: vec![crate::artifact::PhysicalAtom::I64],
            },
            crate::artifact::FunctionValue {
                semantic_type: primitive(1),
                components: vec![crate::artifact::PhysicalAtom::Ref32],
            },
        ];
        decoded.modules[0].safepoint_roots[0].references = vec![crate::artifact::ValueComponent {
            value: 2,
            component: 0,
        }];
        let image = ExecutionImage::admit(
            crate::artifact::VerifiedArtifact::new_unshared(decoded),
            fixtures::profile(),
        )
        .unwrap();
        let function = &image.functions()[image.entry_index()];

        assert_eq!(function.frame_layout.byte_len, 24);
        assert_eq!(function.frame_layout.alignment, 8);
        assert_eq!(function.frame_layout.values[0].components[0].offset, 0);
        assert_eq!(function.frame_layout.values[1].components[0].offset, 8);
        assert_eq!(function.frame_layout.values[2].components[0].offset, 16);
        assert_eq!(
            &*image
                .safepoint_map(image.entry_index(), function.first_block, 0)
                .unwrap()
                .reference_offsets,
            &[16],
        );
    }

    #[test]
    fn admission_rejects_missing_duplicate_and_non_reference_roots() {
        let decoded = || {
            let mut decoded = crate::decode::records::decode_artifact(
                Arc::from(crate::test_support::minimal_vector()),
                &crate::ArtifactLimits::default(),
            )
            .unwrap();
            decoded.manifest.required_stack_bytes = 32;
            decoded
        };

        let mut missing = decoded();
        missing.modules[0].safepoint_roots.clear();
        assert_eq!(
            Err(AdmissionError::InvalidEntry),
            ExecutionImage::admit(
                crate::artifact::VerifiedArtifact::new_unshared(missing),
                fixtures::profile(),
            )
            .map(|_| ())
        );

        let mut duplicate = decoded();
        duplicate.modules[0]
            .safepoint_roots
            .push(crate::artifact::SafepointRoots {
                function: crate::artifact::FunctionId(0),
                block: crate::artifact::BlockId(0),
                instruction_boundary: 0,
                references: Vec::new(),
            });
        assert_eq!(
            Err(AdmissionError::InvalidEntry),
            ExecutionImage::admit(
                crate::artifact::VerifiedArtifact::new_unshared(duplicate),
                fixtures::profile(),
            )
            .map(|_| ())
        );

        let mut wrong_atom = decoded();
        wrong_atom.modules[0].safepoint_roots[0].references =
            vec![crate::artifact::ValueComponent {
                value: 0,
                component: 0,
            }];
        assert_eq!(
            Err(AdmissionError::InvalidEntry),
            ExecutionImage::admit(
                crate::artifact::VerifiedArtifact::new_unshared(wrong_atom),
                fixtures::profile(),
            )
            .map(|_| ())
        );
    }

    #[test]
    fn imported_function_resolution_selects_the_matching_overload() {
        let mut artifact = crate::decode::records::decode_artifact(
            Arc::from(crate::test_support::two_module_vector()),
            &crate::ArtifactLimits::default(),
        )
        .unwrap();
        let unit = ValueType {
            kind: 0,
            flags: 0,
            nominal_type: TypeId(u32::MAX),
        };
        let i32_type = ValueType {
            kind: 1,
            flags: 0,
            nominal_type: TypeId(u32::MAX),
        };
        for module in &mut artifact.modules {
            module.types.push(NominalType::Function {
                name: 1,
                flags: 0,
                result: unit,
                parameters: vec![i32_type],
            });
        }
        artifact.modules[0].imports[0].expected_signature = TypeId(1);

        let template = &artifact.modules[1].functions[0];
        let overload = crate::artifact::Function {
            owner: template.owner,
            name: template.name,
            signature: TypeId(1),
            flags: template.flags,
            register_count: 1,
            parameter_count: 1,
            first_block: template.first_block,
            block_count: 0,
            first_exception: 0,
            exception_count: 0,
            values: crate::artifact::scalar_values(vec![i32_type]),
        };
        artifact.modules[1].functions.push(overload);
        artifact.modules[1].exports.push(crate::artifact::Export {
            kind: 1,
            visibility: 1,
            name: 1,
            local_symbol: 1,
            signature: TypeId(1),
        });

        assert_eq!(
            Some(FunctionKey {
                module: 1,
                function: 1,
            }),
            resolve_function(&artifact, 0, 0x8000_0000),
        );
    }
}
