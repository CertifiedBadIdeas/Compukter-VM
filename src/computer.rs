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

use std::sync::Arc;

mod local;
use local::{LocalProcess, LocalRuntime};

use crate::filesystem::ExecutableRevision;
use crate::process::{OwnedCapabilityBinding, MAXIMUM_ADDON_CAPABILITIES};
use crate::redstone::{RedstoneDevice, RedstoneError, WaitRegistration};
use crate::stdio::{
    CanonicalLineSubmissionError, InputOwner, InputOwnershipError, StandardStreamError,
    StandardStreams,
};
use crate::{
    verify_artifact, AccountingSnapshot, AdmissionError, AdvanceOutcome, ArtifactLimits,
    CapabilityBinding, ComputerFileSystem, DeploymentCandidate, DeploymentFailure, EntryValue,
    ExecutionProfile, FileCapability, FileRights, FileSystemError, FileSystemLimits, GuestTrap,
    HostDeployError, HostFailure, HostFailureKind, HostMergeEntrySource, HostMergeSchema,
    HostRequestView, HostResponse, HostValueInput, HostValueType, HostValueView, HostVerifyError,
    ManagedAllocationFailure, NodeKind, OpenMode, OperationSchema, OwnedHostFailure,
    ProcessCompletion, ProcessFailureReason, ProcessLimits, QuotaExhaustion, RequestId,
    ResumeError, RunError, Session, TaskId, TerminalDevice, TerminalInputError, TerminalInputEvent,
    TerminalKey, TerminalKeyAction, TerminalKeyEvent, TerminalModifiers, TerminalPosition,
    TerminalRectangle, VerifiedArtifact, VirtualPath, VmFault,
};

const TERMINAL_NAMESPACE: &str = "compukter";
const TERMINAL_NAME: &str = "terminal";
const RAW_TERMINAL_ABI_MAJOR: u16 = 2;
const STDIO_NAME: &str = "stdio";
const STDIO_ABI_MAJOR: u16 = 1;
const FILESYSTEM_NAME: &str = "filesystem";
const FILESYSTEM_ABI_MAJOR: u16 = 1;
const FILESYSTEM_V2_ABI_MAJOR: u16 = 2;

#[path = "computer_filesystem.rs"]
mod guest_filesystem;
use guest_filesystem::{FileSystemV2Operation, FileTransfers};
const PROCESS_NAME: &str = "process";
const PROCESS_ABI_MAJOR: u16 = 2;
const PROCESS_ABI_MINOR: u16 = 0;
const PROCESS_V3_ABI_MAJOR: u16 = 3;
const COMPILER_NAME: &str = "compiler";
const COMPILER_ABI_MAJOR: u16 = 1;
const COMPILER_V2_ABI_MAJOR: u16 = 2;
const COMPILER_ABI_MINOR: u16 = 0;
const REDSTONE_NAME: &str = "redstone";
const REDSTONE_ABI_MAJOR: u16 = 1;
const REDSTONE_ABI_MINOR: u16 = 0;
const REDSTONE_MERGE_GROUP: u32 = 0x7265_6473;
const SOUND_NAME: &str = "sound";
const SOUND_ABI_MAJOR: u16 = 1;
const SOUND_ABI_MINOR: u16 = 0;
const TIMER_NAME: &str = "timer";
const TIMER_ABI_MAJOR: u16 = 1;
const TIMER_ABI_MINOR: u16 = 0;
const SOUND_MINIMUM_NOTE: i32 = 0;
const SOUND_MAXIMUM_NOTE: i32 = 24;
const SOUND_MINIMUM_VOLUME: i32 = 1;
const SOUND_MAXIMUM_VOLUME: i32 = 100;
const COMPILATION_WIRE_VERSION: u16 = 1;
const MAXIMUM_COMPILER_SOURCE_BYTES: usize = 256 * 1024;
const COMPILATION_STATUS_SUCCESS: i32 = 0;
const COMPILATION_STATUS_REJECTED: i32 = 1;
const COMPILATION_STATUS_STALE: i32 = 2;
const COMPILATION_STATUS_INVALID_ARTIFACT: i32 = 3;
const COMPILATION_STATUS_IO_FAILED: i32 = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComputerStartError {
    Admission(AdmissionError),
    Start(RunError),
    Process(ProcessFailureReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComputerError {
    Run(RunError),
    Resume(ResumeError),
    InvalidRequestId,
    ExternalRequestLimit,
    InvalidTerminalRequest,
    InvalidStdioRequest,
    InvalidFileSystemRequest,
    InvalidProcessRequest,
    InvalidCompilerRequest,
    InvalidRedstoneRequest,
    InvalidSoundRequest,
    InvalidTimerRequest,
    ActiveCompilation,
    NoActiveCompilation,
    InvalidCompilationToken,
    ActiveTerminalEvent,
    NoActiveTerminalEvent,
    WrongTerminalEventKind,
    TerminalInputBusy(InputOwnershipError),
}

#[repr(i32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComputerTerminalEventKind {
    Text = 1,
    Key = 2,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ComputerValue {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
    Bool(bool),
    Char(u16),
    String(Box<[u16]>),
    ByteArray(Box<[u8]>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ComputerHostRequest {
    pub scope: u64,
    pub task_id: u32,
    pub id: u64,
    pub namespace: Box<str>,
    pub name: Box<str>,
    pub abi_major: u16,
    pub abi_minor: u16,
    pub operation: u32,
    pub arguments: Box<[ComputerValue]>,
    pub merge: ComputerHostMerge,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComputerHostMergeEntry {
    pub key: u32,
    pub value: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ComputerHostMerge {
    Ordinary,
    LastWriteWins {
        group: u32,
        entries: Box<[ComputerHostMergeEntry]>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ComputerHostRequestBatch {
    pub requests: Box<[ComputerHostRequest]>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ComputerAdvanceOutcome {
    SliceExhausted,
    ProcessEntered(u64),
    ProcessExited(u64),
    ProcessReplaced { previous: u64, current: u64 },
    WaitingForHostQuota,
    WaitingForTerminalEvent,
    HostRequestBatch(ComputerHostRequestBatch),
    CompilationRequested(CompilationRequest),
    AllocationExhausted(ManagedAllocationFailure),
    QuotaExhausted(QuotaExhaustion),
    Halted(Option<ComputerValue>),
    Crashed(GuestTrap),
    UncaughtException(String),
    Faulted(VmFault),
    HostFailed(OwnedHostFailure),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompilationSource {
    pub path: Box<str>,
    pub utf8: Box<[u8]>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompilationRequest {
    pub version: u16,
    pub token: u64,
    pub sources: Box<[CompilationSource]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComputerFileKind {
    File,
    Directory,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComputerFileMetadata {
    pub kind: ComputerFileKind,
    pub logical_size: u64,
    pub generation: u64,
    pub executable: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComputerFileStat {
    pub filesystem_generation: u64,
    pub metadata: ComputerFileMetadata,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComputerDirectoryEntry {
    pub name: Box<str>,
    pub metadata: ComputerFileMetadata,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComputerDirectoryListing {
    pub filesystem_generation: u64,
    pub directory_generation: u64,
    pub complete: bool,
    pub entries: Box<[ComputerDirectoryEntry]>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComputerFileChunk {
    pub generation: u64,
    pub next_offset: u64,
    pub eof: bool,
    pub bytes: Box<[u8]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComputerFileReadError {
    FileSystem(FileSystemError),
    StaleGeneration { expected: u64, actual: u64 },
    InvalidRange,
    LimitExceeded,
}

#[derive(Default)]
struct SliceProgress {
    retired: u32,
    local_query: bool,
}

/// Constant-size work counters and internal input waits for worker scheduling.
/// Completing a wait is progress even when that advance retires no instructions.
/// No heap/resource traversal.
#[cfg(feature = "fleet-scheduler")]
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct ComputerExecutionWork {
    scope: u64,
    fixed: u64,
    dynamic: u64,
    maintenance: u64,
    pending_requests: usize,
    pending_stdio_read: Option<(TaskId, RequestId)>,
    pending_terminal_event: Option<(TaskId, RequestId)>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ComputerResourceSnapshot {
    pub fixed_guest_units: u64,
    pub dynamic_guest_units: u64,
    pub maintenance_units: u64,
    pub entered_blocks: u64,
    pub executed_instructions: u64,
    pub retired_instructions: u64,
    pub heap_capacity_bytes: u64,
    pub heap_used_bytes: u64,
    pub live_objects: u64,
    pub mutable_execution_resident_bytes: u64,
    pub task_capacity: u64,
    pub live_tasks: u64,
    pub runnable_tasks: u64,
    pub suspended_tasks: u64,
    pub completed_tasks: u64,
    pub filesystem_logical_bytes: u64,
    pub filesystem_logical_capacity_bytes: u64,
    pub filesystem_nodes: u32,
    pub filesystem_node_capacity: u32,
    pub counters_saturated: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct RetiredExecutionAccounting {
    fixed_guest_units: u64,
    dynamic_guest_units: u64,
    maintenance_units: u64,
    entered_blocks: u64,
    executed_instructions: u64,
    retired_instructions: u64,
    saturated: bool,
}

impl RetiredExecutionAccounting {
    fn add(&mut self, accounting: AccountingSnapshot) {
        add_counter(
            &mut self.fixed_guest_units,
            accounting.fixed_guest_units,
            &mut self.saturated,
        );
        add_counter(
            &mut self.dynamic_guest_units,
            accounting.dynamic_guest_units,
            &mut self.saturated,
        );
        add_counter(
            &mut self.maintenance_units,
            accounting.maintenance_units,
            &mut self.saturated,
        );
        add_counter(
            &mut self.entered_blocks,
            accounting.entered_blocks,
            &mut self.saturated,
        );
        add_counter(
            &mut self.executed_instructions,
            accounting.executed_instructions,
            &mut self.saturated,
        );
        add_counter(
            &mut self.retired_instructions,
            accounting.retired_instructions,
            &mut self.saturated,
        );
    }
}

fn add_counter(target: &mut u64, value: u64, saturated: &mut bool) {
    let (sum, overflowed) = target.overflowing_add(value);
    if overflowed {
        *target = u64::MAX;
        *saturated = true;
    } else {
        *target = sum;
    }
}

impl From<FileSystemError> for ComputerFileReadError {
    fn from(error: FileSystemError) -> Self {
        Self::FileSystem(error)
    }
}

#[derive(Debug)]
pub struct ComputerMachine {
    root_artifact: VerifiedArtifact,
    machine_identity: Arc<()>,
    sessions: Vec<ProcessFrame>,
    local: LocalRuntime,
    terminal: TerminalDevice,
    standard_streams: StandardStreams,
    redstone: RedstoneDevice,
    active_terminal_event: Option<TerminalInputEvent>,
    active_terminal_event_owner: Option<InputOwner>,
    filesystem: ComputerFileSystem,
    initial_file_capability: FileCapability,
    inspection_file_capability: FileCapability,
    profile: ExecutionProfile,
    addon_bindings: Box<[OwnedCapabilityBinding]>,
    process_limits: ProcessLimits,
    process_starts: u64,
    retired_execution: RetiredExecutionAccounting,
    reserved_heap_bytes: u64,
    reserved_frame_storage_bytes: u64,
    maximum_text_code_units: usize,
    pending_compilation: Option<CompilationTransaction>,
    pending_termination: Option<u64>,
    next_compilation_token: u64,
    next_external_request: u64,
    external_requests: Vec<ExternalRequestRoute>,
}

#[derive(Debug)]
struct ProcessFrame {
    local: LocalProcess,
    scope_id: u64,
    session: Session,
    executable: Option<(VirtualPath, VerifiedArtifact)>,
    process_diagnostics: Vec<(TaskId, Box<[u16]>)>,
    compiler_diagnostics: Box<[u16]>,
    pending_terminal_event: Option<(TaskId, RequestId)>,
    pending_stdio_read: Option<(TaskId, RequestId)>,
    pending_process: Option<(TaskId, RequestId)>,
    file_transfers: FileTransfers,
}

#[derive(Debug)]
struct ExternalRequestRoute {
    scope_id: u64,
    task_id: u32,
    internal_id: u64,
    external_id: u64,
    deferred: bool,
}

#[derive(Debug)]
struct CompilationTransaction {
    token: u64,
    task: TaskId,
    request: RequestId,
    owner_depth: usize,
    source: VirtualPath,
    source_revision: u64,
    source_bytes: Box<[u8]>,
    output: VirtualPath,
    output_revision: ExecutableRevision,
}

impl ComputerMachine {
    #[cfg(feature = "fleet-scheduler")]
    pub(crate) fn fleet_attachable_with_timers(
        &self,
        timers: &[crate::fleet_scheduler::FleetTimer],
    ) -> bool {
        use std::collections::HashSet;
        let mut seen = HashSet::new();
        if self.sessions.is_empty()
            || timers.len() != self.external_requests.len()
            || timers.len() > 256
        {
            return false;
        }
        for timer in timers {
            if timer.remaining > u64::from(timer.duration).max(1)
                || !seen.insert((timer.task, timer.request))
            {
                return false;
            }
            let Some(route) = self.external_requests.iter().find(|route| {
                route.task_id == timer.task
                    && route.external_id == timer.request
                    && route.scope_id == timer.scope
            }) else {
                return false;
            };
            let Some(frame) = self
                .sessions
                .iter()
                .find(|frame| frame.scope_id == route.scope_id)
            else {
                return false;
            };
            let (Some(task), Some(request)) = (
                TaskId::new(route.task_id),
                RequestId::new(route.internal_id),
            ) else {
                return false;
            };
            let Some(pending) = frame.session.pending_host_request_for(task, request) else {
                return false;
            };
            if !is_timer(pending)
                || pending.operation() != 0
                || pending.arguments().len() != 1
                || pending.arguments().get(0) != Some(HostValueView::I32(timer.duration as i32))
                || timer.duration > i32::MAX as u32
            {
                return false;
            }
        }
        // The route check above excludes every outstanding external operation
        // except validated timers. An unpublished request is local work and can
        // be retried after adoption just as it can after the next tick.
        self.sessions
            .iter()
            .all(|frame| frame.session.can_transfer_requests())
    }

    // A session can have no runnable task while its host request still needs
    // dispatch (for example after a zero-allowance slice). Only known waits
    // may park the process or be treated as settled for fleet adoption.
    fn requests_accounted_for(&self, index: usize) -> bool {
        let frame = &self.sessions[index];
        frame.session.requests_accounted_for(|task, request| {
            let identity = Some((task, request));
            frame.pending_process == identity
                || frame.local.receiving == identity
                || frame.pending_terminal_event == identity
                || frame.pending_stdio_read == identity
                || self.pending_compilation.as_ref().is_some_and(|pending| {
                    pending.owner_depth == index + 1
                        && pending.task == task
                        && pending.request == request
                })
                || self.redstone.contains_waiter(frame.scope_id, task, request)
                || self.external_requests.iter().any(|route| {
                    !route.deferred
                        && route.scope_id == frame.scope_id
                        && route.task_id == task.get()
                        && route.internal_id == request.get()
                })
        })
    }

    // Exposure reserves a stable ID, but only admitted requests have a host
    // that can wake the process. Retry the rest after inspection or quota refill.
    #[cfg(feature = "fleet-scheduler")]
    pub(crate) fn update_host_admission(
        &mut self,
        pending: &std::collections::HashSet<(u32, u64)>,
    ) {
        for route in &mut self.external_requests {
            route.deferred = !pending.contains(&(route.task_id, route.external_id));
        }
    }

    #[cfg(feature = "fleet-scheduler")]
    pub fn fleet_process_scopes(&self) -> Vec<u64> {
        let mut scopes: Vec<_> = self.sessions.iter().map(|frame| frame.scope_id).collect();
        scopes.sort_unstable();
        scopes
    }

    /// Confirmed world output after accepted fleet commands have drained.
    #[cfg(feature = "fleet-scheduler")]
    pub fn fleet_confirmed_redstone_output(&self) -> u32 {
        self.redstone.confirmed_output()
    }

    #[cfg(feature = "program-sharing-benchmark")]
    #[allow(dead_code)]
    pub(crate) fn shared_code_identity(&self) -> (usize, Option<usize>) {
        assert_eq!(
            1,
            self.sessions.len(),
            "population benchmark expects one root process"
        );
        self.sessions[0].session.shared_code_identity()
    }

    #[cfg(feature = "program-sharing-benchmark")]
    #[allow(dead_code)]
    pub(crate) fn write_memory_statistics(
        &self,
        output: &mut dyn core::fmt::Write,
    ) -> core::fmt::Result {
        for (index, frame) in self.sessions.iter().enumerate() {
            frame.session.write_memory_statistics(index, output)?;
        }
        Ok(())
    }

    #[cfg(feature = "program-sharing-benchmark")]
    #[allow(dead_code)]
    pub(crate) fn process_layout_identities(&self) -> impl Iterator<Item = usize> + '_ {
        self.sessions
            .iter()
            .map(|frame| frame.session.allocation_layout_identity())
    }

    #[cfg(feature = "program-sharing-benchmark")]
    #[allow(dead_code)]
    pub(crate) fn process_program_identities(&self) -> impl Iterator<Item = usize> + '_ {
        self.sessions
            .iter()
            .map(|frame| frame.session.shared_code_identity().0)
    }

    #[cfg(all(feature = "program-sharing-benchmark", feature = "execution-prototype"))]
    #[allow(dead_code)]
    pub(crate) fn prepare_execution_benchmark(
        &mut self,
        mode: crate::execution::prototype::ExecutionMode,
    ) -> Result<crate::execution::prototype::PreparationStats, AdmissionError> {
        self.sessions[0].session.prepare_execution(mode)
    }

    pub fn boot_in_filesystem(
        profile: ExecutionProfile,
        process_limits: ProcessLimits,
        addon_bindings: &[CapabilityBinding<'_>],
        mut filesystem: ComputerFileSystem,
        initial_capability: FileCapability,
    ) -> Result<Self, ComputerStartError> {
        let path = VirtualPath::parse_utf8("/boot/init", filesystem.limits())
            .expect("the fixed boot path is canonical");
        let bytes = filesystem
            .read_executable(&initial_capability, &path)
            .map_err(|error| ComputerStartError::Process(process_filesystem_reason(error)))?;
        let artifact = verify_artifact(bytes, ArtifactLimits::default())
            .map_err(|_| ComputerStartError::Process(ProcessFailureReason::InvalidProgram))?;
        Self::start_in_filesystem_with_process_limits(
            artifact,
            profile,
            process_limits,
            addon_bindings,
            &[],
            filesystem,
            initial_capability,
        )
    }

    pub fn start(
        artifact: VerifiedArtifact,
        profile: ExecutionProfile,
        addon_bindings: &[CapabilityBinding<'_>],
        arguments: &[EntryValue<'_>],
    ) -> Result<Self, ComputerStartError> {
        Self::start_with_process_limits(
            artifact,
            profile,
            ProcessLimits::default(),
            addon_bindings,
            arguments,
        )
    }

    pub fn start_with_process_limits(
        artifact: VerifiedArtifact,
        profile: ExecutionProfile,
        process_limits: ProcessLimits,
        addon_bindings: &[CapabilityBinding<'_>],
        arguments: &[EntryValue<'_>],
    ) -> Result<Self, ComputerStartError> {
        let limits = FileSystemLimits::default();
        let initial_capability = FileCapability::new(
            VirtualPath::parse_utf8("/home", &limits).expect("fixed ephemeral filesystem path"),
            FileRights::OWNER,
        );
        Self::start_in_filesystem_with_process_limits(
            artifact,
            profile,
            process_limits,
            addon_bindings,
            arguments,
            ComputerFileSystem::with_limits(limits),
            initial_capability,
        )
    }

    pub fn start_in_filesystem(
        artifact: VerifiedArtifact,
        profile: ExecutionProfile,
        addon_bindings: &[CapabilityBinding<'_>],
        arguments: &[EntryValue<'_>],
        filesystem: ComputerFileSystem,
        initial_capability: FileCapability,
    ) -> Result<Self, ComputerStartError> {
        Self::start_in_filesystem_with_process_limits(
            artifact,
            profile,
            ProcessLimits::default(),
            addon_bindings,
            arguments,
            filesystem,
            initial_capability,
        )
    }

    pub fn start_in_filesystem_with_process_limits(
        artifact: VerifiedArtifact,
        profile: ExecutionProfile,
        process_limits: ProcessLimits,
        addon_bindings: &[CapabilityBinding<'_>],
        arguments: &[EntryValue<'_>],
        filesystem: ComputerFileSystem,
        initial_capability: FileCapability,
    ) -> Result<Self, ComputerStartError> {
        let maximum_text_code_units = profile.maximum_inbound_utf16_code_units as usize;
        if addon_bindings.len() > MAXIMUM_ADDON_CAPABILITIES {
            return Err(ComputerStartError::Process(
                ProcessFailureReason::LimitExceeded,
            ));
        }
        let owned_addon_bindings = addon_bindings
            .iter()
            .map(OwnedCapabilityBinding::copy_from)
            .collect::<Box<[_]>>();
        let reserved_heap_bytes = u64::from(profile.heap_bytes);
        let reserved_frame_storage_bytes = profile.frame_storage_bytes;
        if reserved_heap_bytes > process_limits.maximum_aggregate_heap_bytes
            || reserved_frame_storage_bytes > process_limits.maximum_aggregate_frame_storage_bytes
        {
            return Err(ComputerStartError::Process(
                ProcessFailureReason::LimitExceeded,
            ));
        }
        let mut session = admit_session(artifact.clone(), profile.clone(), &owned_addon_bindings)
            .map_err(ComputerStartError::Admission)?;
        session
            .start(arguments)
            .map_err(ComputerStartError::Start)?;
        let inspection_file_capability = FileCapability::new(
            VirtualPath::root(),
            FileRights::INSPECT | FileRights::LIST | FileRights::READ,
        );
        Ok(Self {
            root_artifact: artifact,
            machine_identity: Arc::new(()),
            local: LocalRuntime::default(),
            sessions: vec![ProcessFrame {
                local: LocalProcess::root(),
                scope_id: 0,
                session,
                executable: None,
                process_diagnostics: Vec::new(),
                compiler_diagnostics: Box::new([]),
                pending_terminal_event: None,
                pending_stdio_read: None,
                pending_process: None,
                file_transfers: FileTransfers::default(),
            }],
            terminal: TerminalDevice::default(),
            standard_streams: StandardStreams::new(
                profile.maximum_inbound_utf16_code_units as usize,
                profile.maximum_outbound_utf16_code_units as usize,
            )
            .expect("an admitted execution profile has non-zero text limits"),
            redstone: RedstoneDevice::new(profile.maximum_host_requests as usize),
            active_terminal_event: None,
            active_terminal_event_owner: None,
            filesystem,
            initial_file_capability: initial_capability,
            inspection_file_capability,
            profile,
            addon_bindings: owned_addon_bindings,
            process_limits,
            process_starts: 1,
            retired_execution: RetiredExecutionAccounting::default(),
            reserved_heap_bytes,
            reserved_frame_storage_bytes,
            maximum_text_code_units,
            pending_compilation: None,
            pending_termination: None,
            next_compilation_token: 1,
            next_external_request: 1,
            external_requests: Vec::new(),
        })
    }

    pub const fn terminal(&self) -> &TerminalDevice {
        &self.terminal
    }

    /// Detection-site trace, independent of the managed guest heap.
    pub fn failure_stacktrace(&self) -> String {
        let frame = self.active_frame();
        let artifact = frame
            .executable
            .as_ref()
            .map(|(_, artifact)| artifact)
            .unwrap_or(&self.root_artifact);
        format_failure_stack(artifact, frame.session.failure_stack())
    }

    pub fn submit_redstone_input(&mut self, packet: u32) -> Result<(), ComputerError> {
        let wakeups = self
            .redstone
            .submit_input(packet)
            .map_err(|_| ComputerError::InvalidRedstoneRequest)?;
        for wakeup in wakeups {
            self.sessions
                .iter_mut()
                .find(|f| f.scope_id == wakeup.scope)
                .ok_or(ComputerError::InvalidRedstoneRequest)?
                .session
                .resume_internal_for(
                    wakeup.task,
                    wakeup.request,
                    HostResponse::Success(HostValueInput::I32(i32::from(wakeup.level))),
                )
                .map_err(ComputerError::Resume)?;
        }
        Ok(())
    }

    pub fn confirm_redstone_output(&mut self, packed: u32) -> Result<(), ComputerError> {
        self.redstone
            .confirm_output(packed)
            .map_err(|_| ComputerError::InvalidRedstoneRequest)
    }

    pub fn filesystem_generation(&self) -> u64 {
        self.filesystem.generation()
    }

    pub fn resource_snapshot(&self) -> ComputerResourceSnapshot {
        let mut snapshot = ComputerResourceSnapshot {
            fixed_guest_units: self.retired_execution.fixed_guest_units,
            dynamic_guest_units: self.retired_execution.dynamic_guest_units,
            maintenance_units: self.retired_execution.maintenance_units,
            entered_blocks: self.retired_execution.entered_blocks,
            executed_instructions: self.retired_execution.executed_instructions,
            retired_instructions: self.retired_execution.retired_instructions,
            filesystem_logical_bytes: self.filesystem.logical_bytes(),
            filesystem_logical_capacity_bytes: self.filesystem.limits().maximum_logical_bytes,
            filesystem_nodes: self.filesystem.node_count(),
            filesystem_node_capacity: self.filesystem.limits().maximum_nodes,
            counters_saturated: self.retired_execution.saturated,
            ..ComputerResourceSnapshot::default()
        };
        add_counter(
            &mut snapshot.mutable_execution_resident_bytes,
            (self.external_requests.capacity() as u64)
                .saturating_mul(std::mem::size_of::<ExternalRequestRoute>() as u64)
                .saturating_add(self.local.retained_log_bytes()),
            &mut snapshot.counters_saturated,
        );
        if let Some(compilation) = &self.pending_compilation {
            add_counter(
                &mut snapshot.mutable_execution_resident_bytes,
                compilation.source_bytes.len() as u64,
                &mut snapshot.counters_saturated,
            );
        }
        for frame in &self.sessions {
            add_counter(
                &mut snapshot.mutable_execution_resident_bytes,
                frame
                    .file_transfers
                    .resident_bytes()
                    .saturating_add(frame.local.resident()),
                &mut snapshot.counters_saturated,
            );
            let resource = frame.session.resource_snapshot();
            add_counter(
                &mut snapshot.fixed_guest_units,
                resource.accounting.fixed_guest_units,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.dynamic_guest_units,
                resource.accounting.dynamic_guest_units,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.maintenance_units,
                resource.accounting.maintenance_units,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.entered_blocks,
                resource.accounting.entered_blocks,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.executed_instructions,
                resource.accounting.executed_instructions,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.retired_instructions,
                resource.accounting.retired_instructions,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.heap_capacity_bytes,
                resource.machine.heap_capacity_bytes,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.heap_used_bytes,
                resource.machine.heap_used_bytes,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.live_objects,
                resource.machine.live_objects,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.mutable_execution_resident_bytes,
                resource.machine.mutable_resident_bytes,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.task_capacity,
                resource.machine.task_capacity,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.live_tasks,
                resource.machine.live_tasks,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.runnable_tasks,
                resource.machine.runnable_tasks,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.suspended_tasks,
                resource.machine.suspended_tasks,
                &mut snapshot.counters_saturated,
            );
            add_counter(
                &mut snapshot.completed_tasks,
                resource.machine.completed_tasks,
                &mut snapshot.counters_saturated,
            );
        }
        snapshot
    }

    pub fn filesystem_stat(&self, path: &VirtualPath) -> Result<ComputerFileStat, FileSystemError> {
        if path.components().len() == 0 {
            let generation = self.filesystem.generation();
            return Ok(ComputerFileStat {
                filesystem_generation: generation,
                metadata: ComputerFileMetadata {
                    kind: ComputerFileKind::Directory,
                    logical_size: 0,
                    generation,
                    executable: false,
                },
            });
        }
        let metadata = self
            .filesystem
            .stat(&self.inspection_file_capability, path)?;
        Ok(ComputerFileStat {
            filesystem_generation: self.filesystem.generation(),
            metadata: file_metadata(metadata),
        })
    }

    #[cfg(feature = "fleet-scheduler")]
    pub(crate) fn parse_inspection_path(&self, path: &str) -> Result<VirtualPath, FileSystemError> {
        VirtualPath::parse_utf8(path, self.filesystem.limits())
    }

    pub fn filesystem_list(
        &self,
        path: &VirtualPath,
        start_after: Option<&str>,
        maximum_entries: u32,
    ) -> Result<ComputerDirectoryListing, ComputerFileReadError> {
        if maximum_entries == 0
            || maximum_entries > self.filesystem.limits().maximum_directory_entries
        {
            return Err(ComputerFileReadError::LimitExceeded);
        }
        let directory = self.filesystem_stat(path)?;
        if directory.metadata.kind != ComputerFileKind::Directory {
            return Err(FileSystemError::NotDirectory.into());
        }
        let names = self
            .filesystem
            .list(&self.inspection_file_capability, path)?;
        if let Some(cursor) = start_after {
            child_path(path, cursor, self.filesystem.limits())?;
        }
        let mut names = names
            .into_iter()
            .filter(|name| start_after.is_none_or(|cursor| name.as_ref() > cursor));
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(maximum_entries as usize)
            .map_err(|_| ComputerFileReadError::LimitExceeded)?;
        for name in names.by_ref().take(maximum_entries as usize) {
            let child = child_path(path, &name, self.filesystem.limits())?;
            entries.push(ComputerDirectoryEntry {
                name,
                metadata: self.filesystem_stat(&child)?.metadata,
            });
        }
        Ok(ComputerDirectoryListing {
            filesystem_generation: self.filesystem.generation(),
            directory_generation: directory.metadata.generation,
            complete: names.next().is_none(),
            entries: entries.into_boxed_slice(),
        })
    }

    pub fn filesystem_read(
        &mut self,
        path: &VirtualPath,
        offset: u64,
        maximum_bytes: u32,
        expected_generation: u64,
    ) -> Result<ComputerFileChunk, ComputerFileReadError> {
        if maximum_bytes == 0 || maximum_bytes as usize > self.filesystem.limits().maximum_io_bytes
        {
            return Err(ComputerFileReadError::LimitExceeded);
        }
        let before = self.filesystem_stat(path)?.metadata;
        if before.kind != ComputerFileKind::File {
            return Err(FileSystemError::IsDirectory.into());
        }
        if before.generation != expected_generation {
            return Err(ComputerFileReadError::StaleGeneration {
                expected: expected_generation,
                actual: before.generation,
            });
        }
        if offset > before.logical_size {
            return Err(ComputerFileReadError::InvalidRange);
        }
        let handle =
            self.filesystem
                .open(&self.inspection_file_capability, path, OpenMode::Read)?;
        let result = self.filesystem.read(handle, offset, maximum_bytes as usize);
        let close = self.filesystem.close(handle);
        let bytes = match (result, close) {
            (Err(error), _) | (Ok(_), Err(error)) => return Err(error.into()),
            (Ok(bytes), Ok(())) => bytes,
        };
        let after = self.filesystem_stat(path)?.metadata;
        if after.generation != expected_generation {
            return Err(ComputerFileReadError::StaleGeneration {
                expected: expected_generation,
                actual: after.generation,
            });
        }
        let next_offset = offset
            .checked_add(bytes.len() as u64)
            .ok_or(ComputerFileReadError::InvalidRange)?;
        Ok(ComputerFileChunk {
            generation: after.generation,
            next_offset,
            eof: next_offset == after.logical_size,
            bytes: bytes.into_boxed_slice(),
        })
    }

    pub fn verify_for_deploy(
        &self,
        bytes: Arc<[u8]>,
    ) -> Result<DeploymentCandidate, HostVerifyError> {
        let artifact = verify_artifact(Arc::clone(&bytes), ArtifactLimits::default())
            .map_err(HostVerifyError::Artifact)?;
        drop(
            admit_session(artifact.clone(), self.profile.clone(), &self.addon_bindings)
                .map_err(HostVerifyError::Admission)?,
        );
        Ok(DeploymentCandidate::new(
            Arc::clone(&self.machine_identity),
            self.profile.clone(),
            artifact,
            bytes,
        ))
    }

    pub fn executable_revision(
        &self,
        path: &VirtualPath,
    ) -> Result<ExecutableRevision, FileSystemError> {
        self.filesystem
            .executable_install_revision(&self.initial_file_capability, path)
    }

    pub fn deploy(
        &mut self,
        path: &VirtualPath,
        expected: ExecutableRevision,
        candidate: DeploymentCandidate,
    ) -> Result<ExecutableRevision, DeploymentFailure> {
        if !Arc::ptr_eq(&self.machine_identity, &candidate.machine) {
            return Err(DeploymentFailure::new(
                HostDeployError::WrongMachine,
                candidate,
            ));
        }
        if self.profile != candidate.profile {
            return Err(DeploymentFailure::new(
                HostDeployError::ProfileChanged,
                candidate,
            ));
        }
        if let Err(error) = self.filesystem.install_executable(
            &self.initial_file_capability,
            path,
            candidate.bytes.as_ref(),
            expected,
        ) {
            return Err(DeploymentFailure::new(
                HostDeployError::FileSystem(error),
                candidate,
            ));
        }
        Ok(ExecutableRevision::Present(self.filesystem.generation()))
    }

    pub fn submit_canonical_line(
        &mut self,
        line: &[u16],
    ) -> Result<(), CanonicalLineSubmissionError> {
        self.local.active = self.foreground();
        if !self.terminal.input_is_empty() || self.active_terminal_event.is_some() {
            return Err(CanonicalLineSubmissionError::InputBusy);
        }
        if let Some((task, request)) = self.active_frame().pending_terminal_event {
            let pending = self
                .active_frame()
                .session
                .pending_host_request_for(task, request)
                .ok_or(CanonicalLineSubmissionError::NoPendingRead)?;
            if !is_raw_terminal(pending) || pending.operation() != 18 {
                return Err(CanonicalLineSubmissionError::NoPendingRead);
            }
            let Some(HostValueView::I32(limit)) = pending.arguments().get(0) else {
                return Err(CanonicalLineSubmissionError::NoPendingRead);
            };
            if limit <= 0 {
                return Err(CanonicalLineSubmissionError::PartialInput);
            }
            let owner = InputOwner::new(self.local.active + 1, task);
            self.standard_streams
                .ensure_raw_owner(owner)
                .map_err(|_| CanonicalLineSubmissionError::InputBusy)?;
            if line.len() > limit as usize
                || line.len() > self.profile.maximum_inbound_utf16_code_units as usize
            {
                return Err(CanonicalLineSubmissionError::LineTooLong);
            }
            if line.iter().any(|unit| *unit < 32 || *unit == 127) {
                return Err(CanonicalLineSubmissionError::UnsupportedCodeUnit);
            }
            let text = String::from_utf16(line)
                .map_err(|_| CanonicalLineSubmissionError::UnsupportedCodeUnit)?;
            // The complete-line kind lives in the owning Guest continuation. Its text
            // uses the existing active-event storage and checkpoint encoding.
            self.active_session_mut()
                .resume_internal_for(task, request, HostResponse::Success(HostValueInput::I32(3)))
                .map_err(|_| CanonicalLineSubmissionError::Resume)?;
            self.active_terminal_event = Some(TerminalInputEvent::Text(text.into_boxed_str()));
            self.active_terminal_event_owner = Some(owner);
            self.active_frame_mut().pending_terminal_event = None;
            return Ok(());
        }
        let (task, request) = self
            .active_frame()
            .pending_stdio_read
            .ok_or(CanonicalLineSubmissionError::NoPendingRead)?;
        let owner = InputOwner::new(self.local.active + 1, task);
        let line = self
            .standard_streams
            .submit_complete_line(owner, line, &mut self.terminal)?;
        self.active_frame_mut().pending_stdio_read = None;
        self.active_session_mut()
            .resume_internal_for(
                task,
                request,
                HostResponse::Success(HostValueInput::String(&line)),
            )
            .map_err(|_| CanonicalLineSubmissionError::Resume)
    }

    /// Ctrl+C is a host control, independent of Guest input polling and input queue capacity.
    /// Only a PRESS starts termination; REPEAT is consumed without stopping another command.
    pub fn submit_terminal_key(
        &mut self,
        event: TerminalKeyEvent,
    ) -> Result<(), TerminalInputError> {
        if event.key() == TerminalKey::C
            && event.modifiers().bits() & TerminalModifiers::CONTROL != 0
        {
            if event.action() == TerminalKeyAction::Press && self.pending_termination.is_none() {
                let shell = self.sessions[..=self.foreground()]
                    .iter()
                    .rposition(|frame| {
                        frame
                            .executable
                            .as_ref()
                            .is_some_and(|(path, _)| path.to_string() == "/bin/shell")
                    });
                let index = shell.map_or(1, |index| index + 1);
                self.pending_termination = self
                    .sessions
                    .get(index)
                    .filter(|frame| !frame.local.background)
                    .map(|frame| frame.scope_id);
                if self.pending_termination.is_some() {
                    // Input queued for the killed command must not be replayed into its parent shell.
                    while self.terminal.poll_input().is_some() {}
                }
            }
            if self.pending_termination.is_some() || event.action() != TerminalKeyAction::Press {
                return Ok(());
            }
            // At an idle prompt Ctrl+C belongs to the Guest shell editor.
        }
        self.terminal.push_key(event)
    }

    /// A host interrupt must progress even while an external compiler is still running.
    #[cfg(feature = "fleet-scheduler")]
    pub(crate) fn has_pending_termination(&self) -> bool {
        self.pending_termination.is_some()
    }

    pub fn terminal_mut(&mut self) -> &mut TerminalDevice {
        &mut self.terminal
    }

    pub fn terminal_await_event(
        &mut self,
    ) -> Result<Option<ComputerTerminalEventKind>, ComputerError> {
        self.terminal_await_event_for(TaskId::ROOT)
    }

    fn terminal_await_event_for(
        &mut self,
        task: TaskId,
    ) -> Result<Option<ComputerTerminalEventKind>, ComputerError> {
        if self.active_terminal_event.is_some() {
            return Err(ComputerError::ActiveTerminalEvent);
        }
        let owner = InputOwner::new(self.local.active + 1, task);
        self.standard_streams
            .begin_raw_wait(owner)
            .map_err(ComputerError::TerminalInputBusy)?;
        let Some(event) = self.terminal.poll_input() else {
            return Ok(None);
        };
        let kind = match event {
            TerminalInputEvent::Text(_) => ComputerTerminalEventKind::Text,
            TerminalInputEvent::Key(_) => ComputerTerminalEventKind::Key,
        };
        self.active_terminal_event = Some(event);
        self.active_terminal_event_owner = Some(owner);
        Ok(Some(kind))
    }

    pub fn terminal_event_text(&self) -> Result<&str, ComputerError> {
        match self.active_terminal_event.as_ref() {
            Some(TerminalInputEvent::Text(text)) => Ok(text),
            Some(TerminalInputEvent::Key(_)) => Err(ComputerError::WrongTerminalEventKind),
            None => Err(ComputerError::NoActiveTerminalEvent),
        }
    }

    pub fn terminal_event_key(&self) -> Result<u16, ComputerError> {
        match self.active_terminal_event.as_ref() {
            Some(TerminalInputEvent::Key(event)) => Ok(event.key().code()),
            Some(TerminalInputEvent::Text(_)) => Err(ComputerError::WrongTerminalEventKind),
            None => Err(ComputerError::NoActiveTerminalEvent),
        }
    }

    pub fn terminal_event_action(&self) -> Result<i32, ComputerError> {
        match self.active_terminal_event.as_ref() {
            Some(TerminalInputEvent::Key(event)) => Ok(match event.action() {
                TerminalKeyAction::Press => 1,
                TerminalKeyAction::Repeat => 2,
            }),
            Some(TerminalInputEvent::Text(_)) => Err(ComputerError::WrongTerminalEventKind),
            None => Err(ComputerError::NoActiveTerminalEvent),
        }
    }

    pub fn terminal_event_modifiers(&self) -> Result<u8, ComputerError> {
        match self.active_terminal_event.as_ref() {
            Some(TerminalInputEvent::Key(event)) => Ok(event.modifiers().bits()),
            Some(TerminalInputEvent::Text(_)) => Err(ComputerError::WrongTerminalEventKind),
            None => Err(ComputerError::NoActiveTerminalEvent),
        }
    }

    pub fn terminal_finish_event(&mut self) -> Result<(), ComputerError> {
        let owner = self
            .active_terminal_event_owner
            .ok_or(ComputerError::NoActiveTerminalEvent)?;
        self.terminal_finish_event_for(owner.task())
    }

    fn terminal_finish_event_for(&mut self, task: TaskId) -> Result<(), ComputerError> {
        let owner = InputOwner::new(self.local.active + 1, task);
        if self.active_terminal_event_owner != Some(owner) {
            return Err(ComputerError::NoActiveTerminalEvent);
        }
        let result = self
            .active_terminal_event
            .take()
            .map(|_| ())
            .ok_or(ComputerError::NoActiveTerminalEvent);
        if result.is_ok() {
            self.active_terminal_event_owner = None;
            self.standard_streams
                .finish_raw(owner)
                .map_err(ComputerError::TerminalInputBusy)?;
        }
        result
    }

    pub fn advance(
        &mut self,
        guest_budget: u32,
        maintenance_budget: u32,
        host_request_budget: u32,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        self.advance_with_retirement_limit(
            guest_budget,
            maintenance_budget,
            host_request_budget,
            u32::MAX,
        )
    }

    pub fn advance_with_retirement_limit(
        &mut self,
        guest_budget: u32,
        maintenance_budget: u32,
        host_request_budget: u32,
        retirement_limit: u32,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        self.advance_with_retirement_count_inner(
            guest_budget,
            maintenance_budget,
            host_request_budget,
            retirement_limit,
            false,
        )
        .map(|(outcome, _)| outcome)
    }

    #[cfg(feature = "fleet-scheduler")]
    pub(crate) fn execution_work(&self) -> ComputerExecutionWork {
        let frame = self.active_frame();
        let accounting = frame.session.accounting();
        ComputerExecutionWork {
            scope: frame.scope_id,
            fixed: accounting.fixed_guest_units,
            dynamic: accounting.dynamic_guest_units,
            maintenance: accounting.maintenance_units,
            // A previously issued internal call can complete after another
            // task's external request was published, without executing Guest code.
            pending_requests: frame.session.pending_request_count(),
            pending_stdio_read: frame.pending_stdio_read,
            pending_terminal_event: frame.pending_terminal_event,
        }
    }

    // A turn may start or retire a child. Include retired scopes and the suspended
    // stack in the same total, so a scope change cannot refund or double charge work.
    #[cfg(feature = "fleet-scheduler")]
    pub(crate) fn guest_fuel(&self) -> u128 {
        let retired = &self.retired_execution;
        let base = u128::from(retired.fixed_guest_units) + u128::from(retired.dynamic_guest_units);
        self.sessions.iter().fold(base, |total, frame| {
            let cost = frame.session.accounting();
            total + u128::from(cost.fixed_guest_units) + u128::from(cost.dynamic_guest_units)
        })
    }

    #[cfg(feature = "fleet-scheduler")]
    pub(crate) fn minimum_guest_budget(&self) -> u32 {
        self.active_frame().session.minimum_guest_budget()
    }

    /// Advances the computer and returns the retired instruction count for this call.
    pub fn advance_with_retirement_count(
        &mut self,
        guest_budget: u32,
        maintenance_budget: u32,
        host_request_budget: u32,
        retirement_limit: u32,
    ) -> Result<(ComputerAdvanceOutcome, u64), ComputerError> {
        self.advance_counted(
            guest_budget,
            maintenance_budget,
            host_request_budget,
            retirement_limit,
            false,
        )
    }

    pub(crate) fn advance_counted(
        &mut self,
        guest_budget: u32,
        maintenance_budget: u32,
        host_request_budget: u32,
        retirement_limit: u32,
        continue_queries: bool,
    ) -> Result<(ComputerAdvanceOutcome, u64), ComputerError> {
        // Match the saturating lifetime counter even if process accounting has saturated.
        let total = self.sessions.iter().fold(
            self.retired_execution.retired_instructions,
            |total, frame| total.saturating_add(frame.session.retired_instructions()),
        );
        let (outcome, retired) = self.advance_with_retirement_count_inner(
            guest_budget,
            maintenance_budget,
            host_request_budget,
            retirement_limit,
            continue_queries,
        )?;
        Ok((outcome, u64::from(retired).min(u64::MAX - total)))
    }

    /// One control turn retires at most one existing child. It never advances
    /// the parent or issues Guest work, even if the target has disappeared.
    pub(crate) fn advance_termination(
        &mut self,
    ) -> Result<Option<ComputerAdvanceOutcome>, ComputerError> {
        if let Some(scope) = self.pending_termination {
            if let Some(index) = self
                .sessions
                .iter()
                .position(|frame| frame.scope_id == scope)
            {
                if self
                    .pending_compilation
                    .as_ref()
                    .is_some_and(|pending| pending.owner_depth > index)
                {
                    self.pending_compilation = None;
                }
                self.local.active = self.foreground();
                let outcome = self.finish_child(ProcessCompletion::Exited(130))?;
                if self.foreground() + 1 == index {
                    self.pending_termination = None;
                    // A raw-terminal child may leave its cursor inside an editor grid.
                    // Resume below its visible output before the parent shell resumes.
                    self.terminal.resume_console_output();
                }
                return Ok(Some(outcome));
            }
            self.pending_termination = None;
        }
        Ok(None)
    }

    fn advance_with_retirement_count_inner(
        &mut self,
        guest_budget: u32,
        maintenance_budget: u32,
        host_request_budget: u32,
        retirement_limit: u32,
        continue_queries: bool,
    ) -> Result<(ComputerAdvanceOutcome, u32), ComputerError> {
        if let Some(outcome) = self.advance_termination()? {
            return Ok((outcome, 0));
        }
        self.select_process();
        if self.active_frame().local.killed {
            return self
                .finish_child(ProcessCompletion::Exited(137))
                .map(|outcome| (outcome, 0));
        }
        let retirement_limit = if self.local.supervised {
            retirement_limit.min(4096)
        } else {
            retirement_limit
        };
        // A metadata reply can resume its caller without returning to the fleet
        // queue. Bound even zero-instruction completions and keep the original
        // process quantum. Publishing any external request ends the turn.
        let mut continuations = if continue_queries { 4 } else { 0 };
        let mut guest = guest_budget;
        let mut maintenance = maintenance_budget;
        let mut retired = 0;
        let before = self.active_frame().session.accounting();
        loop {
            let mut step = SliceProgress::default();
            let outcome = self.advance_selected(
                guest,
                maintenance,
                host_request_budget,
                retirement_limit - retired,
                &mut step,
            )?;
            retired += step.retired;
            if !step.local_query
                || continuations == 0
                || retired >= retirement_limit
                || self.ready_peer()
            {
                return Ok((outcome, retired));
            }
            let session = &self.active_frame().session;
            let after = session.accounting();
            let used = after
                .fixed_guest_units
                .saturating_sub(before.fixed_guest_units)
                .saturating_add(
                    after
                        .dynamic_guest_units
                        .saturating_sub(before.dynamic_guest_units),
                );
            guest = guest_budget.saturating_sub(u32::try_from(used).unwrap_or(u32::MAX));
            let upkeep = after
                .maintenance_units
                .saturating_sub(before.maintenance_units);
            maintenance =
                maintenance_budget.saturating_sub(u32::try_from(upkeep).unwrap_or(u32::MAX));
            if guest == 0 || guest < session.minimum_guest_budget() {
                return Ok((outcome, retired));
            }
            continuations -= 1;
        }
    }

    fn advance_selected(
        &mut self,
        guest_budget: u32,
        maintenance_budget: u32,
        host_request_budget: u32,
        retirement_limit: u32,
        progress: &mut SliceProgress,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        if self.active_frame().pending_stdio_read.is_some()
            && self.advance_pending_stdio()? != ComputerAdvanceOutcome::WaitingForTerminalEvent
        {
            return Ok(ComputerAdvanceOutcome::SliceExhausted);
        }
        if let Some((task, request)) = self.active_frame().pending_terminal_event {
            if let Some(kind) = self.terminal_await_event_for(task)? {
                self.active_session_mut()
                    .resume_internal_for(
                        task,
                        request,
                        HostResponse::Success(HostValueInput::I32(kind as i32)),
                    )
                    .map_err(ComputerError::Resume)?;
                self.active_frame_mut().pending_terminal_event = None;
                return Ok(ComputerAdvanceOutcome::SliceExhausted);
            }
        }
        let pending_stdio_read = self.active_frame().pending_stdio_read;
        let pending_terminal_event = self.active_frame().pending_terminal_event;
        let compilation_pending = self.pending_compilation.is_some();
        let pending_receive = self.active_frame().local.receiving;
        let redstone = &self.redstone;
        let scope_id = self.active_frame().scope_id;
        let external_requests = &self.external_requests;
        let (internal, mut external) = {
            let (outcome, count) = self.sessions[self.local.active]
                .session
                .advance_with_retired(guest_budget, maintenance_budget, retirement_limit)
                .map_err(ComputerError::Run)?;
            progress.retired = count;
            match outcome {
                AdvanceOutcome::HostRequestBatch(batch) => {
                    if batch.is_empty() {
                        return Err(ComputerError::Run(RunError::NotRunnable));
                    }
                    let allowed = usize::try_from(host_request_budget).unwrap_or(usize::MAX);
                    let mut external = Vec::new();
                    let mut internal = None;
                    let is_parked = |request: HostRequestView<'_>| {
                        let identity = (request.task_id(), request.id());
                        (is_raw_terminal(request) && pending_terminal_event == Some(identity))
                            || (is_stdio(request) && pending_stdio_read == Some(identity))
                            || (is_compiler(request) && compilation_pending)
                            || (is_process(request) && pending_receive == Some(identity))
                            || (is_redstone_local(request)
                                && redstone.contains_waiter(scope_id, identity.0, identity.1))
                    };
                    for index in 0..batch.len() {
                        let request = batch
                            .get(index)
                            .ok_or(ComputerError::Run(RunError::NotRunnable))?;
                        if is_parked(request)
                            || !is_redstone_local(request)
                            || request.operation() != 1
                        {
                            continue;
                        }
                        internal = Some(copy_redstone_request(request)?);
                        break;
                    }
                    if internal.is_none() {
                        for index in 0..batch.len() {
                            let request = batch
                                .get(index)
                                .ok_or(ComputerError::Run(RunError::NotRunnable))?;
                            if is_parked(request) {
                                continue;
                            }
                            internal = if is_raw_terminal(request) {
                                Some(copy_raw_terminal_request(request)?)
                            } else if is_stdio(request) {
                                Some(copy_stdio_request(request)?)
                            } else if is_filesystem(request) {
                                Some(if request.abi_major() == FILESYSTEM_V2_ABI_MAJOR {
                                    guest_filesystem::copy_request(request)?
                                } else {
                                    copy_filesystem_request(request)?
                                })
                            } else if is_process(request) {
                                Some(copy_process_request(request)?)
                            } else if is_compiler(request) {
                                Some(copy_compiler_request(request)?)
                            } else if is_redstone_local(request) {
                                Some(copy_redstone_request(request)?)
                            } else {
                                None
                            };
                            if internal.is_some() {
                                break;
                            }
                        }
                        let mut fresh_external = false;
                        // An exposed external wait remains owned by the host. It must not hide
                        // internal work later in this batch, nor new external calls behind it.
                        // Publish fresh external requests first so a busy internal writer cannot
                        // starve another task; service the internal request on the following slice.
                        for index in 0..batch.len() {
                            let request = batch
                                .get(index)
                                .ok_or(ComputerError::Run(RunError::NotRunnable))?;
                            if is_parked(request)
                                || is_raw_terminal(request)
                                || is_stdio(request)
                                || is_filesystem(request)
                                || is_process(request)
                                || is_compiler(request)
                                || is_redstone_local(request)
                            {
                                continue;
                            }
                            let exposed = external_requests.iter().any(|route| {
                                !route.deferred
                                    && route.scope_id == scope_id
                                    && route.task_id == request.task_id().get()
                                    && route.internal_id == request.id().get()
                            });
                            if allowed == 0 {
                                if internal.is_some() {
                                    break;
                                }
                                return Ok(ComputerAdvanceOutcome::WaitingForHostQuota);
                            }
                            fresh_external |= !exposed;
                            external.push(copy_external_request(request)?);
                            if external.len() == allowed {
                                break;
                            }
                        }
                        if internal.is_some() && !fresh_external {
                            // Keep exposed waits in the allowance prefix while looking for fresh
                            // calls. Only returning them would stall this internal operation.
                            external.clear();
                        }
                    }
                    (internal, external)
                }
                AdvanceOutcome::SliceExhausted => {
                    return Ok(ComputerAdvanceOutcome::SliceExhausted)
                }
                AdvanceOutcome::AllocationExhausted(value) => {
                    if self.local.active > 0 {
                        let diagnostic = self.child_allocation_diagnostic(value);
                        return self.finish_child(
                            self.process_failure(ProcessFailureReason::LimitExceeded, &diagnostic),
                        );
                    }
                    self.active_frame_mut().file_transfers.release_all();
                    return Ok(ComputerAdvanceOutcome::AllocationExhausted(value));
                }
                AdvanceOutcome::QuotaExhausted(value) => {
                    if self.local.active > 0 {
                        return self.finish_child(self.process_failure(
                            ProcessFailureReason::LimitExceeded,
                            "child execution quota exceeded",
                        ));
                    }
                    self.active_frame_mut().file_transfers.release_all();
                    return Ok(ComputerAdvanceOutcome::QuotaExhausted(value));
                }
                AdvanceOutcome::Halted(value) => {
                    let value = value.map(copy_value);
                    if self.local.active > 0 {
                        return self.finish_child(ProcessCompletion::Exited(0));
                    }
                    self.active_frame_mut().file_transfers.release_all();
                    return Ok(ComputerAdvanceOutcome::Halted(value));
                }
                AdvanceOutcome::Crashed(value) => {
                    if self.local.active > 0 {
                        return self.finish_child(self.process_failure(
                            ProcessFailureReason::Trapped,
                            &format!("guest trapped: {value:?}\n{}", self.failure_stacktrace()),
                        ));
                    }
                    self.active_frame_mut().file_transfers.release_all();
                    return Ok(ComputerAdvanceOutcome::Crashed(value));
                }
                AdvanceOutcome::UncaughtException => {
                    let frame = self.active_frame();
                    let artifact = frame
                        .executable
                        .as_ref()
                        .map(|(_, artifact)| artifact)
                        .unwrap_or(&self.root_artifact);
                    let diagnostic = format!(
                        "{}\n{}",
                        frame.session.exception_diagnostic(artifact),
                        self.failure_stacktrace()
                    );
                    if self.local.active > 0 {
                        return self.finish_child(
                            self.process_failure(ProcessFailureReason::Trapped, &diagnostic),
                        );
                    }
                    self.active_frame_mut().file_transfers.release_all();
                    return Ok(ComputerAdvanceOutcome::UncaughtException(diagnostic));
                }
                AdvanceOutcome::Faulted(value) => {
                    if self.local.active > 0 {
                        return self.finish_child(self.process_failure(
                            ProcessFailureReason::VmFault,
                            &format!(
                                "VM fault: {value:?}\nDetected while executing:\n{}",
                                self.failure_stacktrace()
                            ),
                        ));
                    }
                    self.active_frame_mut().file_transfers.release_all();
                    return Ok(ComputerAdvanceOutcome::Faulted(value));
                }
                AdvanceOutcome::HostFailed(value) => {
                    let value = OwnedHostFailure::copy_from(value);
                    if self.local.active > 0 {
                        return self.finish_child(self.process_failure(
                            ProcessFailureReason::HostFailure,
                            &format!("host operation failed: {}", value.detail()),
                        ));
                    }
                    self.active_frame_mut().file_transfers.release_all();
                    return Ok(ComputerAdvanceOutcome::HostFailed(value));
                }
            }
        };
        if !external.is_empty() {
            for request in &mut external {
                self.route_external_request(request)?;
            }
            return Ok(ComputerAdvanceOutcome::HostRequestBatch(
                ComputerHostRequestBatch {
                    requests: external.into_boxed_slice(),
                },
            ));
        }
        let Some(internal) = internal else {
            return Ok(
                if !self.ready_peer()
                    && (self.active_frame().pending_stdio_read.is_some()
                        || self.active_frame().pending_terminal_event.is_some()
                        || self.active_frame().local.receiving.is_some())
                    && !self.active_frame().session.has_runnable_work()
                {
                    ComputerAdvanceOutcome::WaitingForTerminalEvent
                } else {
                    ComputerAdvanceOutcome::SliceExhausted
                },
            );
        };
        if self.active_frame().local.background {
            match &internal {
                TerminalRequest::Raw { task, id, .. }
                | TerminalRequest::Compiler { task, id, .. } => {
                    self.active_session_mut()
                        .resume_internal_for(
                            *task,
                            *id,
                            HostResponse::Failure(HostFailure::new(
                                HostFailureKind::Unavailable,
                                "foreground only",
                            )),
                        )
                        .map_err(ComputerError::Resume)?;
                    return Ok(ComputerAdvanceOutcome::SliceExhausted);
                }
                _ => {}
            }
        }
        match internal {
            TerminalRequest::Raw {
                task,
                id,
                operation,
            } => self.handle_raw_terminal_request(task, id, operation),
            TerminalRequest::Stdio {
                task,
                id,
                operation,
            } => self.handle_stdio_request(task, id, operation),
            TerminalRequest::FileSystemV2 {
                task,
                id,
                operation,
            } => self.handle_filesystem_v2_request(task, id, operation),
            TerminalRequest::FileSystem {
                task,
                id,
                operation,
            } => self.handle_filesystem_request(task, id, operation),
            TerminalRequest::Process {
                task,
                id,
                operation,
            } => {
                progress.local_query = matches!(
                    &operation,
                    ProcessOperation::Local(
                        local::Call::Pid
                            | local::Call::Parent
                            | local::Call::Stopping
                            | local::Call::Status(_)
                            | local::Call::Lookup(_)
                    )
                );
                self.handle_process_request(task, id, operation)
            }
            TerminalRequest::Compiler {
                task,
                id,
                operation,
            } => self.handle_compiler_request(task, id, operation),
            TerminalRequest::Redstone {
                task,
                id,
                operation,
            } => self.handle_redstone_request(task, id, operation),
        }
    }

    fn handle_redstone_request(
        &mut self,
        task: TaskId,
        id: RequestId,
        operation: RedstoneOperation,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        let scope = self.active_frame().scope_id;
        if self.redstone.contains_waiter(scope, task, id) {
            return Ok(ComputerAdvanceOutcome::SliceExhausted);
        }
        let registration = match operation {
            RedstoneOperation::Input(side) => {
                let level = self.redstone.input(side).map_err(redstone_request_error)?;
                WaitRegistration::Ready(level)
            }
            RedstoneOperation::AwaitChange(side) => self
                .redstone
                .register_changed(scope, task, id, side)
                .map_err(redstone_request_error)?,
            RedstoneOperation::AwaitExact(side, signal) => self
                .redstone
                .register_exact(scope, task, id, side, signal)
                .map_err(redstone_request_error)?,
            RedstoneOperation::AwaitAtLeast(side, signal) => self
                .redstone
                .register_at_least(scope, task, id, side, signal)
                .map_err(redstone_request_error)?,
            RedstoneOperation::AwaitAtMost(side, signal) => self
                .redstone
                .register_at_most(scope, task, id, side, signal)
                .map_err(redstone_request_error)?,
            RedstoneOperation::Outputs => {
                WaitRegistration::Ready((self.redstone.confirmed_output() & 0xff) as u8)
            }
        };
        let value = match operation {
            RedstoneOperation::Outputs => self.redstone.confirmed_output() as i32,
            _ => match registration {
                WaitRegistration::Ready(level) => i32::from(level),
                WaitRegistration::Pending => return Ok(ComputerAdvanceOutcome::SliceExhausted),
            },
        };
        self.active_session_mut()
            .resume_internal_for(task, id, HostResponse::Success(HostValueInput::I32(value)))
            .map_err(ComputerError::Resume)?;
        Ok(ComputerAdvanceOutcome::SliceExhausted)
    }

    fn handle_stdio_request(
        &mut self,
        task: TaskId,
        id: RequestId,
        operation: StdioOperation,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        let owner = InputOwner::new(self.local.active + 1, task);
        if self.active_frame().local.background {
            return self.background_stdio(task, id, operation);
        }
        match operation {
            StdioOperation::ReadLine => {
                if let Err(error) = self.standard_streams.begin_read(owner) {
                    self.active_session_mut()
                        .resume_internal_for(task, id, stdio_ownership_failure(error))
                        .map_err(ComputerError::Resume)?;
                    return Ok(ComputerAdvanceOutcome::SliceExhausted);
                }
                self.active_frame_mut().pending_stdio_read = Some((task, id));
                self.advance_pending_stdio()?;
                // Parking one reader is progress, not proof that every other task is idle.
                Ok(ComputerAdvanceOutcome::SliceExhausted)
            }
            StdioOperation::Write(units) => {
                let response = match self
                    .standard_streams
                    .write_stdout(&units, &mut self.terminal)
                {
                    Ok(()) => HostResponse::Success(HostValueInput::Unit),
                    Err(error) => stdio_stream_failure(error),
                };
                self.active_session_mut()
                    .resume_internal_for(task, id, response)
                    .map_err(ComputerError::Resume)?;
                Ok(ComputerAdvanceOutcome::SliceExhausted)
            }
            StdioOperation::WriteError(units) => {
                let response = match self
                    .standard_streams
                    .write_stderr(&units, &mut self.terminal)
                {
                    Ok(()) => HostResponse::Success(HostValueInput::Unit),
                    Err(error) => stdio_stream_failure(error),
                };
                self.active_session_mut()
                    .resume_internal_for(task, id, response)
                    .map_err(ComputerError::Resume)?;
                Ok(ComputerAdvanceOutcome::SliceExhausted)
            }
        }
    }

    fn advance_pending_stdio(&mut self) -> Result<ComputerAdvanceOutcome, ComputerError> {
        let (task, request) = self
            .active_frame()
            .pending_stdio_read
            .expect("stdio advance requires a pending read");
        let owner = InputOwner::new(self.local.active + 1, task);
        while let Some(event) = self.terminal.poll_input() {
            let result = match event {
                TerminalInputEvent::Text(text) => {
                    let units = text.encode_utf16().collect::<Vec<_>>();
                    self.standard_streams
                        .accept_text(&units, &mut self.terminal)
                }
                TerminalInputEvent::Key(event)
                    if matches!(
                        event.action(),
                        TerminalKeyAction::Press | TerminalKeyAction::Repeat
                    ) =>
                {
                    self.standard_streams
                        .accept_key(event.key(), &mut self.terminal)
                }
                TerminalInputEvent::Key(_) => Ok(()),
            };
            match result {
                Ok(()) => {}
                Err(StandardStreamError::LineTooLong) => continue,
                Err(error) => {
                    self.standard_streams.cancel(owner);
                    self.active_frame_mut().pending_stdio_read = None;
                    self.active_session_mut()
                        .resume_internal_for(task, request, stdio_stream_failure(error))
                        .map_err(ComputerError::Resume)?;
                    return Ok(ComputerAdvanceOutcome::SliceExhausted);
                }
            }
            if let Some(line) = self.standard_streams.take_line(owner) {
                self.active_frame_mut().pending_stdio_read = None;
                self.active_session_mut()
                    .resume_internal_for(
                        task,
                        request,
                        HostResponse::Success(HostValueInput::String(&line)),
                    )
                    .map_err(ComputerError::Resume)?;
                return Ok(ComputerAdvanceOutcome::SliceExhausted);
            }
        }
        Ok(ComputerAdvanceOutcome::WaitingForTerminalEvent)
    }

    fn handle_raw_terminal_request(
        &mut self,
        task: TaskId,
        id: RequestId,
        operation: RawTerminalOperation,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        if matches!(
            &operation,
            RawTerminalOperation::EventText
                | RawTerminalOperation::EventKey
                | RawTerminalOperation::EventAction
                | RawTerminalOperation::EventModifiers
                | RawTerminalOperation::FinishEvent
        ) {
            self.standard_streams
                .ensure_raw_owner(InputOwner::new(self.local.active + 1, task))
                .map_err(ComputerError::TerminalInputBusy)?;
        }
        let response = match operation {
            RawTerminalOperation::Write(units) => {
                self.terminal
                    .write_utf16(&units)
                    .map_err(|_| ComputerError::InvalidTerminalRequest)?;
                HostValueInput::Unit
            }
            RawTerminalOperation::WriteChar(character) => {
                self.terminal
                    .write_utf16(&[character])
                    .map_err(|_| ComputerError::InvalidTerminalRequest)?;
                HostValueInput::Unit
            }
            RawTerminalOperation::WriteCharAt { x, y, character } => {
                self.terminal
                    .write_at(terminal_position(x, y)?, &[character])
                    .map_err(|_| ComputerError::InvalidTerminalRequest)?;
                HostValueInput::Unit
            }
            RawTerminalOperation::ErasePrevious => {
                self.terminal.erase_previous();
                HostValueInput::Unit
            }
            RawTerminalOperation::Clear => {
                self.terminal.clear();
                HostValueInput::Unit
            }
            RawTerminalOperation::AwaitEvent | RawTerminalOperation::AwaitSubmittedLineEvent => {
                let Some(kind) = self.terminal_await_event_for(task)? else {
                    self.active_frame_mut().pending_terminal_event = Some((task, id));
                    // Expose other tasks' queued requests before declaring input-only idleness.
                    return Ok(ComputerAdvanceOutcome::SliceExhausted);
                };
                HostValueInput::I32(kind as i32)
            }
            RawTerminalOperation::EventText => {
                let units = self
                    .terminal_event_text()?
                    .encode_utf16()
                    .collect::<Vec<_>>();
                self.active_session_mut()
                    .resume_internal_for(
                        task,
                        id,
                        HostResponse::Success(HostValueInput::String(&units)),
                    )
                    .map_err(ComputerError::Resume)?;
                return Ok(ComputerAdvanceOutcome::SliceExhausted);
            }
            RawTerminalOperation::EventKey => {
                HostValueInput::I32(i32::from(self.terminal_event_key()?))
            }
            RawTerminalOperation::EventAction => HostValueInput::I32(self.terminal_event_action()?),
            RawTerminalOperation::EventModifiers => {
                HostValueInput::I32(i32::from(self.terminal_event_modifiers()?))
            }
            RawTerminalOperation::FinishEvent => {
                self.terminal_finish_event_for(task)?;
                HostValueInput::Unit
            }
            RawTerminalOperation::Width => {
                HostValueInput::I32(i32::from(self.terminal.dimensions().0))
            }
            RawTerminalOperation::Height => {
                HostValueInput::I32(i32::from(self.terminal.dimensions().1))
            }
            RawTerminalOperation::CursorX => {
                HostValueInput::I32(i32::from(self.terminal.cursor_position().x()))
            }
            RawTerminalOperation::CursorY => {
                HostValueInput::I32(i32::from(self.terminal.cursor_position().y()))
            }
            RawTerminalOperation::SetCursor { x, y } => {
                let position = terminal_position(x, y)?;
                self.terminal.set_cursor(position);
                HostValueInput::Unit
            }
            RawTerminalOperation::SetCursorVisible(visible) => {
                self.terminal.set_cursor_visible(visible);
                HostValueInput::Unit
            }
            RawTerminalOperation::SetColors {
                foreground,
                background,
            } => {
                let foreground =
                    u8::try_from(foreground).map_err(|_| ComputerError::InvalidTerminalRequest)?;
                let background =
                    u8::try_from(background).map_err(|_| ComputerError::InvalidTerminalRequest)?;
                self.terminal
                    .set_colors(foreground, background)
                    .map_err(|_| ComputerError::InvalidTerminalRequest)?;
                HostValueInput::Unit
            }
            RawTerminalOperation::WriteAt { x, y, units } => {
                let position = terminal_position(x, y)?;
                self.terminal
                    .write_at(position, &units)
                    .map_err(|_| ComputerError::InvalidTerminalRequest)?;
                HostValueInput::Unit
            }
            RawTerminalOperation::Fill {
                x,
                y,
                width,
                height,
                character,
            } => {
                let rectangle = terminal_rectangle(x, y, width, height)?;
                self.terminal
                    .fill_with_current_colors(rectangle, u32::from(character))
                    .map_err(|_| ComputerError::InvalidTerminalRequest)?;
                HostValueInput::Unit
            }
        };
        self.active_session_mut()
            .resume_internal_for(task, id, HostResponse::Success(response))
            .map_err(ComputerError::Resume)?;
        Ok(ComputerAdvanceOutcome::SliceExhausted)
    }

    fn handle_filesystem_request(
        &mut self,
        task: TaskId,
        id: RequestId,
        operation: FileSystemOperation,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        match operation {
            FileSystemOperation::Stat(path) => {
                let result = self
                    .writable_path(&path)
                    .and_then(|path| self.filesystem.stat(&self.initial_file_capability, &path))
                    .map(|metadata| match metadata.kind {
                        NodeKind::File => 1,
                        NodeKind::Directory => 2,
                    })
                    .unwrap_or_else(filesystem_error_code);
                self.resume_filesystem(
                    task,
                    id,
                    HostResponse::Success(HostValueInput::I32(result)),
                )?;
            }
            FileSystemOperation::List(path) => {
                let result = self
                    .writable_path(&path)
                    .and_then(|path| self.filesystem.list(&self.initial_file_capability, &path));
                match result {
                    Ok(names) => {
                        let units = names
                            .iter()
                            .enumerate()
                            .flat_map(|(index, name)| {
                                (index != 0)
                                    .then_some(0)
                                    .into_iter()
                                    .chain(name.encode_utf16())
                            })
                            .collect::<Vec<_>>();
                        if units.len() > self.maximum_text_code_units {
                            self.resume_filesystem(
                                task,
                                id,
                                filesystem_failure(FileSystemError::QuotaExceeded),
                            )?;
                        } else {
                            self.resume_filesystem(
                                task,
                                id,
                                HostResponse::Success(HostValueInput::String(&units)),
                            )?;
                        }
                    }
                    Err(error) => self.resume_filesystem(task, id, filesystem_failure(error))?,
                }
            }
            FileSystemOperation::ReadText(path) => {
                match self
                    .writable_path(&path)
                    .and_then(|path| self.read_file(&path))
                {
                    Ok(bytes) => match std::str::from_utf8(&bytes) {
                        Ok(text) => {
                            let units = text.encode_utf16().collect::<Vec<_>>();
                            if units.len() > self.maximum_text_code_units {
                                self.resume_filesystem(
                                    task,
                                    id,
                                    filesystem_failure(FileSystemError::QuotaExceeded),
                                )?;
                            } else {
                                self.resume_filesystem(
                                    task,
                                    id,
                                    HostResponse::Success(HostValueInput::String(&units)),
                                )?;
                            }
                        }
                        Err(_) => self.resume_filesystem(
                            task,
                            id,
                            HostResponse::Failure(HostFailure::new(
                                HostFailureKind::InputOutput,
                                "File is not valid UTF-8 text",
                            )),
                        )?,
                    },
                    Err(error) => self.resume_filesystem(task, id, filesystem_failure(error))?,
                }
            }
            FileSystemOperation::WriteText(path, value) => {
                let result = self.writable_path(&path).and_then(|path| {
                    String::from_utf16(&value)
                        .map_err(|_| FileSystemError::InvalidPath)
                        .and_then(|value| {
                            self.filesystem.write_file(
                                &self.initial_file_capability,
                                &path,
                                value.as_bytes(),
                                false,
                            )
                        })
                });
                self.resume_filesystem(
                    task,
                    id,
                    HostResponse::Success(HostValueInput::I32(status_code(result))),
                )?;
            }
            FileSystemOperation::CreateDirectory(path) => {
                let result = self.writable_path(&path).and_then(|path| {
                    self.filesystem
                        .create_directory(&self.initial_file_capability, &path)
                });
                self.resume_filesystem(
                    task,
                    id,
                    HostResponse::Success(HostValueInput::I32(status_code(result))),
                )?;
            }
            FileSystemOperation::Remove(path) => {
                let result = self
                    .writable_path(&path)
                    .and_then(|path| self.filesystem.remove(&self.initial_file_capability, &path));
                self.resume_filesystem(
                    task,
                    id,
                    HostResponse::Success(HostValueInput::I32(status_code(result))),
                )?;
            }
            FileSystemOperation::Rename(source, destination) => {
                let result = self.writable_path(&source).and_then(|source| {
                    self.writable_path(&destination).and_then(|destination| {
                        self.filesystem.rename(
                            &self.initial_file_capability,
                            &source,
                            &destination,
                            false,
                        )
                    })
                });
                self.resume_filesystem(
                    task,
                    id,
                    HostResponse::Success(HostValueInput::I32(status_code(result))),
                )?;
            }
            FileSystemOperation::CopyExecutable(source, destination) => {
                let result = self.writable_path(&source).and_then(|source| {
                    self.writable_path(&destination).and_then(|destination| {
                        self.filesystem.copy_executable(
                            &self.initial_file_capability,
                            &source,
                            &destination,
                        )
                    })
                });
                self.resume_filesystem(
                    task,
                    id,
                    HostResponse::Success(HostValueInput::I32(status_code(result))),
                )?;
            }
        }
        Ok(ComputerAdvanceOutcome::SliceExhausted)
    }

    fn parse_path(&self, units: &[u16]) -> Result<VirtualPath, FileSystemError> {
        VirtualPath::parse_utf16(units, self.filesystem.limits())
    }

    fn read_file(&mut self, path: &VirtualPath) -> Result<Vec<u8>, FileSystemError> {
        let maximum_utf8_bytes = self.maximum_text_code_units.saturating_mul(3);
        self.read_file_bounded(path, maximum_utf8_bytes)
    }

    fn read_file_bounded(
        &mut self,
        path: &VirtualPath,
        maximum_bytes: usize,
    ) -> Result<Vec<u8>, FileSystemError> {
        let length = self
            .filesystem
            .stat(&self.initial_file_capability, path)?
            .logical_size;
        if length > maximum_bytes as u64 {
            return Err(FileSystemError::QuotaExceeded);
        }
        let handle = self
            .filesystem
            .open(&self.initial_file_capability, path, OpenMode::Read)?;
        let result = (|| {
            let capacity = usize::try_from(length).map_err(|_| FileSystemError::QuotaExceeded)?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(capacity)
                .map_err(|_| FileSystemError::QuotaExceeded)?;
            let mut offset = 0_u64;
            while offset < length {
                let chunk = self.filesystem.read(handle, offset, usize::MAX)?;
                if chunk.is_empty() {
                    return Err(FileSystemError::StorageFaulted);
                }
                offset = offset
                    .checked_add(chunk.len() as u64)
                    .ok_or(FileSystemError::StorageFaulted)?;
                bytes.extend_from_slice(&chunk);
            }
            Ok(bytes)
        })();
        let close = self.filesystem.close(handle);
        match (result, close) {
            (Err(error), _) | (Ok(_), Err(error)) => Err(error),
            (Ok(bytes), Ok(())) => Ok(bytes),
        }
    }

    fn resume_filesystem(
        &mut self,
        task: TaskId,
        id: RequestId,
        response: HostResponse<'_>,
    ) -> Result<(), ComputerError> {
        self.active_session_mut()
            .resume_internal_for(task, id, response)
            .map_err(ComputerError::Resume)
    }

    pub fn resume_host_request(
        &mut self,
        request_id: u64,
        response: HostResponse<'_>,
    ) -> Result<(), ComputerError> {
        self.resume_host_request_for(TaskId::ROOT.get(), request_id, response)
    }

    pub fn resume_host_request_for(
        &mut self,
        task_id: u32,
        request_id: u64,
        response: HostResponse<'_>,
    ) -> Result<(), ComputerError> {
        let route_index = self
            .external_requests
            .iter()
            .position(|route| route.task_id == task_id && route.external_id == request_id)
            .ok_or(ComputerError::InvalidRequestId)?;
        self.resume_external_route_at(route_index, response)
    }

    fn resume_external_route_at(
        &mut self,
        route_index: usize,
        response: HostResponse<'_>,
    ) -> Result<(), ComputerError> {
        let route = &self.external_requests[route_index];
        let task = TaskId::new(route.task_id).ok_or(ComputerError::InvalidRequestId)?;
        let internal_id =
            RequestId::new(route.internal_id).ok_or(ComputerError::InvalidRequestId)?;
        let frame = self
            .sessions
            .iter_mut()
            .find(|frame| frame.scope_id == route.scope_id)
            .ok_or(ComputerError::InvalidRequestId)?;
        frame
            .session
            .resume_for(task, internal_id, response)
            .map_err(ComputerError::Resume)?;
        self.external_requests.swap_remove(route_index);
        Ok(())
    }

    /// Resolve every unacknowledged external route exactly once without advancing execution.
    /// Reverse indexes avoid repeated route-table searches; preserved timer routes remain intact.
    #[cfg(feature = "fleet-scheduler")]
    pub(crate) fn settle_fleet_checkpoint_requests(
        &mut self,
        preserve: impl Fn(u32, u64) -> bool,
    ) -> Result<(), ComputerError> {
        for index in (0..self.external_requests.len()).rev() {
            let route = &self.external_requests[index];
            if !preserve(route.task_id, route.external_id) {
                self.resume_external_route_at(
                    index,
                    HostResponse::Failure(HostFailure::new(
                        HostFailureKind::Unavailable,
                        "Computer hibernated before the external request completed",
                    )),
                )?;
            }
        }
        Ok(())
    }

    fn route_external_request(
        &mut self,
        request: &mut ComputerHostRequest,
    ) -> Result<(), ComputerError> {
        let scope_id = self.active_frame().scope_id;
        request.scope = scope_id;
        if let Some(route) = self.external_requests.iter().find(|route| {
            route.scope_id == scope_id
                && route.task_id == request.task_id
                && route.internal_id == request.id
        }) {
            request.id = route.external_id;
            return Ok(());
        }
        let maximum = (self.profile.maximum_host_requests as usize)
            .checked_mul(self.process_limits.maximum_depth as usize)
            .ok_or(ComputerError::ExternalRequestLimit)?;
        if self.external_requests.len() >= maximum || self.next_external_request >= i64::MAX as u64
        {
            return Err(ComputerError::ExternalRequestLimit);
        }
        self.external_requests
            .try_reserve(1)
            .map_err(|_| ComputerError::ExternalRequestLimit)?;
        let external_id = self.next_external_request;
        self.next_external_request += 1;
        self.external_requests.push(ExternalRequestRoute {
            scope_id,
            task_id: request.task_id,
            internal_id: request.id,
            external_id,
            deferred: false,
        });
        request.id = external_id;
        Ok(())
    }

    fn handle_process_request(
        &mut self,
        task: TaskId,
        id: RequestId,
        operation: ProcessOperation,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        let ProcessOperation::Run {
            path,
            encoded_args,
            replace,
            mode,
        } = operation
        else {
            return match operation {
                ProcessOperation::Local(call) => self.handle_local(task, id, call),
                ProcessOperation::TakeFailureDiagnostic => {
                    let diagnostic = self.take_process_diagnostic(task).unwrap_or_default();
                    self.active_session_mut()
                        .resume_internal_for(
                            task,
                            id,
                            HostResponse::Success(HostValueInput::String(&diagnostic)),
                        )
                        .map_err(ComputerError::Resume)?;
                    Ok(ComputerAdvanceOutcome::SliceExhausted)
                }
                ProcessOperation::Exit(code) => {
                    if let Ok(code) = u8::try_from(code) {
                        if self.local.active > 0 {
                            self.finish_child(ProcessCompletion::Exited(code))
                        } else {
                            self.active_frame_mut().file_transfers.release_all();
                            Ok(ComputerAdvanceOutcome::Halted(None))
                        }
                    } else if self.local.active > 0 {
                        self.finish_child(self.process_failure(
                            ProcessFailureReason::Trapped,
                            "exit code must be in 0..255",
                        ))
                    } else {
                        self.active_frame_mut().file_transfers.release_all();
                        Ok(ComputerAdvanceOutcome::Crashed(GuestTrap::InvalidExitCode))
                    }
                }
                ProcessOperation::Run { .. } => unreachable!(),
            };
        };
        if (mode == 5 && (self.local.active != 0 || self.foreground() != 0))
            || (replace && self.local.active == 0 && self.sessions.len() > 1)
        {
            return self.resume_process_failure(
                task,
                id,
                ProcessFailureReason::AccessDenied,
                "foreground already in use",
            );
        }
        let arguments = match decode_process_arguments(&encoded_args, self.process_limits) {
            Ok(arguments) => arguments,
            Err(diagnostic) => {
                return self.resume_process_failure(
                    task,
                    id,
                    ProcessFailureReason::LimitExceeded,
                    diagnostic,
                )
            }
        };
        let path_diagnostic = String::from_utf16_lossy(&path);
        let path = match self.parse_path(&path) {
            Ok(path) => path,
            Err(_) => {
                return self.resume_process_failure(
                    task,
                    id,
                    ProcessFailureReason::InvalidPath,
                    "invalid process path",
                )
            }
        };
        let bytes = match self
            .filesystem
            .read_executable(&self.initial_file_capability, &path)
        {
            Ok(bytes) => bytes,
            Err(error) => {
                let reason = process_filesystem_reason(error);
                let diagnostic = process_filesystem_diagnostic(error, &path_diagnostic);
                return self.resume_process_failure(task, id, reason, &diagnostic);
            }
        };
        let artifact = match verify_artifact(bytes, ArtifactLimits::default()) {
            Ok(artifact) => artifact,
            Err(_) => {
                return self.resume_process_failure(
                    task,
                    id,
                    ProcessFailureReason::InvalidProgram,
                    "invalid executable artifact",
                )
            }
        };
        if !replace
            && self.sessions.len() + usize::from(mode == 4)
                >= self.process_limits.maximum_depth as usize
        {
            return self.resume_process_failure(
                task,
                id,
                ProcessFailureReason::LimitExceeded,
                "process depth limit exceeded",
            );
        }
        if self.process_starts >= self.process_limits.maximum_starts
            || self.process_starts >= i32::MAX as u64
            || self.process_starts >= i64::MAX as u64
        {
            return self.resume_process_failure(
                task,
                id,
                ProcessFailureReason::LimitExceeded,
                "process start limit exceeded",
            );
        }
        let Some(reserved_heap_bytes) = self.reserved_heap_bytes.checked_add(if replace {
            0
        } else {
            u64::from(self.profile.heap_bytes)
        }) else {
            return self.resume_process_failure(
                task,
                id,
                ProcessFailureReason::LimitExceeded,
                "process heap reservation overflow",
            );
        };
        let Some(reserved_frame_storage_bytes) =
            self.reserved_frame_storage_bytes.checked_add(if replace {
                0
            } else {
                self.profile.frame_storage_bytes
            })
        else {
            return self.resume_process_failure(
                task,
                id,
                ProcessFailureReason::LimitExceeded,
                "process frame reservation overflow",
            );
        };
        if reserved_heap_bytes > self.process_limits.maximum_aggregate_heap_bytes
            || reserved_frame_storage_bytes
                > self.process_limits.maximum_aggregate_frame_storage_bytes
        {
            return self.resume_process_failure(
                task,
                id,
                ProcessFailureReason::LimitExceeded,
                "aggregate process reservation exceeded",
            );
        }
        let entry_arguments = artifact.entry().arguments;
        let mut child =
            match admit_session(artifact.clone(), self.profile.clone(), &self.addon_bindings) {
                Ok(session) => session,
                Err(_) => {
                    return self.resume_process_failure(
                        task,
                        id,
                        ProcessFailureReason::Incompatible,
                        "program is incompatible with this machine",
                    )
                }
            };
        let started = match entry_arguments {
            crate::EntryArguments::None if arguments.is_empty() => child.start(&[]),
            crate::EntryArguments::None => {
                return self.resume_process_failure(
                    task,
                    id,
                    ProcessFailureReason::Incompatible,
                    "program entry point does not accept arguments",
                )
            }
            crate::EntryArguments::StringArray => {
                child.start(&[EntryValue::StringArray(&arguments)])
            }
        };
        if let Err(error) = started {
            let (reason, diagnostic) = match error {
                RunError::EntryArgumentLimit(_) | RunError::EntryAllocationFailed => (
                    ProcessFailureReason::LimitExceeded,
                    "entry argument materialization limit exceeded",
                ),
                _ => (
                    ProcessFailureReason::Incompatible,
                    "program entry point does not accept arguments",
                ),
            };
            return self.resume_process_failure(task, id, reason, diagnostic);
        }
        if mode == 0 {
            self.active_frame_mut().pending_process = Some((task, id));
        }
        let scope_id = self.process_starts;
        self.process_starts += 1;
        self.reserved_heap_bytes = reserved_heap_bytes;
        self.reserved_frame_storage_bytes = reserved_frame_storage_bytes;
        let root = replace && self.local.active == 0;
        if root {
            self.root_artifact = artifact.clone();
        }
        let local = LocalProcess::child(&self.active_frame().local, scope_id, mode);
        let frame = ProcessFrame {
            local,
            scope_id,
            session: child,
            executable: (!root).then_some((path, artifact)),
            process_diagnostics: Vec::new(),
            compiler_diagnostics: Box::new([]),
            pending_terminal_event: None,
            pending_stdio_read: None,
            pending_process: None,
            file_transfers: FileTransfers::default(),
        };
        if replace {
            let depth = self.local.active + 1;
            let mut previous = std::mem::replace(self.active_frame_mut(), frame);
            self.retire_frame_resources(&mut previous, depth);
            Ok(ComputerAdvanceOutcome::ProcessReplaced {
                previous: previous.scope_id,
                current: scope_id,
            })
        } else {
            if mode == 4 || mode == 5 {
                self.local.supervised = true;
                self.local_result(task, id, HostValueInput::I32(frame.local.pid))?;
            }
            let at = if mode == 4 {
                self.sessions.len()
            } else {
                self.local.active + 1
            };
            self.sessions.insert(at, frame);
            self.local.active = at;
            Ok(ComputerAdvanceOutcome::ProcessEntered(scope_id))
        }
    }

    fn handle_compiler_request(
        &mut self,
        task: TaskId,
        id: RequestId,
        operation: CompilerOperation,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        let CompilerOperation::Compile(source, output) = operation else {
            let frame = self.active_frame_mut();
            frame
                .session
                .resume_internal_for(
                    task,
                    id,
                    HostResponse::Success(HostValueInput::String(&frame.compiler_diagnostics)),
                )
                .map_err(ComputerError::Resume)?;
            return Ok(ComputerAdvanceOutcome::SliceExhausted);
        };
        if self.pending_compilation.is_some() {
            return Err(ComputerError::ActiveCompilation);
        }
        self.active_frame_mut().compiler_diagnostics = Box::new([]);
        let source = match self.parse_path(&source) {
            Ok(path) if path.file_name().is_some_and(|name| name.ends_with(".kt")) => path,
            _ => return self.reject_compilation(task, id, "source must be a canonical .kt file"),
        };
        let output = match self.writable_path(&output) {
            Ok(path) if path != source => path,
            _ => {
                return self.reject_compilation(
                    task,
                    id,
                    "output must be a different canonical path",
                )
            }
        };
        let source_metadata = match self.filesystem.stat(&self.initial_file_capability, &source) {
            Ok(metadata) if metadata.kind == NodeKind::File => metadata,
            Ok(_) => return self.reject_compilation(task, id, "source is not a regular file"),
            Err(_) => return self.reject_compilation(task, id, "source is not readable"),
        };
        let source_bytes = match self.read_file_bounded(&source, MAXIMUM_COMPILER_SOURCE_BYTES) {
            Ok(bytes) => bytes,
            Err(_) => {
                return self.reject_compilation(task, id, "source exceeds limits or cannot be read")
            }
        };
        if std::str::from_utf8(&source_bytes).is_err() {
            return self.reject_compilation(task, id, "source is not strict UTF-8");
        }
        let output_revision = match self
            .filesystem
            .executable_install_revision(&self.initial_file_capability, &output)
        {
            Ok(revision) => revision,
            Err(_) => return self.reject_compilation(task, id, "output is not writable"),
        };
        let token = self.next_compilation_token;
        self.next_compilation_token = self
            .next_compilation_token
            .checked_add(1)
            .ok_or(ComputerError::ActiveCompilation)?;
        self.pending_compilation = Some(CompilationTransaction {
            token,
            task,
            request: id,
            owner_depth: self.local.active + 1,
            source: source.clone(),
            source_revision: source_metadata.generation,
            source_bytes: source_bytes.clone().into_boxed_slice(),
            output,
            output_revision,
        });
        Ok(ComputerAdvanceOutcome::CompilationRequested(
            CompilationRequest {
                version: COMPILATION_WIRE_VERSION,
                token,
                sources: vec![CompilationSource {
                    path: source.to_string().into(),
                    utf8: source_bytes.into(),
                }]
                .into_boxed_slice(),
            },
        ))
    }

    fn reject_compilation(
        &mut self,
        task: TaskId,
        id: RequestId,
        diagnostic: &str,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        self.finish_compilation_request(task, id, COMPILATION_STATUS_REJECTED, diagnostic)?;
        Ok(ComputerAdvanceOutcome::SliceExhausted)
    }

    /// Reconstructs the same pure compiler input after restoring execution.
    pub fn pending_compilation_request(&self) -> Option<CompilationRequest> {
        let transaction = self.pending_compilation.as_ref()?;
        Some(CompilationRequest {
            version: COMPILATION_WIRE_VERSION,
            token: transaction.token,
            sources: vec![CompilationSource {
                path: transaction.source.to_string().into(),
                utf8: transaction.source_bytes.clone(),
            }]
            .into_boxed_slice(),
        })
    }

    pub fn complete_compilation_success(
        &mut self,
        token: u64,
        artifact: &[u8],
    ) -> Result<(), ComputerError> {
        let transaction = self.take_compilation(token)?;
        let artifact_limits = ArtifactLimits::default();
        if artifact.len() > artifact_limits.artifact_bytes
            || verify_artifact(Arc::from(artifact), artifact_limits).is_err()
        {
            return self.finish_compilation_request(
                transaction.task,
                transaction.request,
                COMPILATION_STATUS_INVALID_ARTIFACT,
                "compiler returned an invalid artifact",
            );
        }
        let source_is_current = self
            .filesystem
            .stat(&self.initial_file_capability, &transaction.source)
            .is_ok_and(|metadata| {
                metadata.kind == NodeKind::File
                    && metadata.generation == transaction.source_revision
            });
        if !source_is_current {
            return self.finish_compilation_request(
                transaction.task,
                transaction.request,
                COMPILATION_STATUS_STALE,
                "source changed while compilation was running",
            );
        }
        match self.filesystem.install_executable(
            &self.initial_file_capability,
            &transaction.output,
            artifact,
            transaction.output_revision,
        ) {
            Ok(()) => self.finish_compilation_request(
                transaction.task,
                transaction.request,
                COMPILATION_STATUS_SUCCESS,
                "",
            ),
            Err(FileSystemError::Busy) => self.finish_compilation_request(
                transaction.task,
                transaction.request,
                COMPILATION_STATUS_STALE,
                "output changed while compilation was running",
            ),
            Err(_) => self.finish_compilation_request(
                transaction.task,
                transaction.request,
                COMPILATION_STATUS_IO_FAILED,
                "compiled artifact could not be installed",
            ),
        }
    }

    pub fn complete_compilation_failure(
        &mut self,
        token: u64,
        diagnostics: &str,
    ) -> Result<(), ComputerError> {
        let transaction = self.take_compilation(token)?;
        self.finish_compilation_request(
            transaction.task,
            transaction.request,
            COMPILATION_STATUS_REJECTED,
            diagnostics,
        )
    }

    fn take_compilation(&mut self, token: u64) -> Result<CompilationTransaction, ComputerError> {
        let transaction = self
            .pending_compilation
            .as_ref()
            .ok_or(ComputerError::NoActiveCompilation)?;
        if transaction.token != token {
            return Err(ComputerError::InvalidCompilationToken);
        }
        if transaction.owner_depth != self.local.active + 1 {
            return Err(ComputerError::NoActiveCompilation);
        }
        Ok(self
            .pending_compilation
            .take()
            .expect("the checked compilation transaction is present"))
    }

    fn finish_compilation_request(
        &mut self,
        task: TaskId,
        request: RequestId,
        status: i32,
        diagnostic: &str,
    ) -> Result<(), ComputerError> {
        let paired = self
            .active_frame()
            .session
            .internal_response_type(task, request)
            == Some(HostValueType::String);
        let maximum = self.maximum_text_code_units;
        if paired {
            // ABI 2 reserves one UTF-16 unit for the status; truncate only at scalar boundaries.
            let mut reply = Vec::with_capacity(maximum.min(diagnostic.len().saturating_add(1)));
            reply.push(status as u16);
            reply.extend_from_slice(&bounded_utf16(diagnostic, maximum.saturating_sub(1)));
            return self
                .active_frame_mut()
                .session
                .resume_internal_for(
                    task,
                    request,
                    HostResponse::Success(HostValueInput::String(&reply)),
                )
                .map_err(ComputerError::Resume);
        }
        let diagnostics = bounded_utf16(diagnostic, maximum);
        let frame = self.active_frame_mut();
        frame.compiler_diagnostics = diagnostics;
        frame
            .session
            .resume_internal_for(
                task,
                request,
                HostResponse::Success(HostValueInput::I32(status)),
            )
            .map_err(ComputerError::Resume)
    }

    fn child_allocation_diagnostic(&self, failure: ManagedAllocationFailure) -> String {
        let frame = self.active_frame();
        let Some((path, _)) = &frame.executable else {
            return "OutOfMemory".to_owned();
        };
        let diagnostic = failure.diagnostic;
        let heap_bytes = self.profile.heap_bytes;
        let heap_limit = if heap_bytes.is_multiple_of(1024) {
            format!("{} KiB", heap_bytes / 1024)
        } else {
            format!("{heap_bytes} bytes")
        };
        let kind = diagnostic.request_kind.diagnostic_name();
        let gc = if failure.collection_attempted {
            "completed"
        } else {
            "not attempted"
        };
        let mut message = format!(
            "{path}: OutOfMemory\nHeap limit: {heap_limit}\nUsed: {} bytes; free: {} bytes\nAllocation: {} bytes ({kind})\nLargest free block: {} bytes\nGC: {gc}",
            diagnostic.live, diagnostic.total_free, diagnostic.requested, diagnostic.largest_free_block,
        );
        message.push('\n');
        message.push_str(&self.failure_stacktrace());
        message
    }

    fn retire_frame_resources(&mut self, frame: &mut ProcessFrame, depth: usize) {
        self.external_requests
            .retain(|request| request.scope_id != frame.scope_id);
        self.retired_execution.add(frame.session.accounting());
        frame.file_transfers.release_all();
        self.redstone.cancel_scope(frame.scope_id);
        if self
            .pending_compilation
            .as_ref()
            .is_some_and(|pending| pending.owner_depth == depth)
        {
            self.pending_compilation = None;
        }
        if self
            .active_terminal_event_owner
            .is_some_and(|owner| owner.frame() == depth)
        {
            self.active_terminal_event = None;
            self.active_terminal_event_owner = None;
        }
        self.standard_streams.cancel_frame(depth);
    }

    fn finish_child(
        &mut self,
        completion: ProcessCompletion,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        let child_depth = self.local.active + 1;
        let mut child = self.sessions.remove(self.local.active);
        self.local.active -= 1;
        self.retire_frame_resources(&mut child, child_depth);
        self.reserved_heap_bytes -= u64::from(self.profile.heap_bytes);
        self.reserved_frame_storage_bytes -= self.profile.frame_storage_bytes;
        if child.local.independent {
            self.complete_independent(child.local, completion)?;
            self.local.active = self.foreground();
            return Ok(ComputerAdvanceOutcome::ProcessExited(child.scope_id));
        }
        let (task, request) = self
            .active_frame_mut()
            .pending_process
            .take()
            .expect("a child session always has a suspended parent request");
        self.active_session_mut()
            .resume_internal_for(
                task,
                request,
                HostResponse::Success(HostValueInput::I32(completion.status())),
            )
            .map_err(ComputerError::Resume)?;
        if let ProcessCompletion::Failed { diagnostic, .. } = completion {
            self.store_process_diagnostic(task, diagnostic);
        }
        Ok(ComputerAdvanceOutcome::ProcessExited(child.scope_id))
    }

    fn resume_process_failure(
        &mut self,
        task: TaskId,
        id: RequestId,
        reason: ProcessFailureReason,
        diagnostic: &str,
    ) -> Result<ComputerAdvanceOutcome, ComputerError> {
        let completion = self.process_failure(reason, diagnostic);
        self.active_session_mut()
            .resume_internal_for(
                task,
                id,
                HostResponse::Success(HostValueInput::I32(completion.status())),
            )
            .map_err(ComputerError::Resume)?;
        let ProcessCompletion::Failed { diagnostic, .. } = completion else {
            unreachable!()
        };
        self.store_process_diagnostic(task, diagnostic);
        Ok(ComputerAdvanceOutcome::SliceExhausted)
    }

    fn process_failure(&self, reason: ProcessFailureReason, diagnostic: &str) -> ProcessCompletion {
        ProcessCompletion::Failed {
            reason,
            diagnostic: bounded_utf16(
                diagnostic,
                self.process_limits.maximum_diagnostic_utf16_code_units,
            ),
        }
    }

    fn store_process_diagnostic(&mut self, task: TaskId, diagnostic: Box<[u16]>) {
        self.active_frame_mut()
            .process_diagnostics
            .retain(|(owner, _)| *owner != task);
        self.active_frame_mut()
            .process_diagnostics
            .push((task, diagnostic));
    }

    pub fn take_process_diagnostic(&mut self, task: TaskId) -> Option<Box<[u16]>> {
        let index = self
            .active_frame()
            .process_diagnostics
            .iter()
            .position(|(owner, _)| *owner == task)?;
        Some(self.active_frame_mut().process_diagnostics.remove(index).1)
    }

    fn active_frame(&self) -> &ProcessFrame {
        &self.sessions[self.local.active]
    }

    fn active_frame_mut(&mut self) -> &mut ProcessFrame {
        &mut self.sessions[self.local.active]
    }

    fn active_session_mut(&mut self) -> &mut Session {
        &mut self.active_frame_mut().session
    }
}

enum TerminalRequest {
    Raw {
        task: TaskId,
        id: RequestId,
        operation: RawTerminalOperation,
    },
    Stdio {
        task: TaskId,
        id: RequestId,
        operation: StdioOperation,
    },
    FileSystemV2 {
        task: TaskId,
        id: RequestId,
        operation: FileSystemV2Operation,
    },
    FileSystem {
        task: TaskId,
        id: RequestId,
        operation: FileSystemOperation,
    },
    Process {
        task: TaskId,
        id: RequestId,
        operation: ProcessOperation,
    },
    Compiler {
        task: TaskId,
        id: RequestId,
        operation: CompilerOperation,
    },
    Redstone {
        task: TaskId,
        id: RequestId,
        operation: RedstoneOperation,
    },
}

#[derive(Clone, Copy)]
enum RedstoneOperation {
    Input(u8),
    AwaitChange(u8),
    AwaitExact(u8, u8),
    AwaitAtLeast(u8, u8),
    AwaitAtMost(u8, u8),
    Outputs,
}

enum StdioOperation {
    ReadLine,
    Write(Vec<u16>),
    WriteError(Vec<u16>),
}

enum RawTerminalOperation {
    Write(Vec<u16>),
    WriteChar(u16),
    WriteCharAt {
        x: i32,
        y: i32,
        character: u16,
    },
    ErasePrevious,
    Clear,
    AwaitEvent,
    AwaitSubmittedLineEvent,
    EventText,
    EventKey,
    EventAction,
    EventModifiers,
    FinishEvent,
    SetCursor {
        x: i32,
        y: i32,
    },
    SetCursorVisible(bool),
    CursorX,
    CursorY,
    Width,
    Height,
    SetColors {
        foreground: i32,
        background: i32,
    },
    WriteAt {
        x: i32,
        y: i32,
        units: Vec<u16>,
    },
    Fill {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        character: u16,
    },
}

enum FileSystemOperation {
    Stat(Vec<u16>),
    List(Vec<u16>),
    ReadText(Vec<u16>),
    WriteText(Vec<u16>, Vec<u16>),
    CreateDirectory(Vec<u16>),
    Remove(Vec<u16>),
    Rename(Vec<u16>, Vec<u16>),
    CopyExecutable(Vec<u16>, Vec<u16>),
}

enum ProcessOperation {
    Run {
        path: Vec<u16>,
        encoded_args: Box<[u16]>,
        replace: bool,
        mode: u32,
    },
    Local(local::Call),
    TakeFailureDiagnostic,
    Exit(i32),
}

enum CompilerOperation {
    Compile(Vec<u16>, Vec<u16>),
    Diagnostics,
}

fn admit_session(
    artifact: VerifiedArtifact,
    profile: ExecutionProfile,
    addon_bindings: &[OwnedCapabilityBinding],
) -> Result<Session, AdmissionError> {
    let string_argument = [HostValueType::String];
    let two_string_arguments = [HostValueType::String, HostValueType::String];
    let process_arguments = [HostValueType::String, HostValueType::String];
    let process_exit_arguments = [HostValueType::I32];
    let compiler_arguments = [HostValueType::String, HostValueType::String];
    let redstone_side_argument = [HostValueType::I32];
    let redstone_wait_arguments = [HostValueType::I32, HostValueType::I32];
    let redstone_output_arguments = [HostValueType::I32, HostValueType::I32];
    let redstone_outputs_argument = [HostValueType::I32];
    let sound_beep_arguments = [HostValueType::I32, HostValueType::I32];
    let timer_sleep_arguments = [HostValueType::I32];
    let terminal_position_arguments = [HostValueType::I32, HostValueType::I32];
    let terminal_visibility_arguments = [HostValueType::Bool];
    let submitted_line_arguments = [HostValueType::I32];
    let terminal_write_at_arguments = [
        HostValueType::I32,
        HostValueType::I32,
        HostValueType::String,
    ];
    let terminal_fill_arguments = [
        HostValueType::I32,
        HostValueType::I32,
        HostValueType::I32,
        HostValueType::I32,
        HostValueType::Char,
    ];
    let terminal_char_arguments = [HostValueType::Char];
    let terminal_char_at_arguments = [HostValueType::I32, HostValueType::I32, HostValueType::Char];
    let terminal_range_arguments = [
        HostValueType::CharArrayRange { start: 1, end: 2 },
        HostValueType::I32,
        HostValueType::I32,
    ];
    let terminal_range_at_arguments = [
        HostValueType::I32,
        HostValueType::I32,
        HostValueType::CharArrayRange { start: 3, end: 4 },
        HostValueType::I32,
        HostValueType::I32,
    ];
    let raw_terminal_operations = [
        OperationSchema::synchronous(&string_argument, HostValueType::Unit),
        OperationSchema::synchronous(&[], HostValueType::Unit),
        OperationSchema::synchronous(&[], HostValueType::Unit),
        OperationSchema::asynchronous(&[], HostValueType::I32),
        OperationSchema::synchronous(&[], HostValueType::String),
        OperationSchema::synchronous(&[], HostValueType::I32),
        OperationSchema::synchronous(&[], HostValueType::I32),
        OperationSchema::synchronous(&[], HostValueType::I32),
        OperationSchema::synchronous(&[], HostValueType::Unit),
        OperationSchema::synchronous(&terminal_position_arguments, HostValueType::Unit),
        OperationSchema::synchronous(&terminal_visibility_arguments, HostValueType::Unit),
        OperationSchema::synchronous(&terminal_position_arguments, HostValueType::Unit),
        OperationSchema::synchronous(&terminal_write_at_arguments, HostValueType::Unit),
        OperationSchema::synchronous(&terminal_fill_arguments, HostValueType::Unit),
        OperationSchema::synchronous(&[], HostValueType::I32),
        OperationSchema::synchronous(&[], HostValueType::I32),
        OperationSchema::synchronous(&[], HostValueType::I32),
        OperationSchema::synchronous(&[], HostValueType::I32),
        OperationSchema::asynchronous(&submitted_line_arguments, HostValueType::I32),
        OperationSchema::synchronous(&terminal_char_arguments, HostValueType::Unit),
        OperationSchema::synchronous(&terminal_char_at_arguments, HostValueType::Unit),
        OperationSchema::synchronous(&terminal_range_arguments, HostValueType::Unit),
        OperationSchema::synchronous(&terminal_range_at_arguments, HostValueType::Unit),
    ];
    let stdio_operations = [
        OperationSchema::asynchronous(&[], HostValueType::String),
        OperationSchema::synchronous(&string_argument, HostValueType::Unit),
        OperationSchema::synchronous(&string_argument, HostValueType::Unit),
    ];
    let filesystem_operations = [
        OperationSchema::synchronous(&string_argument, HostValueType::I32),
        OperationSchema::synchronous(&string_argument, HostValueType::String),
        OperationSchema::synchronous(&string_argument, HostValueType::String),
        OperationSchema::synchronous(&two_string_arguments, HostValueType::I32),
        OperationSchema::synchronous(&string_argument, HostValueType::I32),
        OperationSchema::synchronous(&string_argument, HostValueType::I32),
        OperationSchema::synchronous(&two_string_arguments, HostValueType::I32),
        OperationSchema::synchronous(&two_string_arguments, HostValueType::I32),
    ];
    let process_operations = [
        OperationSchema::asynchronous(&process_arguments, HostValueType::I32),
        OperationSchema::synchronous(&[], HostValueType::String),
        OperationSchema::synchronous(&process_exit_arguments, HostValueType::Unit),
        OperationSchema::asynchronous(&process_arguments, HostValueType::I32),
        OperationSchema::asynchronous(&process_arguments, HostValueType::I32),
        OperationSchema::asynchronous(&process_arguments, HostValueType::I32),
        OperationSchema::synchronous(&[], HostValueType::I32),
        OperationSchema::synchronous(&process_exit_arguments, HostValueType::I32),
        OperationSchema::synchronous(&process_exit_arguments, HostValueType::Bool),
        OperationSchema::synchronous(&process_exit_arguments, HostValueType::String),
        OperationSchema::synchronous(&string_argument, HostValueType::Bool),
        OperationSchema::synchronous(&string_argument, HostValueType::I32),
        OperationSchema::synchronous(
            &[HostValueType::I32, HostValueType::ByteArray],
            HostValueType::Bool,
        ),
        OperationSchema::asynchronous(&[HostValueType::Bool], HostValueType::ByteArray),
        OperationSchema::synchronous(&[], HostValueType::I32),
        OperationSchema::synchronous(&[], HostValueType::String),
        OperationSchema::synchronous(&[], HostValueType::String),
        OperationSchema::synchronous(&process_exit_arguments, HostValueType::Bool),
        OperationSchema::synchronous(&[], HostValueType::Bool),
    ];
    let compiler_operations = [
        OperationSchema::asynchronous(&compiler_arguments, HostValueType::I32),
        OperationSchema::synchronous(&[], HostValueType::String),
    ];
    let compiler_v2_operations = [OperationSchema::asynchronous(
        &compiler_arguments,
        HostValueType::String,
    )];
    let redstone_operations = [
        OperationSchema::synchronous(&redstone_side_argument, HostValueType::I32),
        OperationSchema::asynchronous(&redstone_side_argument, HostValueType::I32),
        OperationSchema::asynchronous(&redstone_wait_arguments, HostValueType::I32),
        OperationSchema::asynchronous(&redstone_wait_arguments, HostValueType::I32),
        OperationSchema::asynchronous(&redstone_wait_arguments, HostValueType::I32),
        OperationSchema::synchronous(&[], HostValueType::I32),
        OperationSchema::asynchronous_last_write_wins(
            &redstone_output_arguments,
            HostValueType::Unit,
            crate::HostMergeGroup::new(REDSTONE_MERGE_GROUP),
            HostMergeEntrySource::ArgumentPair { key: 0, value: 1 },
        ),
        OperationSchema::asynchronous_last_write_wins(
            &redstone_outputs_argument,
            HostValueType::Unit,
            crate::HostMergeGroup::new(REDSTONE_MERGE_GROUP),
            HostMergeEntrySource::PackedFields {
                argument: 0,
                width: 5,
                count: 6,
            },
        ),
    ];
    let sound_operations = [OperationSchema::asynchronous(
        &sound_beep_arguments,
        HostValueType::Bool,
    )];
    let timer_operations = [OperationSchema::asynchronous(
        &timer_sleep_arguments,
        HostValueType::Unit,
    )];
    let addon_operations = addon_bindings
        .iter()
        .map(|binding| {
            binding
                .operations()
                .iter()
                .map(|operation| OperationSchema {
                    arguments: operation.arguments(),
                    result: operation.result(),
                    asynchronous: operation.asynchronous(),
                    merge: operation.merge(),
                    result_record: operation.result_record(),
                })
                .collect::<Box<[_]>>()
        })
        .collect::<Box<[_]>>();
    let filesystem_v2_operations = guest_filesystem::operations();
    let mut bindings = Vec::with_capacity(addon_bindings.len() + 10);
    for (index, binding) in addon_bindings.iter().enumerate() {
        bindings.push(CapabilityBinding::new(
            binding.namespace(),
            binding.name(),
            binding.abi_major(),
            binding.abi_minor(),
            &addon_operations[index],
        ));
    }
    bindings.push(CapabilityBinding::new(
        TERMINAL_NAMESPACE,
        TERMINAL_NAME,
        RAW_TERMINAL_ABI_MAJOR,
        3,
        &raw_terminal_operations,
    ));
    bindings.push(CapabilityBinding::new(
        TERMINAL_NAMESPACE,
        STDIO_NAME,
        STDIO_ABI_MAJOR,
        0,
        &stdio_operations,
    ));
    bindings.push(CapabilityBinding::new(
        TERMINAL_NAMESPACE,
        FILESYSTEM_NAME,
        FILESYSTEM_ABI_MAJOR,
        0,
        &filesystem_operations,
    ));
    bindings.push(CapabilityBinding::new(
        TERMINAL_NAMESPACE,
        FILESYSTEM_NAME,
        FILESYSTEM_V2_ABI_MAJOR,
        0,
        &filesystem_v2_operations,
    ));
    bindings.push(CapabilityBinding::new(
        TERMINAL_NAMESPACE,
        PROCESS_NAME,
        PROCESS_ABI_MAJOR,
        PROCESS_ABI_MINOR,
        &process_operations[..3],
    ));
    bindings.push(CapabilityBinding::new(
        TERMINAL_NAMESPACE,
        PROCESS_NAME,
        PROCESS_V3_ABI_MAJOR,
        0,
        &process_operations[..4],
    ));
    bindings.push(CapabilityBinding::new(
        TERMINAL_NAMESPACE,
        PROCESS_NAME,
        4,
        0,
        &process_operations,
    ));
    bindings.push(CapabilityBinding::new(
        TERMINAL_NAMESPACE,
        COMPILER_NAME,
        COMPILER_ABI_MAJOR,
        COMPILER_ABI_MINOR,
        &compiler_operations,
    ));
    bindings.push(CapabilityBinding::new(
        TERMINAL_NAMESPACE,
        COMPILER_NAME,
        COMPILER_V2_ABI_MAJOR,
        0,
        &compiler_v2_operations,
    ));
    bindings.push(CapabilityBinding::new(
        TERMINAL_NAMESPACE,
        REDSTONE_NAME,
        REDSTONE_ABI_MAJOR,
        REDSTONE_ABI_MINOR,
        &redstone_operations,
    ));
    bindings.push(CapabilityBinding::new(
        TERMINAL_NAMESPACE,
        SOUND_NAME,
        SOUND_ABI_MAJOR,
        SOUND_ABI_MINOR,
        &sound_operations,
    ));
    bindings.push(CapabilityBinding::new(
        TERMINAL_NAMESPACE,
        TIMER_NAME,
        TIMER_ABI_MAJOR,
        TIMER_ABI_MINOR,
        &timer_operations,
    ));
    let session = Session::admit_untraced(artifact, profile, &bindings)?;
    #[cfg(feature = "baseline-jit")]
    let session = {
        let mut session = session;
        session.enable_jit();
        session
    };
    Ok(session)
}

fn is_raw_terminal(request: HostRequestView<'_>) -> bool {
    request.namespace() == TERMINAL_NAMESPACE
        && request.name() == TERMINAL_NAME
        && request.abi_major() == RAW_TERMINAL_ABI_MAJOR
}

fn is_stdio(request: HostRequestView<'_>) -> bool {
    request.namespace() == TERMINAL_NAMESPACE
        && request.name() == STDIO_NAME
        && request.abi_major() == STDIO_ABI_MAJOR
}

fn is_filesystem(request: HostRequestView<'_>) -> bool {
    request.namespace() == TERMINAL_NAMESPACE
        && request.name() == FILESYSTEM_NAME
        && matches!(
            request.abi_major(),
            FILESYSTEM_ABI_MAJOR | FILESYSTEM_V2_ABI_MAJOR
        )
}

fn is_process(request: HostRequestView<'_>) -> bool {
    request.namespace() == TERMINAL_NAMESPACE
        && request.name() == PROCESS_NAME
        && matches!(
            request.abi_major(),
            PROCESS_ABI_MAJOR | PROCESS_V3_ABI_MAJOR | 4
        )
}

fn is_compiler(request: HostRequestView<'_>) -> bool {
    request.namespace() == TERMINAL_NAMESPACE
        && request.name() == COMPILER_NAME
        && matches!(
            request.abi_major(),
            COMPILER_ABI_MAJOR | COMPILER_V2_ABI_MAJOR
        )
}

fn is_redstone(request: HostRequestView<'_>) -> bool {
    request.namespace() == TERMINAL_NAMESPACE
        && request.name() == REDSTONE_NAME
        && request.abi_major() == REDSTONE_ABI_MAJOR
}

fn is_sound(request: HostRequestView<'_>) -> bool {
    request.namespace() == TERMINAL_NAMESPACE
        && request.name() == SOUND_NAME
        && request.abi_major() == SOUND_ABI_MAJOR
}

fn is_timer(request: HostRequestView<'_>) -> bool {
    request.namespace() == TERMINAL_NAMESPACE
        && request.name() == TIMER_NAME
        && request.abi_major() == TIMER_ABI_MAJOR
}

fn is_redstone_local(request: HostRequestView<'_>) -> bool {
    is_redstone(request) && request.operation() <= 5
}

fn copy_redstone_request(request: HostRequestView<'_>) -> Result<TerminalRequest, ComputerError> {
    let integer = |index| match request.arguments().get(index) {
        Some(HostValueView::I32(value)) => Ok(value),
        _ => Err(ComputerError::InvalidRedstoneRequest),
    };
    let side = |index| {
        let value =
            u8::try_from(integer(index)?).map_err(|_| ComputerError::InvalidRedstoneRequest)?;
        if value < crate::redstone::SIDE_COUNT {
            Ok(value)
        } else {
            Err(ComputerError::InvalidRedstoneRequest)
        }
    };
    let signal = |index| {
        let value =
            u8::try_from(integer(index)?).map_err(|_| ComputerError::InvalidRedstoneRequest)?;
        if value <= 15 {
            Ok(value)
        } else {
            Err(ComputerError::InvalidRedstoneRequest)
        }
    };
    let operation = match (
        request.operation(),
        request.asynchronous(),
        request.arguments().len(),
    ) {
        (0, false, 1) => RedstoneOperation::Input(side(0)?),
        (1, true, 1) => RedstoneOperation::AwaitChange(side(0)?),
        (2, true, 2) => RedstoneOperation::AwaitExact(side(0)?, signal(1)?),
        (3, true, 2) => RedstoneOperation::AwaitAtLeast(side(0)?, signal(1)?),
        (4, true, 2) => RedstoneOperation::AwaitAtMost(side(0)?, signal(1)?),
        (5, false, 0) => RedstoneOperation::Outputs,
        _ => return Err(ComputerError::InvalidRedstoneRequest),
    };
    Ok(TerminalRequest::Redstone {
        task: request.task_id(),
        id: request.id(),
        operation,
    })
}

fn redstone_request_error(_: RedstoneError) -> ComputerError {
    ComputerError::InvalidRedstoneRequest
}

fn copy_process_request(request: HostRequestView<'_>) -> Result<TerminalRequest, ComputerError> {
    let arguments = request.arguments();
    let operation = match (request.operation(), request.asynchronous(), arguments.len()) {
        (operation @ (0 | 3 | 4 | 5), true, 2) => {
            let Some(HostValueView::String(path)) = arguments.get(0) else {
                return Err(ComputerError::InvalidProcessRequest);
            };
            let Some(HostValueView::String(encoded_args)) = arguments.get(1) else {
                return Err(ComputerError::InvalidProcessRequest);
            };
            ProcessOperation::Run {
                path: path.to_vec(),
                encoded_args: encoded_args.into(),
                replace: operation == 3,
                mode: operation,
            }
        }
        (6.., _, _) if request.abi_major() == 4 => ProcessOperation::Local(local::decode(request)?),
        (1, false, 0) => ProcessOperation::TakeFailureDiagnostic,
        (2, false, 1) => match arguments.get(0) {
            Some(HostValueView::I32(code)) => ProcessOperation::Exit(code),
            _ => return Err(ComputerError::InvalidProcessRequest),
        },
        _ => return Err(ComputerError::InvalidProcessRequest),
    };
    Ok(TerminalRequest::Process {
        task: request.task_id(),
        id: request.id(),
        operation,
    })
}

fn copy_compiler_request(request: HostRequestView<'_>) -> Result<TerminalRequest, ComputerError> {
    let arguments = request.arguments();
    let operation = match (request.operation(), request.asynchronous(), arguments.len()) {
        (0, true, 2) => {
            let Some(HostValueView::String(source)) = arguments.get(0) else {
                return Err(ComputerError::InvalidCompilerRequest);
            };
            let Some(HostValueView::String(output)) = arguments.get(1) else {
                return Err(ComputerError::InvalidCompilerRequest);
            };
            CompilerOperation::Compile(source.to_vec(), output.to_vec())
        }
        (1, false, 0) if request.abi_major() == COMPILER_ABI_MAJOR => {
            CompilerOperation::Diagnostics
        }
        _ => return Err(ComputerError::InvalidCompilerRequest),
    };
    Ok(TerminalRequest::Compiler {
        task: request.task_id(),
        id: request.id(),
        operation,
    })
}

fn format_failure_stack(
    artifact: &VerifiedArtifact,
    stack: crate::execution::FailureStack,
) -> String {
    let decoded = artifact.decoded();
    let mut message = String::new();
    let mut shown = 0;
    for source in &stack.frames[..stack.length] {
        let mut line = format!(
            "at bytecode (module {}, block {}, instruction {})",
            source.module, source.block, source.instruction
        );
        if let Some(module) = decoded.modules.get(source.module as usize) {
            let first_block: usize = decoded.modules[..source.module as usize]
                .iter()
                .map(|module| module.blocks.len())
                .sum();
            let block = (source.block as usize).checked_sub(first_block);
            let function = module
                .functions
                .get(source.function as usize)
                .and_then(|function| module.strings.get(function.name as usize))
                .map(|name| diagnostic_component(name.slice(&decoded.bytes)))
                .unwrap_or_else(|| "bytecode".to_owned());
            let entry = block.and_then(|block| {
                let end = module.debug.partition_point(|entry| {
                    (entry.function.0, entry.block.0 as usize, entry.instruction)
                        <= (source.function, block, source.instruction)
                });
                end.checked_sub(1)
                    .and_then(|index| module.debug.get(index))
                    .filter(|entry| {
                        entry.function.0 == source.function && entry.block.0 as usize == block
                    })
            });
            line = if let Some(entry) = entry {
                let path = diagnostic_component(entry.source_path.slice(&decoded.bytes));
                if let Some((line, column)) = entry.source_position {
                    format!("at {function} ({path}:{line}:{column})")
                } else {
                    format!(
                        "at {function} ({path}, UTF-16 offset {})",
                        entry.start_utf16
                    )
                }
            } else {
                format!(
                    "at {function} (module {}, block {}, instruction {})",
                    source.module,
                    block.unwrap_or(source.block as usize),
                    source.instruction
                )
            };
        }
        // Reserve room for an explicit truncation marker; wire and host storage remain bounded.
        if message.len() + line.len() > 3500 {
            break;
        }
        if !message.is_empty() {
            message.push('\n');
        }
        message.push_str(&line);
        shown += 1;
    }
    let omitted = stack.omitted + stack.length - shown;
    if omitted > 0 {
        message.push_str(&format!("\n... {omitted} frames omitted"));
    }
    if stack.length == 0 {
        message.push_str("Stack trace unavailable");
    }
    message
}

fn diagnostic_component(bytes: &[u8]) -> String {
    let value = std::str::from_utf8(bytes).unwrap_or("?");
    let mut chars = value.chars();
    let mut result: String = chars
        .by_ref()
        .take(192)
        .map(|ch| if ch.is_control() { '?' } else { ch })
        .collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

fn bounded_utf16(value: &str, maximum_code_units: usize) -> Box<[u16]> {
    let mut units = Vec::new();
    for scalar in value.chars() {
        let required = scalar.len_utf16();
        if units.len().saturating_add(required) > maximum_code_units {
            break;
        }
        let mut encoded = [0_u16; 2];
        units.extend_from_slice(scalar.encode_utf16(&mut encoded));
    }
    units.into_boxed_slice()
}

fn process_filesystem_reason(error: FileSystemError) -> ProcessFailureReason {
    match error {
        FileSystemError::InvalidPath => ProcessFailureReason::InvalidPath,
        FileSystemError::NotFound => ProcessFailureReason::NotFound,
        FileSystemError::PermissionDenied | FileSystemError::ReadOnly => {
            ProcessFailureReason::AccessDenied
        }
        FileSystemError::NotExecutable
        | FileSystemError::IsDirectory
        | FileSystemError::NotDirectory => ProcessFailureReason::NotExecutable,
        FileSystemError::QuotaExceeded => ProcessFailureReason::LimitExceeded,
        FileSystemError::AlreadyExists
        | FileSystemError::NotEmpty
        | FileSystemError::StaleHandle
        | FileSystemError::Busy
        | FileSystemError::StorageFaulted
        | FileSystemError::Closed => ProcessFailureReason::IoFailure,
    }
}

fn process_filesystem_diagnostic(error: FileSystemError, path: &str) -> String {
    match error {
        FileSystemError::InvalidPath => format!("invalid path: {path}"),
        FileSystemError::NotFound => format!("not found: {path}"),
        FileSystemError::PermissionDenied | FileSystemError::ReadOnly => {
            format!("access denied: {path}")
        }
        FileSystemError::NotExecutable
        | FileSystemError::IsDirectory
        | FileSystemError::NotDirectory => format!("not executable: {path}"),
        FileSystemError::QuotaExceeded => "filesystem quota exceeded".to_owned(),
        FileSystemError::AlreadyExists
        | FileSystemError::NotEmpty
        | FileSystemError::StaleHandle
        | FileSystemError::Busy
        | FileSystemError::StorageFaulted
        | FileSystemError::Closed => format!("filesystem I/O failed: {path}"),
    }
}

fn decode_process_arguments(
    encoded: &[u16],
    limits: ProcessLimits,
) -> Result<Box<[Box<[u16]>]>, &'static str> {
    let read_u32 = |offset: usize| {
        let low = *encoded.get(offset)? as u32;
        let high = *encoded.get(offset + 1)? as u32;
        Some(low | (high << 16))
    };
    let count = read_u32(0).ok_or("invalid argument encoding")?;
    if count > limits.arguments.maximum_count {
        return Err("argument count limit exceeded");
    }
    let mut offset = 2_usize;
    let mut total = 0_usize;
    let mut arguments = Vec::new();
    arguments
        .try_reserve_exact(count as usize)
        .map_err(|_| "argument allocation failed")?;
    for _ in 0..count {
        let length = usize::try_from(read_u32(offset).ok_or("invalid argument encoding")?)
            .map_err(|_| "argument length exceeds host limits")?;
        offset = offset.checked_add(2).ok_or("argument encoding overflow")?;
        if length > limits.arguments.maximum_utf16_code_units {
            return Err("per-argument UTF-16 limit exceeded");
        }
        total = total
            .checked_add(length)
            .ok_or("argument length overflow")?;
        if total > limits.arguments.maximum_total_utf16_code_units {
            return Err("total argument UTF-16 limit exceeded");
        }
        let end = offset
            .checked_add(length)
            .ok_or("argument encoding overflow")?;
        let value = encoded
            .get(offset..end)
            .ok_or("invalid argument encoding")?;
        arguments.push(value.into());
        offset = end;
    }
    if offset != encoded.len() {
        return Err("trailing argument data");
    }
    Ok(arguments.into_boxed_slice())
}

fn copy_filesystem_request(request: HostRequestView<'_>) -> Result<TerminalRequest, ComputerError> {
    if request.asynchronous() {
        return Err(ComputerError::InvalidFileSystemRequest);
    }
    let string = |index| match request.arguments().get(index) {
        Some(HostValueView::String(units)) => Ok(units.to_vec()),
        _ => Err(ComputerError::InvalidFileSystemRequest),
    };
    let operation = match (request.operation(), request.arguments().len()) {
        (0, 1) => FileSystemOperation::Stat(string(0)?),
        (1, 1) => FileSystemOperation::List(string(0)?),
        (2, 1) => FileSystemOperation::ReadText(string(0)?),
        (3, 2) => FileSystemOperation::WriteText(string(0)?, string(1)?),
        (4, 1) => FileSystemOperation::CreateDirectory(string(0)?),
        (5, 1) => FileSystemOperation::Remove(string(0)?),
        (6, 2) => FileSystemOperation::Rename(string(0)?, string(1)?),
        (7, 2) => FileSystemOperation::CopyExecutable(string(0)?, string(1)?),
        _ => return Err(ComputerError::InvalidFileSystemRequest),
    };
    Ok(TerminalRequest::FileSystem {
        task: request.task_id(),
        id: request.id(),
        operation,
    })
}

fn status_code(result: Result<(), FileSystemError>) -> i32 {
    result.map_or_else(filesystem_error_code, |()| 0)
}

fn filesystem_error_code(error: FileSystemError) -> i32 {
    -(match error {
        FileSystemError::InvalidPath => 1,
        FileSystemError::NotFound => 2,
        FileSystemError::AlreadyExists => 3,
        FileSystemError::NotDirectory => 4,
        FileSystemError::IsDirectory => 5,
        FileSystemError::NotEmpty => 6,
        FileSystemError::ReadOnly => 7,
        FileSystemError::PermissionDenied => 8,
        FileSystemError::StaleHandle => 9,
        FileSystemError::QuotaExceeded => 10,
        FileSystemError::Busy => 11,
        FileSystemError::StorageFaulted => 12,
        FileSystemError::Closed => 13,
        FileSystemError::NotExecutable => 14,
    })
}

fn filesystem_failure(error: FileSystemError) -> HostResponse<'static> {
    HostResponse::Failure(HostFailure::new(
        HostFailureKind::InputOutput,
        match error {
            FileSystemError::InvalidPath => "Invalid filesystem path",
            FileSystemError::NotFound => "Filesystem entry was not found",
            FileSystemError::AlreadyExists => "Filesystem entry already exists",
            FileSystemError::NotDirectory => "Filesystem entry is not a directory",
            FileSystemError::IsDirectory => "Filesystem entry is a directory",
            FileSystemError::NotEmpty => "Directory is not empty",
            FileSystemError::ReadOnly => "Filesystem entry is read-only",
            FileSystemError::PermissionDenied => "Filesystem permission was denied",
            FileSystemError::StaleHandle => "Filesystem handle is stale",
            FileSystemError::QuotaExceeded => "Filesystem quota was exceeded",
            FileSystemError::Busy => "Filesystem is busy",
            FileSystemError::StorageFaulted => "Filesystem storage faulted",
            FileSystemError::Closed => "Filesystem is closed",
            FileSystemError::NotExecutable => "Filesystem entry is not executable",
        },
    ))
}

fn copy_raw_terminal_request(
    request: HostRequestView<'_>,
) -> Result<TerminalRequest, ComputerError> {
    let integer = |index| match request.arguments().get(index) {
        Some(HostValueView::I32(value)) => Ok(value),
        _ => Err(ComputerError::InvalidTerminalRequest),
    };
    let operation = match request.operation() {
        0 if !request.asynchronous() && request.arguments().len() == 1 => {
            let Some(HostValueView::String(units)) = request.arguments().get(0) else {
                return Err(ComputerError::InvalidTerminalRequest);
            };
            RawTerminalOperation::Write(units.to_vec())
        }
        1 if !request.asynchronous() && request.arguments().is_empty() => {
            RawTerminalOperation::ErasePrevious
        }
        2 if !request.asynchronous() && request.arguments().is_empty() => {
            RawTerminalOperation::Clear
        }
        3 if request.asynchronous() && request.arguments().is_empty() => {
            RawTerminalOperation::AwaitEvent
        }
        4 if !request.asynchronous() && request.arguments().is_empty() => {
            RawTerminalOperation::EventText
        }
        5 if !request.asynchronous() && request.arguments().is_empty() => {
            RawTerminalOperation::EventKey
        }
        6 if !request.asynchronous() && request.arguments().is_empty() => {
            RawTerminalOperation::EventAction
        }
        7 if !request.asynchronous() && request.arguments().is_empty() => {
            RawTerminalOperation::EventModifiers
        }
        8 if !request.asynchronous() && request.arguments().is_empty() => {
            RawTerminalOperation::FinishEvent
        }
        9 if !request.asynchronous() && request.arguments().len() == 2 => {
            RawTerminalOperation::SetCursor {
                x: integer(0)?,
                y: integer(1)?,
            }
        }
        10 if !request.asynchronous() && request.arguments().len() == 1 => {
            let Some(HostValueView::Bool(visible)) = request.arguments().get(0) else {
                return Err(ComputerError::InvalidTerminalRequest);
            };
            RawTerminalOperation::SetCursorVisible(visible)
        }
        11 if !request.asynchronous() && request.arguments().len() == 2 => {
            RawTerminalOperation::SetColors {
                foreground: integer(0)?,
                background: integer(1)?,
            }
        }
        12 if !request.asynchronous() && request.arguments().len() == 3 => {
            let Some(HostValueView::String(units)) = request.arguments().get(2) else {
                return Err(ComputerError::InvalidTerminalRequest);
            };
            RawTerminalOperation::WriteAt {
                x: integer(0)?,
                y: integer(1)?,
                units: units.to_vec(),
            }
        }
        13 if !request.asynchronous() && request.arguments().len() == 5 => {
            let Some(HostValueView::Char(character)) = request.arguments().get(4) else {
                return Err(ComputerError::InvalidTerminalRequest);
            };
            RawTerminalOperation::Fill {
                x: integer(0)?,
                y: integer(1)?,
                width: integer(2)?,
                height: integer(3)?,
                character,
            }
        }
        14 if !request.asynchronous() && request.arguments().is_empty() => {
            RawTerminalOperation::CursorX
        }
        16 if !request.asynchronous() && request.arguments().is_empty() => {
            RawTerminalOperation::Width
        }
        17 if !request.asynchronous() && request.arguments().is_empty() => {
            RawTerminalOperation::Height
        }
        15 if !request.asynchronous() && request.arguments().is_empty() => {
            RawTerminalOperation::CursorY
        }
        18 if request.asynchronous() && request.arguments().len() == 1 => {
            let limit = integer(0)?;
            if limit < 0 {
                return Err(ComputerError::InvalidTerminalRequest);
            }
            RawTerminalOperation::AwaitSubmittedLineEvent
        }
        19 if !request.asynchronous() && request.arguments().len() == 1 => {
            let Some(HostValueView::Char(character)) = request.arguments().get(0) else {
                return Err(ComputerError::InvalidTerminalRequest);
            };
            RawTerminalOperation::WriteChar(character)
        }
        20 if !request.asynchronous() && request.arguments().len() == 3 => {
            let Some(HostValueView::Char(character)) = request.arguments().get(2) else {
                return Err(ComputerError::InvalidTerminalRequest);
            };
            RawTerminalOperation::WriteCharAt {
                x: integer(0)?,
                y: integer(1)?,
                character,
            }
        }
        21 if !request.asynchronous() && request.arguments().len() == 3 => {
            let Some(HostValueView::String(units)) = request.arguments().get(0) else {
                return Err(ComputerError::InvalidTerminalRequest);
            };
            RawTerminalOperation::Write(units.to_vec())
        }
        22 if !request.asynchronous() && request.arguments().len() == 5 => {
            let Some(HostValueView::String(units)) = request.arguments().get(2) else {
                return Err(ComputerError::InvalidTerminalRequest);
            };
            RawTerminalOperation::WriteAt {
                x: integer(0)?,
                y: integer(1)?,
                units: units.to_vec(),
            }
        }
        _ => return Err(ComputerError::InvalidTerminalRequest),
    };
    Ok(TerminalRequest::Raw {
        task: request.task_id(),
        id: request.id(),
        operation,
    })
}

fn copy_stdio_request(request: HostRequestView<'_>) -> Result<TerminalRequest, ComputerError> {
    let string = || match request.arguments().get(0) {
        Some(HostValueView::String(units)) if request.arguments().len() == 1 => Ok(units.to_vec()),
        _ => Err(ComputerError::InvalidStdioRequest),
    };
    let operation = match request.operation() {
        0 if request.asynchronous() && request.arguments().is_empty() => StdioOperation::ReadLine,
        1 if !request.asynchronous() => StdioOperation::Write(string()?),
        2 if !request.asynchronous() => StdioOperation::WriteError(string()?),
        _ => return Err(ComputerError::InvalidStdioRequest),
    };
    Ok(TerminalRequest::Stdio {
        task: request.task_id(),
        id: request.id(),
        operation,
    })
}

fn stdio_ownership_failure(_: InputOwnershipError) -> HostResponse<'static> {
    HostResponse::Failure(HostFailure::new(
        HostFailureKind::Unavailable,
        "Terminal input is already owned by another process",
    ))
}

fn stdio_stream_failure(_: StandardStreamError) -> HostResponse<'static> {
    HostResponse::Failure(HostFailure::new(
        HostFailureKind::InputOutput,
        "Terminal stream operation failed",
    ))
}

fn terminal_position(x: i32, y: i32) -> Result<TerminalPosition, ComputerError> {
    let x = u16::try_from(x).map_err(|_| ComputerError::InvalidTerminalRequest)?;
    let y = u16::try_from(y).map_err(|_| ComputerError::InvalidTerminalRequest)?;
    TerminalPosition::new(x, y).map_err(|_| ComputerError::InvalidTerminalRequest)
}

fn terminal_rectangle(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> Result<TerminalRectangle, ComputerError> {
    let x = u16::try_from(x).map_err(|_| ComputerError::InvalidTerminalRequest)?;
    let y = u16::try_from(y).map_err(|_| ComputerError::InvalidTerminalRequest)?;
    let width = u16::try_from(width).map_err(|_| ComputerError::InvalidTerminalRequest)?;
    let height = u16::try_from(height).map_err(|_| ComputerError::InvalidTerminalRequest)?;
    TerminalRectangle::new(x, y, width, height).map_err(|_| ComputerError::InvalidTerminalRequest)
}

fn copy_external_request(
    request: HostRequestView<'_>,
) -> Result<ComputerHostRequest, ComputerError> {
    if is_redstone(request) {
        let integer = |index| match request.arguments().get(index) {
            Some(HostValueView::I32(value)) => Ok(value),
            _ => Err(ComputerError::InvalidRedstoneRequest),
        };
        match (
            request.operation(),
            request.asynchronous(),
            request.arguments().len(),
        ) {
            (6, true, 2) if (0..6).contains(&integer(0)?) && (0..32).contains(&integer(1)?) => {}
            (7, true, 1) if (integer(0)? as u32) & !crate::redstone::REGISTER_MASK == 0 => {}
            _ => return Err(ComputerError::InvalidRedstoneRequest),
        }
    }
    if is_sound(request) {
        let integer = |index| match request.arguments().get(index) {
            Some(HostValueView::I32(value)) => Ok(value),
            _ => Err(ComputerError::InvalidSoundRequest),
        };
        match (
            request.operation(),
            request.asynchronous(),
            request.arguments().len(),
        ) {
            (0, true, 2)
                if (SOUND_MINIMUM_NOTE..=SOUND_MAXIMUM_NOTE).contains(&integer(0)?)
                    && (SOUND_MINIMUM_VOLUME..=SOUND_MAXIMUM_VOLUME).contains(&integer(1)?) => {}
            _ => return Err(ComputerError::InvalidSoundRequest),
        }
    }
    if is_timer(request) {
        let duration = match request.arguments().get(0) {
            Some(HostValueView::I32(value)) => value,
            _ => return Err(ComputerError::InvalidTimerRequest),
        };
        match (
            request.operation(),
            request.asynchronous(),
            request.arguments().len(),
        ) {
            (0, true, 1) if duration >= 0 => {}
            _ => return Err(ComputerError::InvalidTimerRequest),
        }
    }
    Ok(copy_host_request(request))
}

fn copy_host_request(request: HostRequestView<'_>) -> ComputerHostRequest {
    let arguments = (0..request.arguments().len())
        .filter_map(|index| request.arguments().get(index).map(copy_value))
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let merge = match request.merge_schema() {
        HostMergeSchema::Ordinary => ComputerHostMerge::Ordinary,
        HostMergeSchema::LastWriteWins { group, source } => {
            let scalar = |argument: u16| match request.arguments().get(usize::from(argument)) {
                Some(HostValueView::I32(value)) => value as u32,
                _ => unreachable!("merge schemas are validated during capability admission"),
            };
            let entries = match source {
                HostMergeEntrySource::ArgumentPair { key, value } => vec![ComputerHostMergeEntry {
                    key: scalar(key),
                    value: scalar(value),
                }],
                HostMergeEntrySource::PackedFields {
                    argument,
                    width,
                    count,
                } => {
                    let packed = scalar(argument);
                    let mask = if width == 32 {
                        u32::MAX
                    } else {
                        (1_u32 << width) - 1
                    };
                    (0..count)
                        .map(|key| ComputerHostMergeEntry {
                            key: u32::from(key),
                            value: (packed >> (u32::from(key) * u32::from(width))) & mask,
                        })
                        .collect()
                }
            };
            ComputerHostMerge::LastWriteWins {
                group: group.value(),
                entries: entries.into_boxed_slice(),
            }
        }
    };
    ComputerHostRequest {
        scope: 0,
        task_id: request.task_id().get(),
        id: request.id().get(),
        namespace: request.namespace().into(),
        name: request.name().into(),
        abi_major: request.abi_major(),
        abi_minor: request.abi_minor(),
        operation: request.operation(),
        arguments,
        merge,
    }
}

fn copy_value(value: HostValueView<'_>) -> ComputerValue {
    match value {
        HostValueView::I32(value) => ComputerValue::I32(value),
        HostValueView::I64(value) => ComputerValue::I64(value),
        HostValueView::F32(value) => ComputerValue::F32(value),
        HostValueView::F64(value) => ComputerValue::F64(value),
        HostValueView::Bool(value) => ComputerValue::Bool(value),
        HostValueView::Char(value) => ComputerValue::Char(value),
        HostValueView::String(value) => ComputerValue::String(value.into()),
        HostValueView::ByteArray(value) => ComputerValue::ByteArray(value.into()),
    }
}

fn file_metadata(metadata: crate::NodeMetadata) -> ComputerFileMetadata {
    ComputerFileMetadata {
        kind: match metadata.kind {
            NodeKind::File => ComputerFileKind::File,
            NodeKind::Directory => ComputerFileKind::Directory,
        },
        logical_size: metadata.logical_size,
        generation: metadata.generation,
        executable: metadata.executable,
    }
}

fn child_path(
    parent: &VirtualPath,
    name: &str,
    limits: &FileSystemLimits,
) -> Result<VirtualPath, FileSystemError> {
    let path = if parent.components().len() == 0 {
        format!("/{name}")
    } else {
        format!("{parent}/{name}")
    };
    VirtualPath::parse_utf8(&path, limits)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use sha2::{Digest, Sha256};

    use super::*;
    use crate::stdio::{InputOwner, InputOwnershipError};
    use crate::{
        ComputerId, FileCapability, FileRights, FileSystemError, FileSystemLimits,
        ProcessFailureReason, ProcessLimits, SystemImage, TaskId, TerminalKey, TerminalKeyEvent,
        TerminalModifiers, VirtualPath, WorldFileSystemStore,
    };

    #[test]
    fn resource_snapshot_reports_owned_capacity_and_cumulative_execution() {
        let execution_profile = profile();
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::two_block_artifact(1, 1),
            execution_profile.clone(),
            &[],
            &[],
        )
        .unwrap();

        let initial = computer.resource_snapshot();
        assert_eq!(
            u64::from(execution_profile.heap_bytes),
            initial.heap_capacity_bytes
        );
        assert!(initial.heap_used_bytes <= initial.heap_capacity_bytes);
        assert!(initial.mutable_execution_resident_bytes >= initial.heap_capacity_bytes);
        assert_eq!(0, initial.filesystem_logical_bytes);
        assert_eq!(
            FileSystemLimits::default().maximum_logical_bytes,
            initial.filesystem_logical_capacity_bytes
        );
        assert_eq!(1, initial.filesystem_nodes);
        assert_eq!(
            FileSystemLimits::default().maximum_nodes,
            initial.filesystem_node_capacity
        );
        assert!(!initial.counters_saturated);

        assert_eq!(None, halt(&mut computer));
        let completed = computer.resource_snapshot();
        assert!(completed.fixed_guest_units > initial.fixed_guest_units);
        assert!(completed.entered_blocks > initial.entered_blocks);
        assert!(completed.executed_instructions > initial.executed_instructions);
        assert_eq!(initial.heap_capacity_bytes, completed.heap_capacity_bytes);
    }

    #[test]
    fn resource_snapshot_counter_saturation_is_explicit() {
        let mut value = u64::MAX - 1;
        let mut saturated = false;

        add_counter(&mut value, 2, &mut saturated);

        assert_eq!(u64::MAX, value);
        assert!(saturated);
    }

    #[test]
    fn resource_snapshot_folds_retired_child_work_and_releases_its_memory() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        let child = crate::execution::fixtures::two_block_artifact(1, 1);
        let child_bytes = crate::test_encode::encode_artifact(child.decoded()).unwrap();
        filesystem
            .write_file(&owner, &path("/home/child", &limits), &child_bytes, true)
            .unwrap();
        let parent = crate::execution::fixtures::process_v2_run_artifact(
            &"/home/child".encode_utf16().collect::<Vec<_>>(),
            &[0, 0],
        );
        let execution_profile = profile();
        let mut computer = ComputerMachine::start_in_filesystem(
            parent,
            execution_profile.clone(),
            &[],
            &[],
            filesystem,
            owner,
        )
        .unwrap();
        while computer.sessions.len() == 1 {
            let before = computer.resource_snapshot().retired_instructions;
            let (outcome, retired) = computer
                .advance_with_retirement_count(64, 64, u32::MAX, 64)
                .unwrap();
            assert!(matches!(
                outcome,
                ComputerAdvanceOutcome::SliceExhausted
                    | ComputerAdvanceOutcome::ProcessEntered(_)
                    | ComputerAdvanceOutcome::ProcessReplaced { .. }
                    | ComputerAdvanceOutcome::ProcessExited(_)
            ));
            assert_eq!(
                retired,
                computer.resource_snapshot().retired_instructions - before
            );
        }
        let with_child = computer.resource_snapshot();
        assert_eq!(
            2 * u64::from(execution_profile.heap_bytes),
            with_child.heap_capacity_bytes
        );
        assert_eq!(
            child_bytes.len() as u64,
            with_child.filesystem_logical_bytes
        );
        assert_eq!(2, with_child.filesystem_nodes);

        while computer.sessions.len() == 2 {
            let before = computer.resource_snapshot();
            let (outcome, retired) = computer
                .advance_with_retirement_count(64, 64, u32::MAX, 1)
                .unwrap();
            assert!(matches!(
                outcome,
                ComputerAdvanceOutcome::SliceExhausted
                    | ComputerAdvanceOutcome::ProcessReplaced { .. }
                    | ComputerAdvanceOutcome::ProcessExited(_)
            ));
            let after = computer.resource_snapshot();
            assert!(after.executed_instructions >= before.executed_instructions);
            assert_eq!(
                retired,
                after.retired_instructions - before.retired_instructions
            );
            assert!(after.retired_instructions - before.retired_instructions <= 1);
        }
        let without_child = computer.resource_snapshot();
        assert_eq!(
            u64::from(execution_profile.heap_bytes),
            without_child.heap_capacity_bytes
        );
        assert!(without_child.executed_instructions >= with_child.executed_instructions);
        assert!(without_child.retired_instructions >= with_child.retired_instructions);
        assert!(
            without_child.mutable_execution_resident_bytes
                < with_child.mutable_execution_resident_bytes
        );
    }

    #[test]
    fn per_advance_retirement_count_preserves_saturated_lifetime_accounting() {
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::two_block_artifact(1, 1),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        computer.retired_execution.retired_instructions = u64::MAX - 1;
        let before = computer.resource_snapshot().retired_instructions;
        let (_, retired) = computer
            .advance_with_retirement_count(64, 64, u32::MAX, 64)
            .unwrap();
        assert_eq!(1, retired);
        assert_eq!(
            retired,
            computer
                .resource_snapshot()
                .retired_instructions
                .saturating_sub(before)
        );
        let before = computer.resource_snapshot().retired_instructions;
        let (_, retired) = computer
            .advance_with_retirement_count(64, 64, u32::MAX, 64)
            .unwrap();
        assert_eq!(0, retired);
        assert_eq!(
            retired,
            computer
                .resource_snapshot()
                .retired_instructions
                .saturating_sub(before)
        );
    }

    #[test]
    fn redstone_input_and_confirmed_output_are_rust_local_scalar_reads() {
        let mut input = ComputerMachine::start(
            crate::execution::fixtures::redstone_i32_artifact(0, false, &[2]),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        input
            .submit_redstone_input(1 << 2 | (11 << (6 + 2 * 4)))
            .unwrap();
        assert_eq!(Some(ComputerValue::I32(11)), halt(&mut input));

        let mut output = ComputerMachine::start(
            crate::execution::fixtures::redstone_i32_artifact(5, false, &[]),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        output.confirm_redstone_output(0x1234_5678).unwrap();
        assert_eq!(Some(ComputerValue::I32(0x1234_5678)), halt(&mut output));
    }

    #[test]
    fn redstone_conditional_wait_checks_current_level_before_registration() {
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::redstone_i32_artifact(2, true, &[0, 7]),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        computer.submit_redstone_input(1 | (7 << 6)).unwrap();

        assert_eq!(Some(ComputerValue::I32(7)), halt(&mut computer));
    }

    #[test]
    fn redstone_edge_wait_wakes_only_after_a_matching_side_change() {
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::redstone_i32_artifact(1, true, &[0]),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        assert!(matches!(
            computer.advance(64, 64, u32::MAX).unwrap(),
            ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_)
        ));
        computer.submit_redstone_input(2 | (3 << 10)).unwrap();
        assert!(matches!(
            computer.advance(64, 64, u32::MAX).unwrap(),
            ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_)
        ));
        computer
            .submit_redstone_input(1 | (9 << 6) | (3 << 10))
            .unwrap();

        assert_eq!(Some(ComputerValue::I32(9)), halt(&mut computer));
    }

    #[test]
    fn parked_redstone_wait_does_not_hide_an_external_request_from_another_task() {
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let addon = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::redstone_wait_and_external_request_artifact(),
            profile(),
            &[addon],
            &[],
        )
        .unwrap();

        assert!(matches!(
            computer.advance(64, 64, u32::MAX).unwrap(),
            ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_)
        ));
        let request = match computer.advance(64, 64, u32::MAX).unwrap() {
            ComputerAdvanceOutcome::HostRequestBatch(batch) => batch.requests[0].clone(),
            other => panic!("parked redstone wait hid external work: {other:?}"),
        };
        assert_eq!(("app", "entry"), (&*request.namespace, &*request.name));
        assert_ne!(TaskId::ROOT.get(), request.task_id);

        computer
            .resume_host_request_for(
                request.task_id,
                request.id,
                HostResponse::Success(HostValueInput::Unit),
            )
            .unwrap();
        computer.submit_redstone_input(1 | (13 << 6)).unwrap();
        assert_eq!(None, halt(&mut computer));
    }

    #[test]
    fn later_redstone_wait_is_armed_before_an_earlier_external_request() {
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let addon = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::external_request_then_redstone_wait_artifact(),
            profile(),
            &[addon],
            &[],
        )
        .unwrap();

        assert!(matches!(
            computer.advance(64, 64, u32::MAX).unwrap(),
            ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_)
        ));
        computer.submit_redstone_input(1 | (13 << 6)).unwrap();
        let request = match computer.advance(64, 64, u32::MAX).unwrap() {
            ComputerAdvanceOutcome::HostRequestBatch(batch) => batch.requests[0].clone(),
            other => panic!("external request was not retained after arming the wait: {other:?}"),
        };
        computer
            .resume_host_request_for(
                request.task_id,
                request.id,
                HostResponse::Success(HostValueInput::Unit),
            )
            .unwrap();
        assert_eq!(None, halt(&mut computer));
    }

    #[test]
    fn older_external_request_does_not_starve_internal_terminal_work() {
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let addon = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::external_request_then_terminal_wait_artifact(),
            profile(),
            &[addon],
            &[],
        )
        .unwrap();
        let mut external = None;
        for _ in 0..8 {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted => (),
                ComputerAdvanceOutcome::HostRequestBatch(batch) => {
                    assert_eq!(1, batch.requests.len());
                    if let Some(previous) = &external {
                        assert_eq!(previous, &batch.requests[0]);
                    }
                    external = Some(batch.requests[0].clone());
                }
                other => panic!("{other:?}"),
            }
            if external.is_some() && computer.active_frame().pending_terminal_event.is_some() {
                break;
            }
        }
        assert!(
            computer.active_frame().pending_terminal_event.is_some(),
            "an unanswered external prefix must not hide a later internal request"
        );
        let request = external.expect("external request must still be published");
        computer.terminal_mut().push_text("x").unwrap();
        computer
            .resume_host_request_for(
                request.task_id,
                request.id,
                HostResponse::Success(HostValueInput::Unit),
            )
            .unwrap();
        assert_eq!(None, halt(&mut computer));
    }

    #[test]
    fn internal_terminal_work_progresses_with_zero_external_request_allowance() {
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let addon = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::external_request_then_terminal_wait_artifact(),
            profile(),
            &[addon],
            &[],
        )
        .unwrap();
        assert_eq!(
            ComputerAdvanceOutcome::SliceExhausted,
            computer.advance(64, 64, 0).unwrap()
        );
        assert!(computer.active_frame().pending_terminal_event.is_some());
        assert_eq!(
            ComputerAdvanceOutcome::WaitingForHostQuota,
            computer.advance(64, 64, 0).unwrap()
        );
        let ComputerAdvanceOutcome::HostRequestBatch(batch) = computer.advance(64, 64, 1).unwrap()
        else {
            panic!("external request was lost")
        };
        assert_eq!(1, batch.requests.len());
        let request = &batch.requests[0];
        computer
            .resume_host_request_for(
                request.task_id,
                request.id,
                HostResponse::Success(HostValueInput::Unit),
            )
            .unwrap();
        computer.terminal_mut().push_text("x").unwrap();
        assert_eq!(None, halt(&mut computer));
    }

    #[test]
    fn internal_progress_preserves_the_external_allowance_prefix() {
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let addon = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::external_prefix_internal_and_fresh_request_artifact(),
            profile(),
            &[addon],
            &[],
        )
        .unwrap();
        let ComputerAdvanceOutcome::HostRequestBatch(first) = computer.advance(64, 64, 1).unwrap()
        else {
            panic!("no first external request")
        };
        assert_eq!(1, first.requests.len());
        // The allowance now covers the one outstanding request and no fresh calls.
        assert_eq!(
            ComputerAdvanceOutcome::SliceExhausted,
            computer.advance(64, 64, 1).unwrap()
        );
        assert!(computer.active_frame().pending_terminal_event.is_some());
        // Adding one fresh-call slot must expose the later task without replacing the old slot.
        let ComputerAdvanceOutcome::HostRequestBatch(next) = computer.advance(64, 64, 2).unwrap()
        else {
            panic!("fresh request was hidden")
        };
        assert_eq!(2, next.requests.len());
        assert_eq!(first.requests[0], next.requests[0]);
        assert_ne!(next.requests[0].id, next.requests[1].id);
        computer.terminal_mut().push_text("x").unwrap();
        for request in &next.requests {
            computer
                .resume_host_request_for(
                    request.task_id,
                    request.id,
                    HostResponse::Success(HostValueInput::Unit),
                )
                .unwrap();
        }
        assert_eq!(None, halt(&mut computer));
    }

    #[test]
    fn parked_terminal_wait_does_not_hide_an_external_request_from_another_task() {
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let addon = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        for artifact in [
            crate::execution::fixtures::raw_terminal_wait_and_external_request_artifact(),
            crate::execution::fixtures::raw_terminal_wait_and_delayed_external_request_artifact(),
        ] {
            for retirement_limit in [1, u32::MAX] {
                let mut computer =
                    ComputerMachine::start(artifact.clone(), profile(), &[addon], &[]).unwrap();
                let mut pending = None;
                for _ in 0..256 {
                    match computer.advance_with_retirement_limit(64, 64, u32::MAX, retirement_limit).unwrap() {
                        ComputerAdvanceOutcome::SliceExhausted => {}
                        ComputerAdvanceOutcome::HostRequestBatch(batch) => {
                            pending = Some(batch.requests[0].clone());
                            break;
                        }
                        other => panic!("terminal wait hid other task work at retirement limit {retirement_limit}: {other:?}"),
                    }
                }
                let request = pending.expect("external request was never exposed");
                computer
                    .resume_host_request_for(
                        request.task_id,
                        request.id,
                        HostResponse::Success(HostValueInput::Unit),
                    )
                    .unwrap();
                computer.terminal_mut().push_text("x").unwrap();
                assert!(matches!(
                    computer.advance(64, 64, u32::MAX).unwrap(),
                    ComputerAdvanceOutcome::SliceExhausted
                        | ComputerAdvanceOutcome::ProcessEntered(_)
                        | ComputerAdvanceOutcome::ProcessReplaced { .. }
                        | ComputerAdvanceOutcome::ProcessExited(_)
                ));
                assert_eq!(None, halt(&mut computer));
            }
        }
    }

    #[test]
    #[cfg(feature = "fleet-scheduler")]
    fn checkpoint_settlement_retains_preserved_routes_at_either_position() {
        for preserved_index in 0..2 {
            let operations = [
                OperationSchema::asynchronous(&[], HostValueType::I32),
                OperationSchema::asynchronous(&[], HostValueType::Unit),
            ];
            let addon = CapabilityBinding::new("app", "entry", 1, 0, &operations);
            let mut computer = ComputerMachine::start(
                crate::execution::fixtures::two_task_host_artifact(),
                profile(),
                &[addon],
                &[],
            )
            .unwrap();
            let batch = match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::HostRequestBatch(batch) => batch,
                other => panic!("{other:?}"),
            };
            assert_eq!(batch.requests.len(), 2);
            let preserved = &batch.requests[preserved_index];
            let canceled = &batch.requests[1 - preserved_index];
            let retired = computer.resource_snapshot().retired_instructions;
            computer
                .settle_fleet_checkpoint_requests(|task, request| {
                    task == preserved.task_id && request == preserved.id
                })
                .unwrap();
            assert_eq!(retired, computer.resource_snapshot().retired_instructions);
            assert_eq!(
                Err(ComputerError::InvalidRequestId),
                computer.resume_host_request_for(
                    canceled.task_id,
                    canceled.id,
                    HostResponse::Success(HostValueInput::Unit)
                )
            );
            let response = if preserved.operation == 0 {
                HostValueInput::I32(123)
            } else {
                HostValueInput::Unit
            };
            computer
                .resume_host_request_for(
                    preserved.task_id,
                    preserved.id,
                    HostResponse::Success(response),
                )
                .unwrap();
            // Repeating settlement on a route table with no external waits is harmless.
            computer
                .settle_fleet_checkpoint_requests(|_, _| false)
                .unwrap();
        }
    }

    #[test]
    fn filesystem_request_resumes_its_child_task() {
        let operations = [
            OperationSchema::asynchronous(&[], HostValueType::I32),
            OperationSchema::asynchronous(&[], HostValueType::Unit),
        ];
        let addon = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::two_task_host_artifact(),
            profile(),
            &[addon],
            &[],
        )
        .unwrap();
        let batch = match computer.advance(64, 64, u32::MAX).unwrap() {
            ComputerAdvanceOutcome::HostRequestBatch(batch) => batch,
            other => panic!("unexpected outcome: {other:?}"),
        };
        let reader = batch.requests[0].clone();
        let writer = batch.requests[1].clone();

        assert_eq!(
            ComputerAdvanceOutcome::SliceExhausted,
            computer
                .handle_filesystem_request(
                    TaskId::new(reader.task_id).unwrap(),
                    RequestId::new(reader.id).unwrap(),
                    FileSystemOperation::Stat("/missing".encode_utf16().collect()),
                )
                .unwrap(),
        );
        computer
            .resume_host_request_for(
                writer.task_id,
                writer.id,
                HostResponse::Success(HostValueInput::Unit),
            )
            .unwrap();
        assert_eq!(None, halt(&mut computer));
    }

    #[test]
    fn rejected_compilation_resumes_its_child_task() {
        let operations = [
            OperationSchema::asynchronous(&[], HostValueType::I32),
            OperationSchema::asynchronous(&[], HostValueType::Unit),
        ];
        let addon = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::two_task_host_artifact(),
            profile(),
            &[addon],
            &[],
        )
        .unwrap();
        let batch = match computer.advance(64, 64, u32::MAX).unwrap() {
            ComputerAdvanceOutcome::HostRequestBatch(batch) => batch,
            other => panic!("unexpected outcome: {other:?}"),
        };
        let reader = batch.requests[0].clone();
        let writer = batch.requests[1].clone();

        assert_eq!(
            ComputerAdvanceOutcome::SliceExhausted,
            computer
                .handle_compiler_request(
                    TaskId::new(reader.task_id).unwrap(),
                    RequestId::new(reader.id).unwrap(),
                    CompilerOperation::Compile(
                        "relative.kt".encode_utf16().collect(),
                        "/home/out".encode_utf16().collect(),
                    ),
                )
                .unwrap(),
        );
        computer
            .resume_host_request_for(
                writer.task_id,
                writer.id,
                HostResponse::Success(HostValueInput::Unit),
            )
            .unwrap();
        assert_eq!(None, halt(&mut computer));
    }

    #[test]
    fn redstone_scalar_synchronization_rejects_reserved_bits_without_mutation() {
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::redstone_i32_artifact(5, false, &[]),
            profile(),
            &[],
            &[],
        )
        .unwrap();

        assert_eq!(
            ComputerError::InvalidRedstoneRequest,
            computer.submit_redstone_input(1 << 30).unwrap_err(),
        );
        assert_eq!(
            ComputerError::InvalidRedstoneRequest,
            computer.confirm_redstone_output(1 << 31).unwrap_err(),
        );
        assert_eq!(Some(ComputerValue::I32(0)), halt(&mut computer));
    }

    #[test]
    fn redstone_output_requests_publish_validated_per_side_merge_entries() {
        let mut side = ComputerMachine::start(
            crate::execution::fixtures::redstone_unit_artifact(6, &[2, 23]),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        let request = match side.advance(64, 64, u32::MAX).unwrap() {
            ComputerAdvanceOutcome::HostRequestBatch(batch) => batch.requests[0].clone(),
            other => panic!("unexpected redstone side-write outcome: {other:?}"),
        };
        assert_eq!(
            ComputerHostMerge::LastWriteWins {
                group: REDSTONE_MERGE_GROUP,
                entries: vec![ComputerHostMergeEntry { key: 2, value: 23 }].into_boxed_slice(),
            },
            request.merge,
        );
        side.resume_host_request(request.id, HostResponse::Success(HostValueInput::Unit))
            .unwrap();
        assert_eq!(None, halt(&mut side));

        let packed = 1 | (2 << 5) | (15 << 10) | (16 << 15) | (23 << 20) | (31 << 25);
        let mut bulk = ComputerMachine::start(
            crate::execution::fixtures::redstone_unit_artifact(7, &[packed]),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        let request = match bulk.advance(64, 64, u32::MAX).unwrap() {
            ComputerAdvanceOutcome::HostRequestBatch(batch) => batch.requests[0].clone(),
            other => panic!("unexpected redstone bulk-write outcome: {other:?}"),
        };
        let ComputerHostMerge::LastWriteWins { group, entries } = request.merge else {
            panic!("bulk redstone write must be mergeable")
        };
        assert_eq!(REDSTONE_MERGE_GROUP, group);
        assert_eq!(
            vec![1, 2, 15, 16, 23, 31],
            entries.iter().map(|entry| entry.value).collect::<Vec<_>>(),
        );
    }

    #[test]
    fn malformed_redstone_output_is_rejected_before_host_publication() {
        for (operation, arguments) in [(6, vec![6, 0]), (6, vec![0, 32]), (7, vec![-1])] {
            let mut computer = ComputerMachine::start(
                crate::execution::fixtures::redstone_unit_artifact(operation, &arguments),
                profile(),
                &[],
                &[],
            )
            .unwrap();
            assert_eq!(
                ComputerError::InvalidRedstoneRequest,
                computer.advance(64, 64, u32::MAX).unwrap_err(),
            );
        }
    }

    #[test]
    fn sound_beep_is_bounded_and_resumes_with_host_admission() {
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::sound_bool_artifact(&[12, 75]),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        let request = match computer.advance(64, 64, u32::MAX).unwrap() {
            ComputerAdvanceOutcome::HostRequestBatch(batch) => batch.requests[0].clone(),
            other => panic!("unexpected sound outcome: {other:?}"),
        };
        assert_eq!("compukter", request.namespace.as_ref());
        assert_eq!("sound", request.name.as_ref());
        assert_eq!(1, request.abi_major);
        assert_eq!(0, request.abi_minor);
        assert_eq!(0, request.operation);
        assert_eq!(
            vec![ComputerValue::I32(12), ComputerValue::I32(75)].into_boxed_slice(),
            request.arguments,
        );
        assert_eq!(ComputerHostMerge::Ordinary, request.merge);

        computer
            .resume_host_request(
                request.id,
                HostResponse::Success(HostValueInput::Bool(true)),
            )
            .unwrap();
        assert_eq!(Some(ComputerValue::Bool(true)), halt(&mut computer));
    }

    #[test]
    fn malformed_sound_beep_is_rejected_before_host_publication() {
        for arguments in [vec![-1, 100], vec![25, 100], vec![12, 0], vec![12, 101]] {
            let mut computer = ComputerMachine::start(
                crate::execution::fixtures::sound_bool_artifact(&arguments),
                profile(),
                &[],
                &[],
            )
            .unwrap();
            assert_eq!(
                ComputerError::InvalidSoundRequest,
                computer.advance(64, 64, u32::MAX).unwrap_err(),
            );
        }
    }

    #[test]
    fn timer_sleep_is_published_and_resumes_with_unit() {
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::timer_unit_artifact(12),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        let request = match computer.advance(64, 64, u32::MAX).unwrap() {
            ComputerAdvanceOutcome::HostRequestBatch(batch) => batch.requests[0].clone(),
            other => panic!("unexpected timer outcome: {other:?}"),
        };
        assert_eq!("compukter", request.namespace.as_ref());
        assert_eq!("timer", request.name.as_ref());
        assert_eq!(1, request.abi_major);
        assert_eq!(0, request.abi_minor);
        assert_eq!(0, request.operation);
        assert_eq!(
            vec![ComputerValue::I32(12)].into_boxed_slice(),
            request.arguments,
        );
        assert_eq!(ComputerHostMerge::Ordinary, request.merge);

        computer
            .resume_host_request(request.id, HostResponse::Success(HostValueInput::Unit))
            .unwrap();
        assert_eq!(None, halt(&mut computer));
    }

    #[test]
    fn negative_timer_sleep_is_rejected_before_host_publication() {
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::timer_unit_artifact(-1),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(
            ComputerError::InvalidTimerRequest,
            computer.advance(64, 64, u32::MAX).unwrap_err(),
        );
    }

    #[test]
    fn process_v2_missing_path_is_atomic_and_diagnostic_is_consumed_once() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let parent = crate::execution::fixtures::process_v2_run_artifact(
            &"/home/nope".encode_utf16().collect::<Vec<_>>(),
            &[0, 0],
        );
        let process_limits = ProcessLimits {
            maximum_diagnostic_utf16_code_units: 9,
            ..ProcessLimits::default()
        };
        let mut computer = ComputerMachine::start_in_filesystem_with_process_limits(
            parent,
            profile(),
            process_limits,
            &[],
            &[],
            ComputerFileSystem::with_limits(limits),
            owner,
        )
        .unwrap();
        let before = (
            computer.sessions.len(),
            computer.process_starts,
            computer.reserved_heap_bytes,
            computer.reserved_frame_storage_bytes,
        );

        assert_eq!(
            Some(ComputerValue::I32(ProcessFailureReason::NotFound.status())),
            halt(&mut computer),
        );
        assert_eq!(
            before,
            (
                computer.sessions.len(),
                computer.process_starts,
                computer.reserved_heap_bytes,
                computer.reserved_frame_storage_bytes,
            ),
        );
        assert_eq!(
            Some("not found".encode_utf16().collect::<Box<[_]>>()),
            computer.take_process_diagnostic(TaskId::ROOT),
        );
        assert_eq!(None, computer.take_process_diagnostic(TaskId::ROOT));
    }

    #[test]
    fn process_oom_reports_details_and_releases_child_before_resuming_parent() {
        for (with_debug, compact) in [(false, false), (true, false), (true, true)] {
            let child = crate::execution::fixtures::array_allocation_artifact(1024 * 1024);
            let mut decoded = crate::decode::records::decode_artifact(
                Arc::from(crate::test_encode::encode_artifact(child.decoded()).unwrap()),
                &ArtifactLimits::default(),
            )
            .unwrap();
            if with_debug {
                let mut bytes = decoded.bytes.to_vec();
                let start = bytes.len();
                bytes.extend_from_slice(b"src/main.kt");
                decoded.modules[0].debug.push(crate::artifact::DebugEntry {
                    function: crate::artifact::FunctionId(0),
                    block: crate::artifact::BlockId(1),
                    instruction: 0,
                    start_utf16: 42,
                    end_utf16: 55,
                    inline_parent: u32::MAX,
                    source_path: crate::artifact::ByteRange {
                        start,
                        end: bytes.len(),
                    },
                    source_position: compact.then_some((3, 8)),
                });
                decoded.bytes = bytes.into();
            }
            let child_bytes = if compact {
                crate::test_encode::encode_artifact_with_debug_paths(&decoded).unwrap()
            } else {
                crate::test_encode::encode_artifact(&decoded).unwrap()
            };
            let limits = FileSystemLimits::testing();
            let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
            let mut filesystem = ComputerFileSystem::with_limits(limits);
            filesystem
                .write_file(
                    &owner,
                    &path("/home/oom", filesystem.limits()),
                    &child_bytes,
                    true,
                )
                .unwrap();
            let parent = crate::execution::fixtures::process_v2_run_artifact(
                &"/home/oom".encode_utf16().collect::<Vec<_>>(),
                &[0, 0],
            );
            let mut execution_profile = profile();
            execution_profile.heap_bytes = 256 * 1024;
            let mut computer = ComputerMachine::start_in_filesystem(
                parent,
                execution_profile.clone(),
                &[],
                &[],
                filesystem,
                owner,
            )
            .unwrap();
            let before = computer.resource_snapshot();
            assert_eq!(
                Some(ComputerValue::I32(
                    ProcessFailureReason::LimitExceeded.status()
                )),
                halt(&mut computer),
            );
            let after = computer.resource_snapshot();
            assert_eq!(1, computer.sessions.len());
            assert_eq!(before.heap_capacity_bytes, after.heap_capacity_bytes);
            assert_eq!(
                before.mutable_execution_resident_bytes,
                after.mutable_execution_resident_bytes
            );
            let diagnostic =
                String::from_utf16(&computer.take_process_diagnostic(TaskId::ROOT).unwrap())
                    .unwrap();
            assert!(
                diagnostic.starts_with("/home/oom: OutOfMemory\n"),
                "{diagnostic}"
            );
            assert!(diagnostic.contains("Heap limit: 256 KiB"), "{diagnostic}");
            assert!(diagnostic.contains("Allocation: "), "{diagnostic}");
            assert!(diagnostic.contains("(array)"), "{diagnostic}");
            if compact {
                assert!(
                    diagnostic.contains("at entry (src/main.kt:3:8)"),
                    "{diagnostic}"
                );
            } else if with_debug {
                assert!(
                    diagnostic.contains("at entry (src/main.kt, UTF-16 offset 42)"),
                    "{diagnostic}"
                );
            } else {
                assert!(
                    diagnostic.contains("module 0, block 1, instruction 0"),
                    "{diagnostic}"
                );
            }
            assert_eq!(None, computer.take_process_diagnostic(TaskId::ROOT));
        }
    }

    #[test]
    fn process_v2_explicit_exit_preserves_all_codes_and_rejects_invalid_values() {
        for code in 0..=255 {
            assert_eq!(code, process_v2_exit_result(code).0);
        }
        let (status, diagnostic) = process_v2_exit_result(256);
        assert_eq!(ProcessFailureReason::Trapped.status(), status);
        assert!(String::from_utf16(&diagnostic.unwrap())
            .unwrap()
            .contains("exit code"));
    }

    #[test]
    fn raw_terminal_capability_waits_and_consumes_typed_events() {
        let artifact = crate::execution::fixtures::raw_terminal_conformance_artifact(
            &['>' as u16, ' ' as u16],
            1,
        );
        let mut constrained_profile = profile();
        constrained_profile.maximum_host_requests = 1;
        constrained_profile.maximum_accepted_responses = 1;
        let mut computer = ComputerMachine::start(artifact, constrained_profile, &[], &[]).unwrap();

        while !matches!(
            computer.advance(64, 64, 0).unwrap(),
            ComputerAdvanceOutcome::WaitingForTerminalEvent
        ) {}
        assert_eq!(
            '>' as u32,
            computer.terminal().cell(0, 0).unwrap().code_point()
        );

        computer.terminal_mut().push_text("λ").unwrap();
        while !matches!(
            computer.advance(64, 64, 0).unwrap(),
            ComputerAdvanceOutcome::WaitingForTerminalEvent
        ) {}

        computer
            .terminal_mut()
            .push_key(TerminalKeyEvent::new(
                TerminalKey::Enter,
                TerminalKeyAction::Press,
                TerminalModifiers::new(TerminalModifiers::CONTROL).unwrap(),
            ))
            .unwrap();
        let halted = loop {
            match computer.advance(64, 64, 0).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::Halted(value) => break value,
                other => panic!("unexpected raw terminal outcome: {other:?}"),
            }
        };
        assert_eq!(
            Some(ComputerValue::I32(i32::from(TerminalKey::Enter.code()))),
            halted
        );
        assert_eq!(
            ComputerError::NoActiveTerminalEvent,
            computer.terminal_finish_event().unwrap_err()
        );
    }

    #[test]
    fn stdio_read_line_echoes_then_writes_stdout_and_stderr_in_order() {
        let artifact = crate::execution::fixtures::stdio_conformance_artifact(&['!' as u16]);
        let mut computer = ComputerMachine::start(artifact, profile(), &[], &[]).unwrap();

        while !matches!(
            computer.advance(64, 64, u32::MAX).unwrap(),
            ComputerAdvanceOutcome::WaitingForTerminalEvent
        ) {}
        computer.terminal_mut().push_text("ab").unwrap();
        computer
            .terminal_mut()
            .push_key(TerminalKeyEvent::new(
                TerminalKey::Enter,
                TerminalKeyAction::Press,
                TerminalModifiers::default(),
            ))
            .unwrap();

        loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::WaitingForTerminalEvent => {}
                ComputerAdvanceOutcome::Halted(Some(ComputerValue::I32(_))) => break,
                other => panic!("unexpected stdio outcome: {other:?}"),
            }
        }
        assert_eq!(
            'a' as u32,
            computer.terminal().cell(0, 0).unwrap().code_point()
        );
        assert_eq!(
            'b' as u32,
            computer.terminal().cell(1, 0).unwrap().code_point()
        );
        assert_eq!(
            'a' as u32,
            computer.terminal().cell(0, 1).unwrap().code_point()
        );
        assert_eq!(
            'b' as u32,
            computer.terminal().cell(1, 1).unwrap().code_point()
        );
        assert_eq!(
            '!' as u32,
            computer.terminal().cell(2, 1).unwrap().code_point()
        );
    }

    #[test]
    fn submitted_line_event_is_atomic_bounded_and_opt_in() {
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::submitted_line_terminal_artifact(8),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        advance_to_canonical_read(&mut computer);
        for (line, error) in [
            (
                vec![b'x' as u16; 9],
                CanonicalLineSubmissionError::LineTooLong,
            ),
            (vec![10], CanonicalLineSubmissionError::UnsupportedCodeUnit),
            (
                vec![0xd800],
                CanonicalLineSubmissionError::UnsupportedCodeUnit,
            ),
        ] {
            let revision = computer.terminal().revision();
            assert_eq!(Err(error), computer.submit_canonical_line(&line));
            assert_eq!(revision, computer.terminal().revision());
            assert!(computer.active_frame().pending_terminal_event.is_some());
        }
        let line = "run 😀".encode_utf16().collect::<Vec<_>>();
        assert_eq!(Ok(()), computer.submit_canonical_line(&line));
        assert_eq!("run 😀", computer.terminal_event_text().unwrap());
        assert_eq!(
            Err(CanonicalLineSubmissionError::InputBusy),
            computer.submit_canonical_line(&line)
        );
        assert_eq!(Some(ComputerValue::I32(3)), halt(&mut computer));

        let mut draft = ComputerMachine::start(
            crate::execution::fixtures::submitted_line_terminal_artifact(0),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        advance_to_canonical_read(&mut draft);
        assert_eq!(
            Err(CanonicalLineSubmissionError::PartialInput),
            draft.submit_canonical_line(&line)
        );

        let mut raw = ComputerMachine::start(
            crate::execution::fixtures::raw_terminal_conformance_artifact(&[], 1),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        advance_to_canonical_read(&mut raw);
        assert_eq!(
            Err(CanonicalLineSubmissionError::NoPendingRead),
            raw.submit_canonical_line(&line)
        );

        let mut queued = ComputerMachine::start(
            crate::execution::fixtures::submitted_line_terminal_artifact(8),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        advance_to_canonical_read(&mut queued);
        queued.terminal_mut().push_text("draft").unwrap();
        assert_eq!(
            Err(CanonicalLineSubmissionError::InputBusy),
            queued.submit_canonical_line(&line)
        );
    }

    #[test]
    fn canonical_line_submission_resumes_the_exact_pending_read() {
        let artifact = crate::execution::fixtures::stdio_conformance_artifact(&['!' as u16]);
        let mut computer = ComputerMachine::start(artifact, profile(), &[], &[]).unwrap();
        advance_to_canonical_read(&mut computer);
        let line = "/home/demo".encode_utf16().collect::<Vec<_>>();

        assert_eq!(Ok(()), computer.submit_canonical_line(&line));
        let expected_hash = line.iter().copied().fold(0_i32, |hash, unit| {
            hash.wrapping_mul(31).wrapping_add(i32::from(unit))
        });
        assert_eq!(Some(ComputerValue::I32(expected_hash)), halt(&mut computer));
        for (x, unit) in line.iter().copied().enumerate() {
            assert_eq!(
                u32::from(unit),
                computer.terminal().cell(x as u16, 0).unwrap().code_point(),
            );
            assert_eq!(
                u32::from(unit),
                computer.terminal().cell(x as u16, 1).unwrap().code_point(),
            );
        }
        assert_eq!(
            '!' as u32,
            computer
                .terminal()
                .cell(line.len() as u16, 1)
                .unwrap()
                .code_point(),
        );
        assert_eq!(
            TerminalPosition::new(line.len() as u16 + 1, 1).unwrap(),
            computer.terminal().cursor_position(),
        );
    }

    #[test]
    fn newly_parked_canonical_reader_allows_continuation_before_input_idleness() {
        let artifact = crate::execution::fixtures::stdio_conformance_artifact(&[]);
        let mut computer = ComputerMachine::start(artifact, profile(), &[], &[]).unwrap();
        assert_eq!(
            ComputerAdvanceOutcome::SliceExhausted,
            computer.advance(64, 64, u32::MAX).unwrap(),
        );
        assert_eq!(
            ComputerAdvanceOutcome::WaitingForTerminalEvent,
            computer.advance(64, 64, u32::MAX).unwrap(),
        );
    }

    #[test]
    fn canonical_line_submission_rejects_missing_partial_and_queued_input() {
        let idle = crate::execution::fixtures::two_block_artifact(1, 1);
        let mut idle = ComputerMachine::start(idle, profile(), &[], &[]).unwrap();
        let idle_revision = idle.terminal().revision();
        assert_eq!(
            CanonicalLineSubmissionError::NoPendingRead,
            idle.submit_canonical_line(&['x' as u16]).unwrap_err(),
        );
        assert_eq!(idle_revision, idle.terminal().revision());

        let reader = crate::execution::fixtures::stdio_conformance_artifact(&[]);
        let mut partial = ComputerMachine::start(reader.clone(), profile(), &[], &[]).unwrap();
        advance_to_canonical_read(&mut partial);
        partial.terminal_mut().push_text("partial").unwrap();
        assert_eq!(
            ComputerAdvanceOutcome::WaitingForTerminalEvent,
            partial.advance(64, 64, u32::MAX).unwrap(),
        );
        let partial_revision = partial.terminal().revision();
        assert_eq!(
            CanonicalLineSubmissionError::PartialInput,
            partial.submit_canonical_line(&['x' as u16]).unwrap_err(),
        );
        assert_eq!(partial_revision, partial.terminal().revision());

        let mut queued = ComputerMachine::start(reader, profile(), &[], &[]).unwrap();
        advance_to_canonical_read(&mut queued);
        queued.terminal_mut().push_text("queued").unwrap();
        let queued_revision = queued.terminal().revision();
        assert_eq!(
            CanonicalLineSubmissionError::InputBusy,
            queued.submit_canonical_line(&['x' as u16]).unwrap_err(),
        );
        assert_eq!(queued_revision, queued.terminal().revision());
        assert_eq!(
            ComputerAdvanceOutcome::WaitingForTerminalEvent,
            queued.advance(64, 64, u32::MAX).unwrap(),
        );
        assert_eq!(
            'q' as u32,
            queued.terminal().cell(0, 0).unwrap().code_point()
        );
    }

    #[test]
    fn stdio_read_conflict_becomes_bounded_host_failure_without_consuming_input() {
        let artifact = crate::execution::fixtures::stdio_conformance_artifact(&['!' as u16]);
        let mut computer = ComputerMachine::start(artifact, profile(), &[], &[]).unwrap();
        let owner = InputOwner::new(1, TaskId::ROOT);
        computer.standard_streams.begin_raw_wait(owner).unwrap();
        computer.terminal_mut().push_text("queued").unwrap();

        let failure = loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::UncaughtException(diagnostic) => break diagnostic,
                other => panic!("unexpected conflicting stdio outcome: {other:?}"),
            }
        };
        assert!(failure.contains("Terminal input is already owned by another process"));
        assert_eq!(
            Some(ComputerTerminalEventKind::Text),
            computer.terminal_await_event().unwrap()
        );
        assert_eq!("queued", computer.terminal_event_text().unwrap());
    }

    #[test]
    fn raw_wait_rejects_canonical_ownership_before_consuming_input() {
        let artifact = crate::execution::fixtures::two_block_artifact(1, 1);
        let mut computer = ComputerMachine::start(artifact, profile(), &[], &[]).unwrap();
        let root = InputOwner::new(1, TaskId::ROOT);
        computer.standard_streams.begin_read(root).unwrap();
        computer.terminal_mut().push_text("queued").unwrap();

        assert_eq!(
            ComputerError::TerminalInputBusy(InputOwnershipError::CanonicalBusy),
            computer.terminal_await_event().unwrap_err(),
        );
        computer.standard_streams.cancel(root);
        assert_eq!(
            Some(ComputerTerminalEventKind::Text),
            computer.terminal_await_event().unwrap(),
        );
        assert_eq!("queued", computer.terminal_event_text().unwrap());
    }

    #[test]
    fn child_completion_releases_only_the_child_input_owner() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        let child = crate::execution::fixtures::two_block_artifact(1, 1);
        let child_bytes = crate::test_encode::encode_artifact(child.decoded()).unwrap();
        filesystem
            .write_file(&owner, &path("/home/child", &limits), &child_bytes, true)
            .unwrap();
        let parent = crate::execution::fixtures::process_v2_run_artifact(
            &"/home/child".encode_utf16().collect::<Vec<_>>(),
            &[0, 0],
        );
        let mut computer =
            ComputerMachine::start_in_filesystem(parent, profile(), &[], &[], filesystem, owner)
                .unwrap();
        while computer.sessions.len() == 1 {
            assert!(matches!(
                computer.advance(64, 64, u32::MAX).unwrap(),
                ComputerAdvanceOutcome::SliceExhausted
                    | ComputerAdvanceOutcome::ProcessEntered(_)
                    | ComputerAdvanceOutcome::ProcessReplaced { .. }
                    | ComputerAdvanceOutcome::ProcessExited(_)
            ));
        }

        let child_owner = InputOwner::new(2, TaskId::ROOT);
        computer.standard_streams.begin_read(child_owner).unwrap();
        while computer.sessions.len() == 2 {
            assert!(matches!(
                computer.advance(64, 64, u32::MAX).unwrap(),
                ComputerAdvanceOutcome::SliceExhausted
                    | ComputerAdvanceOutcome::ProcessEntered(_)
                    | ComputerAdvanceOutcome::ProcessReplaced { .. }
                    | ComputerAdvanceOutcome::ProcessExited(_)
            ));
        }

        let root_owner = InputOwner::new(1, TaskId::ROOT);
        computer
            .standard_streams
            .begin_raw_wait(root_owner)
            .unwrap();
        assert_eq!(
            InputOwnershipError::RawBusy,
            computer
                .standard_streams
                .begin_read(child_owner)
                .unwrap_err(),
        );
    }

    #[test]
    fn terminal_observations_read_authoritative_geometry_without_mutating_it() {
        for (operation, expected) in [(14, 50), (15, 6), (16, 51), (17, 19)] {
            let artifact =
                crate::execution::fixtures::positional_terminal_observation_artifact(operation);
            let mut computer = ComputerMachine::start(artifact, profile(), &[], &[]).unwrap();
            loop {
                match computer.advance(64, 64, u32::MAX).unwrap() {
                    ComputerAdvanceOutcome::SliceExhausted => {}
                    ComputerAdvanceOutcome::Halted(Some(ComputerValue::I32(value))) => {
                        assert_eq!(expected, value);
                        break;
                    }
                    other => panic!("unexpected observation outcome: {other:?}"),
                }
            }
            assert_eq!(
                TerminalPosition::new(50, 6).unwrap(),
                computer.terminal().cursor_position()
            );
        }
    }

    #[test]
    fn positional_terminal_capability_mutates_one_authoritative_grid() {
        let artifact = crate::execution::fixtures::positional_terminal_artifact();
        let mut computer = ComputerMachine::start(artifact, profile(), &[], &[]).unwrap();

        loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::Halted(None) => break,
                other => panic!("unexpected positional terminal outcome: {other:?}"),
            }
        }

        assert_eq!(
            TerminalPosition::new(50, 6).unwrap(),
            computer.terminal().cursor_position()
        );
        assert!(!computer.terminal().cursor_visible());
        let supplementary = computer.terminal().cell(50, 6).unwrap();
        assert_eq!(0x1f600, supplementary.code_point());
        assert_eq!(3, supplementary.foreground());
        assert_eq!(4, supplementary.background());
        assert_eq!(
            ' ' as u32,
            computer.terminal().cell(0, 7).unwrap().code_point()
        );
        for y in 2..4 {
            for x in 1..3 {
                let cell = computer.terminal().cell(x, y).unwrap();
                assert_eq!('Q' as u32, cell.code_point());
                assert_eq!(3, cell.foreground());
                assert_eq!(4, cell.background());
            }
        }
    }

    pub(super) fn exec_fixture(nested: bool) -> ComputerMachine {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        let replacement = crate::execution::fixtures::process_v2_exit_artifact(37);
        let launcher = crate::execution::fixtures::process_v3_exec_artifact(
            &"/home/replacement".encode_utf16().collect::<Vec<_>>(),
            &[0, 0],
        );
        for (name, artifact) in [
            ("/home/replacement", replacement),
            ("/home/launcher", launcher.clone()),
        ] {
            let bytes = crate::test_encode::encode_artifact(artifact.decoded()).unwrap();
            filesystem
                .write_file(&owner, &path(name, &limits), &bytes, true)
                .unwrap();
        }
        let root = if nested {
            crate::execution::fixtures::process_v2_run_artifact(
                &"/home/launcher".encode_utf16().collect::<Vec<_>>(),
                &[0, 0],
            )
        } else {
            launcher
        };
        ComputerMachine::start_in_filesystem(root, profile(), &[], &[], filesystem, owner).unwrap()
    }

    pub(super) fn advance_to_replacement(computer: &mut ComputerMachine) -> (u64, u64) {
        for _ in 0..128 {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_) => {}
                ComputerAdvanceOutcome::ProcessReplaced { previous, current } => {
                    return (previous, current)
                }
                other => panic!("unexpected launch outcome {other:?}"),
            }
        }
        panic!("replacement did not publish");
    }

    #[test]
    fn exec_replaces_root_at_depth_and_reservation_limit_and_retires_accounting() {
        let mut computer = exec_fixture(false);
        let before = computer.resource_snapshot();
        computer.process_limits.maximum_depth = 1;
        computer.process_limits.maximum_aggregate_heap_bytes = computer.reserved_heap_bytes;
        computer
            .process_limits
            .maximum_aggregate_frame_storage_bytes = computer.reserved_frame_storage_bytes;
        let old_identity =
            Arc::as_ptr(&computer.root_artifact.prepared_program().unwrap()) as usize;
        assert_eq!((0, 1), advance_to_replacement(&mut computer));
        assert_eq!(1, computer.sessions.len());
        assert_eq!(2, computer.process_starts);
        assert_ne!(
            old_identity,
            Arc::as_ptr(&computer.root_artifact.prepared_program().unwrap()) as usize
        );
        assert_eq!(
            before.heap_capacity_bytes,
            computer.resource_snapshot().heap_capacity_bytes
        );
        assert!(computer.retired_execution.retired_instructions > 0);
        assert_eq!(None, halt(&mut computer));
    }

    #[test]
    fn exec_nested_replacement_completes_the_original_parent_request() {
        let mut computer = exec_fixture(true);
        assert_eq!((1, 2), advance_to_replacement(&mut computer));
        assert_eq!(
            vec![0, 2],
            computer
                .sessions
                .iter()
                .map(|f| f.scope_id)
                .collect::<Vec<_>>()
        );
        assert_eq!(Some(ComputerValue::I32(37)), halt(&mut computer));
        assert_eq!(1, computer.sessions.len());
    }

    #[test]
    fn retiring_execution_discards_internal_waits_external_routes_and_terminal_ownership() {
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let bindings = [CapabilityBinding::new("app", "entry", 1, 0, &operations)];
        for redstone in [false, true] {
            let artifact = if redstone {
                crate::execution::fixtures::redstone_wait_and_external_request_artifact()
            } else {
                crate::execution::fixtures::raw_terminal_wait_and_external_request_artifact()
            };
            let mut computer = ComputerMachine::start(artifact, profile(), &bindings, &[]).unwrap();
            let request = external_request(&mut computer);
            let mut replacement = ComputerMachine::start(
                crate::execution::fixtures::two_block_artifact(1, 1),
                profile(),
                &[],
                &[],
            )
            .unwrap();
            let mut frame = replacement.sessions.pop().unwrap();
            frame.scope_id = 1;
            let mut old = std::mem::replace(computer.active_frame_mut(), frame);
            computer.retire_frame_resources(&mut old, 1);
            assert!(computer.external_requests.is_empty());
            assert_eq!(None, computer.standard_streams.checkpoint_input_owner());
            assert_eq!(0, computer.redstone.checkpoint_waiters().count());
            assert_eq!(
                ComputerError::InvalidRequestId,
                computer
                    .resume_host_request_for(
                        request.task_id,
                        request.id,
                        HostResponse::Success(HostValueInput::Unit)
                    )
                    .unwrap_err()
            );
            computer.submit_redstone_input(1 | (13 << 6)).unwrap();
            assert_eq!(None, halt(&mut computer));
        }
    }

    #[test]
    fn exec_rejection_keeps_the_caller_and_diagnostic_without_consuming_a_start() {
        for reason in [
            ProcessFailureReason::NotFound,
            ProcessFailureReason::InvalidProgram,
            ProcessFailureReason::Incompatible,
            ProcessFailureReason::LimitExceeded,
        ] {
            let mut computer = exec_fixture(false);
            let limits = *computer.filesystem.limits();
            let target = path("/home/replacement", &limits);
            match reason {
                ProcessFailureReason::NotFound => {
                    computer
                        .filesystem
                        .remove(&computer.initial_file_capability, &target)
                        .unwrap();
                }
                ProcessFailureReason::InvalidProgram => {
                    computer
                        .filesystem
                        .write_file(&computer.initial_file_capability, &target, b"bad", true)
                        .unwrap();
                }
                ProcessFailureReason::Incompatible => computer.profile.maximum_host_requests = 0,
                ProcessFailureReason::LimitExceeded => computer.process_limits.maximum_starts = 1,
                _ => unreachable!(),
            }
            let old_identity =
                Arc::as_ptr(&computer.root_artifact.prepared_program().unwrap()) as usize;
            assert_eq!(
                Some(ComputerValue::I32(reason.status())),
                halt(&mut computer)
            );
            assert_eq!(1, computer.sessions.len());
            assert_eq!(0, computer.sessions[0].scope_id);
            assert_eq!(1, computer.process_starts);
            assert_eq!(
                old_identity,
                Arc::as_ptr(&computer.root_artifact.prepared_program().unwrap()) as usize
            );
            assert!(!computer
                .take_process_diagnostic(TaskId::ROOT)
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn process_run_suspends_parent_until_child_halts() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        let child = crate::execution::fixtures::two_block_artifact(1, 1);
        let child_bytes = crate::test_encode::encode_artifact(child.decoded()).unwrap();
        filesystem
            .write_file(&owner, &path("/home/child", &limits), &child_bytes, true)
            .unwrap();
        let parent = crate::execution::fixtures::process_v2_run_artifact(
            &"/home/child".encode_utf16().collect::<Vec<_>>(),
            &[0, 0],
        );
        let mut computer =
            ComputerMachine::start_in_filesystem(parent, profile(), &[], &[], filesystem, owner)
                .unwrap();

        assert_eq!(1, computer.sessions.len());
        while computer.sessions.len() == 1 {
            assert!(matches!(
                computer.advance(64, 64, u32::MAX).unwrap(),
                ComputerAdvanceOutcome::SliceExhausted
                    | ComputerAdvanceOutcome::ProcessEntered(_)
                    | ComputerAdvanceOutcome::ProcessReplaced { .. }
                    | ComputerAdvanceOutcome::ProcessExited(_)
            ));
        }
        assert_eq!(2, computer.sessions.len());
        let halted = loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::Halted(value) => break value,
                other => panic!("unexpected process outcome: {other:?}"),
            }
        };
        assert_eq!(Some(ComputerValue::I32(0)), halted);
        assert_eq!(1, computer.sessions.len());
    }

    #[test]
    fn process_v2_run_materializes_structured_arguments_for_the_child() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        let child = crate::execution::fixtures::entry_string_array_length_artifact();
        let child_bytes = crate::test_encode::encode_artifact(child.decoded()).unwrap();
        filesystem
            .write_file(&owner, &path("/home/child", &limits), &child_bytes, true)
            .unwrap();
        let encoded = [2, 0, 1, 0, 'a' as u16, 0, 0];
        let parent = crate::execution::fixtures::process_v2_run_artifact(
            &"/home/child".encode_utf16().collect::<Vec<_>>(),
            &encoded,
        );
        let mut computer =
            ComputerMachine::start_in_filesystem(parent, profile(), &[], &[], filesystem, owner)
                .unwrap();

        assert_eq!(Some(ComputerValue::I32(0)), halt(&mut computer),);
    }

    #[test]
    fn process_diagnostic_is_empty_for_the_root_process() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let artifact = crate::execution::fixtures::two_block_artifact(1, 1);
        let mut computer = ComputerMachine::start_in_filesystem(
            artifact,
            profile(),
            &[],
            &[],
            ComputerFileSystem::with_limits(limits),
            owner,
        )
        .unwrap();

        assert_eq!(None, computer.take_process_diagnostic(TaskId::ROOT));
    }

    #[test]
    fn process_v2_rejects_excessive_arguments_without_starting_a_child() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        let child = crate::execution::fixtures::two_block_artifact(1, 1);
        let child = crate::test_encode::encode_artifact(child.decoded()).unwrap();
        filesystem
            .write_file(&owner, &path("/home/child", &limits), &child, true)
            .unwrap();
        let parent = crate::execution::fixtures::process_v2_run_artifact(
            &"/home/child".encode_utf16().collect::<Vec<_>>(),
            &[
                1, 0, 8, 0, 't' as u16, 'o' as u16, 'o' as u16, ' ' as u16, 'l' as u16, 'o' as u16,
                'n' as u16, 'g' as u16,
            ],
        );
        let constrained = profile();
        let process_limits = ProcessLimits {
            arguments: crate::ProcessArgumentLimits::new(256, 2, 65_536).unwrap(),
            ..ProcessLimits::default()
        };
        let mut computer = ComputerMachine::start_in_filesystem_with_process_limits(
            parent,
            constrained,
            process_limits,
            &[],
            &[],
            filesystem,
            owner,
        )
        .unwrap();

        assert_eq!(
            Some(ComputerValue::I32(
                ProcessFailureReason::LimitExceeded.status()
            )),
            halt(&mut computer)
        );
        assert_eq!(1, computer.sessions.len());
    }

    #[test]
    fn process_v2_maps_entry_materialization_limits_to_limit_exceeded() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        let child = crate::execution::fixtures::entry_string_array_length_artifact();
        let child = crate::test_encode::encode_artifact(child.decoded()).unwrap();
        filesystem
            .write_file(&owner, &path("/home/child", &limits), &child, true)
            .unwrap();
        let parent = crate::execution::fixtures::process_v2_run_artifact(
            &"/home/child".encode_utf16().collect::<Vec<_>>(),
            &[2, 0, 0, 0, 0, 0],
        );
        let mut constrained = profile();
        constrained.entry_argument_limits.maximum_count = 1;
        let mut computer =
            ComputerMachine::start_in_filesystem(parent, constrained, &[], &[], filesystem, owner)
                .unwrap();

        assert_eq!(
            Some(ComputerValue::I32(
                ProcessFailureReason::LimitExceeded.status()
            )),
            halt(&mut computer),
        );
        assert_eq!(1, computer.sessions.len());
    }

    #[test]
    fn compiler_transaction_snapshots_and_atomically_installs_an_executable() {
        let (mut computer, owner, source, output) = compiler_computer(b"fun main() = 42\n", None);
        let request = next_compilation_request(&mut computer);
        assert_eq!(COMPILATION_WIRE_VERSION, request.version);
        assert_ne!(0, request.token);
        assert_eq!(1, request.sources.len());
        assert_eq!(
            source.to_string().as_str(),
            request.sources[0].path.as_ref()
        );
        assert_eq!(b"fun main() = 42\n", request.sources[0].utf8.as_ref());

        let compiled = crate::execution::fixtures::two_block_artifact(1, 1);
        let compiled = crate::test_encode::encode_artifact(compiled.decoded()).unwrap();
        assert_eq!(
            ComputerError::InvalidCompilationToken,
            computer
                .complete_compilation_success(request.token + 1, &compiled)
                .unwrap_err()
        );
        computer
            .complete_compilation_success(request.token, &compiled)
            .unwrap();
        assert_eq!(
            Some(ComputerValue::I32(COMPILATION_STATUS_SUCCESS)),
            halt(&mut computer)
        );
        let metadata = computer.filesystem.stat(&owner, &output).unwrap();
        assert!(metadata.executable);
        assert_eq!(
            compiled,
            computer.filesystem.read_file_for_test(&output).unwrap()
        );
        assert_eq!(
            ComputerError::NoActiveCompilation,
            computer
                .complete_compilation_success(request.token, &compiled)
                .unwrap_err()
        );
    }

    #[test]
    fn deployment_installs_verified_bytes_at_the_expected_revision() {
        let (mut computer, path, bytes) = deployment_fixture(None);
        let expected = computer.executable_revision(&path).unwrap();
        assert_eq!(ExecutableRevision::Absent, expected);
        let candidate = computer.verify_for_deploy(Arc::clone(&bytes)).unwrap();

        let revision = computer.deploy(&path, expected, candidate).unwrap();

        assert!(matches!(revision, ExecutableRevision::Present(_)));
        let installed = computer.filesystem.read_file_for_test(&path).unwrap();
        assert_eq!(bytes.as_ref(), installed.as_slice());
    }

    #[test]
    fn stale_deployment_returns_the_candidate_and_preserves_the_file() {
        let (mut computer, path, replacement) = deployment_fixture(Some(b"old"));
        let before = computer.filesystem.read_file_for_test(&path).unwrap();
        let replacement_candidate = computer
            .verify_for_deploy(Arc::clone(&replacement))
            .unwrap();

        let failure = computer
            .deploy(&path, ExecutableRevision::Absent, replacement_candidate)
            .unwrap_err();

        assert_eq!(
            HostDeployError::FileSystem(FileSystemError::Busy),
            failure.error(),
        );
        assert_eq!(
            before,
            computer.filesystem.read_file_for_test(&path).unwrap()
        );
        drop(failure.into_candidate());
    }

    #[test]
    fn deployment_candidate_cannot_cross_machine_instances() {
        let (source, _, bytes) = deployment_fixture(None);
        let candidate = source.verify_for_deploy(bytes).unwrap();
        let (mut destination, path, _) = deployment_fixture(None);

        let failure = destination
            .deploy(&path, ExecutableRevision::Absent, candidate)
            .unwrap_err();

        assert_eq!(HostDeployError::WrongMachine, failure.error());
        assert_eq!(
            ExecutableRevision::Absent,
            destination.executable_revision(&path).unwrap(),
        );
    }

    #[test]
    fn compiler_transaction_rejects_invalid_artifacts_without_creating_output() {
        let (mut computer, owner, _, output) = compiler_computer(b"fun main() = 42\n", None);
        let request = next_compilation_request(&mut computer);

        computer
            .complete_compilation_success(request.token, b"not an artifact")
            .unwrap();

        assert_eq!(
            Some(ComputerValue::I32(COMPILATION_STATUS_INVALID_ARTIFACT)),
            halt(&mut computer)
        );
        assert_eq!(
            Err(FileSystemError::NotFound),
            computer.filesystem.stat(&owner, &output)
        );
        assert!(!computer.active_frame().compiler_diagnostics.is_empty());
    }

    #[test]
    fn compiler_transaction_preserves_outputs_when_source_or_output_is_stale() {
        let compiled = crate::execution::fixtures::two_block_artifact(1, 1);
        let compiled = crate::test_encode::encode_artifact(compiled.decoded()).unwrap();

        let (mut source_changed, owner, source, output) =
            compiler_computer(b"fun main() = 1\n", None);
        let request = next_compilation_request(&mut source_changed);
        source_changed
            .filesystem
            .write_file(&owner, &source, b"fun main() = 2\n", false)
            .unwrap();
        source_changed
            .complete_compilation_success(request.token, &compiled)
            .unwrap();
        assert_eq!(
            Some(ComputerValue::I32(COMPILATION_STATUS_STALE)),
            halt(&mut source_changed)
        );
        assert_eq!(
            Err(FileSystemError::NotFound),
            source_changed.filesystem.stat(&owner, &output)
        );

        let (mut output_changed, owner, _, output) =
            compiler_computer(b"fun main() = 1\n", Some(b"old executable"));
        let request = next_compilation_request(&mut output_changed);
        output_changed
            .filesystem
            .write_file(&owner, &output, b"player edit", false)
            .unwrap();
        output_changed
            .complete_compilation_success(request.token, &compiled)
            .unwrap();
        assert_eq!(
            Some(ComputerValue::I32(COMPILATION_STATUS_STALE)),
            halt(&mut output_changed)
        );
        assert_eq!(
            b"player edit",
            output_changed
                .filesystem
                .read_file_for_test(&output)
                .unwrap()
                .as_slice()
        );
    }

    #[test]
    fn compiler_rejects_non_utf8_sources_before_publishing_a_request() {
        let (mut computer, _, _, _) = compiler_computer(&[0xff, 0xfe], None);

        assert_eq!(
            Some(ComputerValue::I32(COMPILATION_STATUS_REJECTED)),
            halt(&mut computer)
        );
        assert!(computer.pending_compilation.is_none());
        assert!(!computer.active_frame().compiler_diagnostics.is_empty());
    }

    #[test]
    fn compiler_v2_returns_status_and_scalar_bounded_diagnostics_together() {
        let (mut computer, _, _, output) = compiler_computer_with_abi(b"bad source", None, true);
        let request = next_compilation_request(&mut computer);
        let diagnostic = "😀".repeat(computer.maximum_text_code_units);
        computer
            .complete_compilation_failure(request.token, &diagnostic)
            .unwrap();
        // Legacy process-wide diagnostics cannot affect the ABI 2 reply.
        computer.active_frame_mut().compiler_diagnostics = "other task".encode_utf16().collect();
        let diagnostics = bounded_utf16(&diagnostic, computer.maximum_text_code_units - 1);
        assert!(String::from_utf16(&diagnostics).is_ok());
        let expected_hash = [COMPILATION_STATUS_REJECTED as u16]
            .into_iter()
            .chain(diagnostics.iter().copied())
            .fold(0_i32, |hash, unit| {
                hash.wrapping_mul(31).wrapping_add(unit as i32)
            });
        assert_eq!(Some(ComputerValue::I32(expected_hash)), halt(&mut computer));
        assert!(computer.filesystem.read_file_for_test(&output).is_err());
        assert_eq!(
            ComputerError::NoActiveCompilation,
            computer
                .complete_compilation_failure(request.token, "again")
                .unwrap_err()
        );
    }

    #[test]
    fn compiler_v2_installs_executable_and_returns_success_without_legacy_buffer() {
        let (mut computer, owner, _, output) =
            compiler_computer_with_abi(b"fun main() = 42", None, true);
        let request = next_compilation_request(&mut computer);
        let compiled = crate::execution::fixtures::filesystem_conformance_artifact();
        let bytes = crate::test_encode::encode_artifact(compiled.decoded()).unwrap();
        computer
            .complete_compilation_success(request.token, &bytes)
            .unwrap();
        assert_eq!(Some(ComputerValue::I32(0)), halt(&mut computer));
        assert!(
            computer
                .filesystem
                .stat(&owner, &output)
                .unwrap()
                .executable
        );
        assert_eq!(
            bytes,
            computer.filesystem.read_file_for_test(&output).unwrap()
        );
        assert!(computer.active_frame().compiler_diagnostics.is_empty());
    }

    #[test]
    fn compiler_failure_diagnostics_are_bounded_and_resume_once() {
        let (mut computer, _, _, _) = compiler_computer(b"fun main() = 42\n", None);
        let request = next_compilation_request(&mut computer);
        assert!(matches!(
            computer.advance(64, 64, u32::MAX).unwrap(),
            ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_)
        ));
        let oversized = "λ".repeat(computer.maximum_text_code_units + 1);

        computer
            .complete_compilation_failure(request.token, &oversized)
            .unwrap();

        assert_eq!(
            Some(ComputerValue::I32(COMPILATION_STATUS_REJECTED)),
            halt(&mut computer)
        );
        assert_eq!(
            computer.maximum_text_code_units,
            computer.active_frame().compiler_diagnostics.len()
        );
        assert_eq!(
            ComputerError::NoActiveCompilation,
            computer
                .complete_compilation_failure(request.token, "again")
                .unwrap_err()
        );
    }

    #[test]
    fn filesystem_copies_executables_without_host_file_access() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/", &limits), FileRights::OWNER);
        let child = crate::execution::fixtures::two_block_artifact(1, 1);
        let child_bytes = crate::test_encode::encode_artifact(child.decoded()).unwrap();
        let filesystem = ComputerFileSystem::with_system_image(
            limits,
            rom_with_executable("/bin/hello", &child_bytes, &limits),
        )
        .unwrap();
        let installer = crate::execution::fixtures::process_copy_executable_artifact();
        let mut computer =
            ComputerMachine::start_in_filesystem(installer, profile(), &[], &[], filesystem, owner)
                .unwrap();

        let halted = loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::Halted(value) => break value,
                other => panic!("unexpected ROM installer outcome: {other:?}"),
            }
        };

        assert_eq!(Some(ComputerValue::I32(0)), halted);
        assert_eq!(
            child_bytes.as_slice(),
            computer
                .filesystem
                .read_executable(
                    &computer.initial_file_capability,
                    &path("/home/hello", &limits),
                )
                .unwrap()
                .as_ref(),
        );
        assert_eq!(
            Err(FileSystemError::AlreadyExists),
            computer.filesystem.copy_executable(
                &computer.initial_file_capability,
                &path("/bin/hello", &limits),
                &path("/home/hello", &limits),
            ),
        );
        assert_eq!(
            Ok(()),
            computer.filesystem.copy_executable(
                &computer.initial_file_capability,
                &path("/home/hello", &limits),
                &path("/home/copy", &limits),
            ),
        );
    }

    #[test]
    fn external_request_waits_for_allowance_without_becoming_terminal() {
        let artifact = crate::execution::fixtures::capability_artifact(true, true, 1, 0);
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let addon = CapabilityBinding::new("app", "entry", 1, 2, &operations);
        let mut computer = ComputerMachine::start(artifact, profile(), &[addon], &[]).unwrap();

        assert_eq!(
            ComputerAdvanceOutcome::WaitingForHostQuota,
            computer.advance(64, 64, 0).unwrap(),
        );
        let request = match computer.advance(64, 64, 1).unwrap() {
            ComputerAdvanceOutcome::HostRequestBatch(batch) => batch.requests[0].clone(),
            other => panic!("unexpected outcome: {other:?}"),
        };
        assert_eq!(("app", "entry"), (&*request.namespace, &*request.name));
        computer
            .resume_host_request(request.id, HostResponse::Success(HostValueInput::Unit))
            .unwrap();
    }

    #[test]
    fn process_v2_resolves_machine_addons_and_maps_host_failure() {
        let child = crate::execution::fixtures::capability_artifact(true, true, 1, 0);
        let child_bytes = crate::test_encode::encode_artifact(child.decoded()).unwrap();
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let addon = CapabilityBinding::new("app", "entry", 1, 2, &operations);
        let owned = [OwnedCapabilityBinding::copy_from(&addon)];
        admit_session(child.clone(), profile(), &owned).unwrap();

        assert_eq!(
            ProcessFailureReason::Incompatible.status(),
            process_v2_result_with_addons(&child_bytes, &[], None),
        );
        assert_eq!(
            ProcessFailureReason::Trapped.status(),
            process_v2_result_with_addons(
                &child_bytes,
                &[addon],
                Some(HostFailure::new(
                    HostFailureKind::Unavailable,
                    "Addon is unavailable",
                )),
            ),
        );
    }

    fn process_v2_result_with_addons(
        child: &[u8],
        addons: &[CapabilityBinding<'_>],
        failure: Option<HostFailure>,
    ) -> i32 {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        filesystem
            .write_file(
                &owner,
                &path("/home/child", filesystem.limits()),
                child,
                true,
            )
            .unwrap();
        let parent = crate::execution::fixtures::process_v2_run_artifact(
            &"/home/child".encode_utf16().collect::<Vec<_>>(),
            &[0, 0],
        );
        let mut computer =
            ComputerMachine::start_in_filesystem(parent, profile(), addons, &[], filesystem, owner)
                .unwrap();
        loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::HostRequestBatch(batch) => {
                    assert_eq!(1, batch.requests.len());
                    let request = &batch.requests[0];
                    assert_eq!(TaskId::ROOT.get(), request.task_id);
                    assert_eq!(("app", "entry"), (&*request.namespace, &*request.name));
                    computer.terminal_mut().push_text("x").unwrap();
                    assert_eq!(
                        Some(ComputerTerminalEventKind::Text),
                        computer.terminal_await_event().unwrap(),
                    );
                    computer
                        .resume_host_request(
                            request.id,
                            HostResponse::Failure(failure.expect("host failure is configured")),
                        )
                        .unwrap();
                }
                ComputerAdvanceOutcome::Halted(Some(ComputerValue::I32(result))) => {
                    assert_eq!(
                        ComputerError::NoActiveTerminalEvent,
                        computer.terminal_finish_event().unwrap_err(),
                    );
                    return result;
                }
                other => panic!("unexpected addon process outcome: {other:?}"),
            }
        }
    }

    fn process_v2_exit_result(code: i32) -> (i32, Option<Box<[u16]>>) {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        let child = crate::execution::fixtures::process_v2_exit_artifact(code);
        let child = crate::test_encode::encode_artifact(child.decoded()).unwrap();
        filesystem
            .write_file(&owner, &path("/home/child", &limits), &child, true)
            .unwrap();
        let parent = crate::execution::fixtures::process_v2_run_artifact(
            &"/home/child".encode_utf16().collect::<Vec<_>>(),
            &[0, 0],
        );
        let mut computer =
            ComputerMachine::start_in_filesystem(parent, profile(), &[], &[], filesystem, owner)
                .unwrap();
        let status = loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::Halted(Some(ComputerValue::I32(status))) => break status,
                other => panic!("unexpected process-v2 exit outcome: {other:?}"),
            }
        };
        let diagnostic = computer.take_process_diagnostic(TaskId::ROOT);
        (status, diagnostic)
    }

    fn run_filesystem_artifact(
        artifact: crate::VerifiedArtifact,
        filesystem: ComputerFileSystem,
        capability: FileCapability,
    ) -> (ComputerMachine, i32) {
        let mut computer = ComputerMachine::start_in_filesystem(
            artifact,
            profile(),
            &[],
            &[],
            filesystem,
            capability,
        )
        .unwrap();
        let result = loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::Halted(Some(ComputerValue::I32(result))) => break result,
                other => panic!("unexpected filesystem text outcome: {other:?}"),
            }
        };
        (computer, result)
    }

    #[test]
    fn filesystem_text_write_creates_utf8_through_the_machine() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let filesystem = ComputerFileSystem::with_limits(limits);
        let artifact =
            crate::execution::fixtures::filesystem_write_text_artifact("/home/note", "λ😀");

        let (computer, result) = run_filesystem_artifact(artifact, filesystem, owner);

        assert_eq!(0, result);
        assert_eq!(
            "λ😀".as_bytes(),
            computer
                .filesystem
                .read_file_for_test(&path("/home/note", &limits))
                .unwrap()
                .as_slice(),
        );
    }

    #[test]
    fn filesystem_text_write_replaces_existing_bytes_through_the_machine() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let note = path("/home/note", &limits);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        filesystem.write_file(&owner, &note, b"old", false).unwrap();
        let artifact =
            crate::execution::fixtures::filesystem_write_text_artifact("/home/note", "new");

        let (computer, result) = run_filesystem_artifact(artifact, filesystem, owner);

        assert_eq!(0, result);
        assert_eq!(
            b"new",
            computer
                .filesystem
                .read_file_for_test(&note)
                .unwrap()
                .as_slice(),
        );
    }

    #[test]
    fn filesystem_text_write_preserves_previous_bytes_on_quota_failure() {
        let mut limits = FileSystemLimits::testing();
        limits.maximum_file_bytes = 4;
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let note = path("/home/note", &limits);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        filesystem.write_file(&owner, &note, b"old", false).unwrap();
        let artifact =
            crate::execution::fixtures::filesystem_write_text_artifact("/home/note", "larger");

        let (computer, result) = run_filesystem_artifact(artifact, filesystem, owner);

        assert_eq!(-10, result);
        assert_eq!(
            b"old",
            computer
                .filesystem
                .read_file_for_test(&note)
                .unwrap()
                .as_slice(),
        );
    }

    #[test]
    fn filesystem_text_write_can_replace_system_files() {
        let limits = FileSystemLimits::testing();
        let capability = FileCapability::new(path("/", &limits), FileRights::OWNER);
        let boot = path("/boot/init", &limits);
        let filesystem = ComputerFileSystem::with_system_image(
            limits,
            rom_with_executable("/boot/init", b"original", &limits),
        )
        .unwrap();
        let artifact =
            crate::execution::fixtures::filesystem_write_text_artifact("/boot/init", "changed");

        let (computer, result) = run_filesystem_artifact(artifact, filesystem, capability);

        assert_eq!(0, result);
        assert_eq!(
            b"changed",
            computer
                .filesystem
                .read_file_for_test(&boot)
                .unwrap()
                .as_slice(),
        );
    }

    #[test]
    fn host_filesystem_inspection_sees_the_virtual_root_independently_of_guest_authority() {
        let limits = FileSystemLimits::testing();
        let guest_home = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let source = path("/home/source.kt", &limits);
        let mut filesystem = ComputerFileSystem::with_system_image(
            limits,
            rom_with_executable("/boot/init", b"rom", &limits),
        )
        .unwrap();
        filesystem
            .write_file(&guest_home, &source, b"fun main() = Unit", false)
            .unwrap();
        let computer = ComputerMachine::start_in_filesystem(
            crate::execution::fixtures::filesystem_conformance_artifact(),
            profile(),
            &[],
            &[],
            filesystem,
            guest_home,
        )
        .unwrap();

        let root = computer.filesystem_stat(&path("/", &limits)).unwrap();
        assert_eq!(ComputerFileKind::Directory, root.metadata.kind);
        let listing = computer
            .filesystem_list(&path("/", &limits), None, 3)
            .unwrap();
        assert_eq!(
            ["bin", "boot", "home"],
            listing
                .entries
                .iter()
                .map(|entry| entry.name.as_ref())
                .collect::<Vec<_>>()
                .as_slice(),
        );
        let source = computer.filesystem_stat(&source).unwrap();
        assert_eq!(ComputerFileKind::File, source.metadata.kind);
        assert_eq!(17, source.metadata.logical_size);
        assert!(!source.metadata.executable);
    }

    #[test]
    fn host_filesystem_listing_pages_in_stable_name_order() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        for name in ["c.kt", "a.kt", "b.kt"] {
            filesystem
                .write_file(
                    &owner,
                    &path(&format!("/home/{name}"), &limits),
                    name.as_bytes(),
                    false,
                )
                .unwrap();
        }
        let computer = ComputerMachine::start_in_filesystem(
            crate::execution::fixtures::filesystem_conformance_artifact(),
            profile(),
            &[],
            &[],
            filesystem,
            owner,
        )
        .unwrap();

        let first = computer
            .filesystem_list(&path("/home", &limits), None, 2)
            .unwrap();
        assert_eq!(
            ["a.kt", "b.kt"],
            first
                .entries
                .iter()
                .map(|entry| entry.name.as_ref())
                .collect::<Vec<_>>()
                .as_slice(),
        );
        assert!(!first.complete);

        let second = computer
            .filesystem_list(&path("/home", &limits), Some("b.kt"), 2)
            .unwrap();
        assert_eq!(
            ["c.kt"],
            second
                .entries
                .iter()
                .map(|entry| entry.name.as_ref())
                .collect::<Vec<_>>()
                .as_slice(),
        );
        assert!(second.complete);
    }

    #[test]
    fn host_filesystem_read_is_chunk_bounded_and_rejects_stale_generation() {
        let mut limits = FileSystemLimits::testing();
        limits.maximum_io_bytes = 4;
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let source = path("/home/source.kt", &limits);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        filesystem
            .write_file(&owner, &source, b"abcdefgh", false)
            .unwrap();
        let mut computer = ComputerMachine::start_in_filesystem(
            crate::execution::fixtures::filesystem_conformance_artifact(),
            profile(),
            &[],
            &[],
            filesystem,
            owner.clone(),
        )
        .unwrap();
        let generation = computer
            .filesystem_stat(&source)
            .unwrap()
            .metadata
            .generation;

        let first = computer.filesystem_read(&source, 0, 4, generation).unwrap();
        assert_eq!(b"abcd", first.bytes.as_ref());
        assert_eq!(4, first.next_offset);
        assert!(!first.eof);

        computer
            .filesystem
            .write_file(&owner, &source, b"replacement", false)
            .unwrap();
        assert_eq!(
            Err(ComputerFileReadError::StaleGeneration {
                expected: generation,
                actual: computer
                    .filesystem_stat(&source)
                    .unwrap()
                    .metadata
                    .generation,
            }),
            computer.filesystem_read(&source, first.next_offset, 4, generation),
        );
    }

    #[test]
    fn filesystem_capability_persists_text_and_isolates_computer_identities() {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let root = std::env::temp_dir()
            .join("compukters-computer-filesystem-tests")
            .join(format!(
                "{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let limits = FileSystemLimits::testing();
        let store = WorldFileSystemStore::open(&root, limits).unwrap();
        let first_id = ComputerId::from_bytes([1; 16]);
        let second_id = ComputerId::from_bytes([2; 16]);
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let filesystem = store
            .open_computer(first_id, Arc::new(empty_rom(&limits)))
            .unwrap();
        let artifact = crate::execution::fixtures::filesystem_conformance_artifact();
        let mut computer = ComputerMachine::start_in_filesystem(
            artifact,
            profile(),
            &[],
            &[],
            filesystem,
            owner.clone(),
        )
        .unwrap();

        let result = loop {
            match computer.advance(128, 128, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::Halted(Some(ComputerValue::I32(value))) => break value,
                other => panic!("unexpected filesystem conformance outcome: {other:?}"),
            }
        };
        assert_eq!(filesystem_status(), result);
        let generation = computer.filesystem.generation();
        drop(computer);
        store.flush(first_id, generation).unwrap();

        let first = store
            .open_computer(first_id, Arc::new(empty_rom(&limits)))
            .unwrap();
        assert_eq!(
            b"fun main() = 42\n",
            first
                .read_file_for_test(&path("/home/project/main.kt", &limits))
                .unwrap()
                .as_slice(),
        );
        let second = store
            .open_computer(second_id, Arc::new(empty_rom(&limits)))
            .unwrap();
        assert_eq!(
            Err(FileSystemError::NotFound),
            second.stat(&owner, &path("/home/project/main.kt", &limits))
        );
        store.close().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn filesystem_text_response_is_bounded_before_guest_materialization() {
        let mut constrained = profile();
        constrained.maximum_inbound_utf16_code_units = 2;
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::filesystem_conformance_artifact(),
            constrained,
            &[],
            &[],
        )
        .unwrap();

        loop {
            match computer.advance(128, 128, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::UncaughtException(diagnostic) => {
                    assert!(diagnostic.contains("Filesystem quota was exceeded"));
                    break;
                }
                other => panic!("unexpected bounded filesystem outcome: {other:?}"),
            }
        }
    }

    #[test]
    fn filesystem_game_test_artifacts_are_committed_and_reproducible() {
        for (name, artifact) in filesystem_game_test_artifacts() {
            let generated = crate::test_encode::encode_artifact(artifact.decoded()).unwrap();
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name);
            assert_eq!(std::fs::read(path).unwrap(), generated, "{name} changed");
        }
    }

    #[test]
    #[ignore = "explicitly rewrites committed GameTest artifacts"]
    fn regenerate_filesystem_game_test_artifacts() {
        for (name, artifact) in filesystem_game_test_artifacts() {
            let generated = crate::test_encode::encode_artifact(artifact.decoded()).unwrap();
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(name);
            std::fs::write(path, generated).unwrap();
        }
    }

    fn filesystem_game_test_artifacts() -> [(&'static str, VerifiedArtifact); 13] {
        [
            (
                "fleet-timer.cpkt",
                crate::execution::fixtures::timer_unit_artifact(2),
            ),
            (
                "fleet-redstone-input.cpkt",
                crate::execution::fixtures::redstone_i32_artifact(0, false, &[2]),
            ),
            (
                "fleet-redstone-output.cpkt",
                crate::execution::fixtures::redstone_i32_artifact(5, false, &[]),
            ),
            (
                "fleet-terminal.cpkt",
                crate::execution::fixtures::stdio_conformance_artifact(&[]),
            ),
            (
                "fleet-compiler-source.cpkt",
                crate::execution::fixtures::filesystem_write_text_artifact(
                    "/home/main.kt",
                    "fun main() = 42",
                ),
            ),
            (
                "fleet-compiler.cpkt",
                crate::execution::fixtures::compiler_compile_artifact(
                    &"/home/main.kt".encode_utf16().collect::<Vec<_>>(),
                    &"/home/main".encode_utf16().collect::<Vec<_>>(),
                ),
            ),
            (
                "fleet-host-request.cpkt",
                crate::execution::fixtures::capability_artifact(true, true, 1, 0),
            ),
            (
                "filesystem-write.cpkt",
                crate::execution::fixtures::filesystem_conformance_artifact(),
            ),
            (
                "filesystem-write-alternate.cpkt",
                crate::execution::fixtures::filesystem_alternate_marker_artifact(),
            ),
            (
                "filesystem-compilation-source.cpkt",
                crate::execution::fixtures::filesystem_compilation_source_artifact(),
            ),
            (
                "filesystem-read.cpkt",
                crate::execution::fixtures::filesystem_recovery_reader_artifact(),
            ),
            (
                "process-terminal-child.cpkt",
                crate::execution::fixtures::process_terminal_child_artifact(),
            ),
            (
                "process-copy-executable.cpkt",
                crate::execution::fixtures::process_copy_executable_artifact(),
            ),
        ]
    }

    fn path(value: &str, limits: &FileSystemLimits) -> VirtualPath {
        VirtualPath::parse_utf8(value, limits).unwrap()
    }

    fn empty_rom(limits: &FileSystemLimits) -> SystemImage {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"CPKTSYS\0");
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&0_u16.to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        let digest = Sha256::digest(&bytes);
        bytes.extend_from_slice(&digest);
        SystemImage::admit(bytes.into(), limits).unwrap()
    }

    fn rom_with_executable(path: &str, content: &[u8], limits: &FileSystemLimits) -> SystemImage {
        let path = path.as_bytes();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"CPKTSYS\0");
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&0_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u32.to_le_bytes());
        bytes.extend_from_slice(&(path.len() as u32).to_le_bytes());
        bytes.extend_from_slice(path);
        bytes.push(2);
        bytes.push(1);
        bytes.extend_from_slice(&0_u16.to_le_bytes());
        bytes.extend_from_slice(&(content.len() as u64).to_le_bytes());
        bytes.extend_from_slice(content);
        let digest = Sha256::digest(&bytes);
        bytes.extend_from_slice(&digest);
        SystemImage::admit(bytes.into(), limits).unwrap()
    }

    fn filesystem_status() -> i32 {
        "fun main() = 42\n"
            .encode_utf16()
            .fold(0_i32, |hash, unit| {
                hash.wrapping_mul(31).wrapping_add(i32::from(unit))
            })
            .wrapping_add("main.kt".encode_utf16().fold(0_i32, |hash, unit| {
                hash.wrapping_mul(31).wrapping_add(i32::from(unit))
            }))
    }

    pub(super) fn compiler_computer(
        source_bytes: &[u8],
        existing_output: Option<&[u8]>,
    ) -> (ComputerMachine, FileCapability, VirtualPath, VirtualPath) {
        compiler_computer_with_abi(source_bytes, existing_output, false)
    }

    pub(super) fn compiler_computer_with_abi(
        source_bytes: &[u8],
        existing_output: Option<&[u8]>,
        paired: bool,
    ) -> (ComputerMachine, FileCapability, VirtualPath, VirtualPath) {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let source = path("/home/main.kt", &limits);
        let output = path("/home/main", &limits);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        filesystem
            .write_file(&owner, &source, source_bytes, false)
            .unwrap();
        if let Some(bytes) = existing_output {
            filesystem.write_file(&owner, &output, bytes, true).unwrap();
        }
        let make_artifact = if paired {
            crate::execution::fixtures::compiler_compile_v2_artifact
        } else {
            crate::execution::fixtures::compiler_compile_artifact
        };
        let artifact = make_artifact(
            &"/home/main.kt".encode_utf16().collect::<Vec<_>>(),
            &"/home/main".encode_utf16().collect::<Vec<_>>(),
        );
        let computer = ComputerMachine::start_in_filesystem(
            artifact,
            profile(),
            &[],
            &[],
            filesystem,
            owner.clone(),
        )
        .unwrap();
        (computer, owner, source, output)
    }

    fn deployment_fixture(existing: Option<&[u8]>) -> (ComputerMachine, VirtualPath, Arc<[u8]>) {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let output = path("/home/demo", &limits);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        if let Some(bytes) = existing {
            filesystem.write_file(&owner, &output, bytes, true).unwrap();
        }
        let root = crate::execution::fixtures::two_block_artifact(1, 1);
        let computer =
            ComputerMachine::start_in_filesystem(root, profile(), &[], &[], filesystem, owner)
                .unwrap();
        let replacement = crate::execution::fixtures::two_block_artifact(2, 1);
        let bytes: Arc<[u8]> =
            Arc::from(crate::test_encode::encode_artifact(replacement.decoded()).unwrap());
        (computer, output, bytes)
    }

    pub(super) fn next_compilation_request(computer: &mut ComputerMachine) -> CompilationRequest {
        loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::CompilationRequested(request) => return request,
                other => panic!("unexpected compiler outcome: {other:?}"),
            }
        }
    }

    fn advance_to_canonical_read(computer: &mut ComputerMachine) {
        loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::WaitingForTerminalEvent => return,
                other => panic!("unexpected canonical input outcome: {other:?}"),
            }
        }
    }

    fn termination_fixture(child: VerifiedArtifact) -> ComputerMachine {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let mut fs = ComputerFileSystem::with_limits(limits);
        for (name, artifact) in [
            ("/home/child", child),
            (
                "/home/leaf",
                crate::execution::fixtures::empty_loop_artifact(1),
            ),
        ] {
            let bytes = crate::test_encode::encode_artifact(artifact.decoded()).unwrap();
            fs.write_file(&owner, &path(name, &limits), &bytes, true)
                .unwrap();
        }
        fs.write_file(
            &owner,
            &path("/home/source.kt", &limits),
            b"fun main() {}",
            true,
        )
        .unwrap();
        let parent = crate::execution::fixtures::process_v2_run_artifact(
            &"/home/child".encode_utf16().collect::<Vec<_>>(),
            &[0, 0],
        );
        let mut computer =
            ComputerMachine::start_in_filesystem(parent, profile(), &[], &[], fs, owner).unwrap();
        loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::ProcessEntered(_) => break,
                ComputerAdvanceOutcome::SliceExhausted => {}
                other => panic!("unexpected entry: {other:?}"),
            }
        }
        computer
    }

    fn terminate_key(action: TerminalKeyAction) -> TerminalKeyEvent {
        TerminalKeyEvent::new(
            TerminalKey::C,
            action,
            TerminalModifiers::new(TerminalModifiers::CONTROL).unwrap(),
        )
    }

    #[test]
    fn ctrl_c_terminates_a_busy_child_without_guest_input_and_preserves_files() {
        let mut computer = termination_fixture(crate::execution::fixtures::empty_loop_artifact(1));
        for _ in 0..3 {
            assert_eq!(
                ComputerAdvanceOutcome::SliceExhausted,
                computer.advance(8, 8, 8).unwrap()
            );
        }
        let generation = computer.filesystem_generation();
        computer
            .terminal_mut()
            .write_utf16(&"preserved output".encode_utf16().collect::<Vec<_>>())
            .unwrap();
        while computer.terminal_mut().push_text("stale input").is_ok() {}
        computer
            .submit_terminal_key(terminate_key(TerminalKeyAction::Press))
            .unwrap();
        assert_eq!(
            ComputerAdvanceOutcome::ProcessExited(1),
            computer.advance(0, 0, 0).unwrap()
        );
        assert_eq!(generation, computer.filesystem_generation());
        let text: String = computer
            .terminal()
            .logical_cells()
            .map(|cell| char::from_u32(cell.code_point()).unwrap())
            .collect();
        assert!(text.contains("preserved output"));
        computer
            .submit_terminal_key(terminate_key(TerminalKeyAction::Repeat))
            .unwrap();
        assert_eq!(None, computer.terminal_await_event().unwrap());
        loop {
            match computer.advance(64, 64, 64).unwrap() {
                ComputerAdvanceOutcome::Halted(Some(ComputerValue::I32(130))) => break,
                ComputerAdvanceOutcome::SliceExhausted => {}
                other => panic!("unexpected parent result: {other:?}"),
            }
        }
    }

    #[test]
    fn ctrl_c_unwinds_nested_children_in_lifecycle_order() {
        let child = crate::execution::fixtures::process_v2_run_artifact(
            &"/home/leaf".encode_utf16().collect::<Vec<_>>(),
            &[0, 0],
        );
        let mut computer = termination_fixture(child);
        loop {
            match computer.advance(64, 64, 64).unwrap() {
                ComputerAdvanceOutcome::ProcessEntered(2) => break,
                ComputerAdvanceOutcome::SliceExhausted => {}
                other => panic!("unexpected nested entry: {other:?}"),
            }
        }
        computer
            .submit_terminal_key(terminate_key(TerminalKeyAction::Press))
            .unwrap();
        assert_eq!(
            ComputerAdvanceOutcome::ProcessExited(2),
            computer.advance(0, 0, 0).unwrap()
        );
        computer
            .submit_terminal_key(terminate_key(TerminalKeyAction::Repeat))
            .unwrap();
        assert_eq!(
            ComputerAdvanceOutcome::ProcessExited(1),
            computer.advance(0, 0, 0).unwrap()
        );
        assert_eq!(1, computer.sessions.len());
        assert_eq!(None, computer.pending_termination);
    }

    #[test]
    fn ctrl_c_cancels_pending_compilation_before_resuming_parent() {
        let child = crate::execution::fixtures::compiler_compile_artifact(
            &"/home/source.kt".encode_utf16().collect::<Vec<_>>(),
            &"/home/output".encode_utf16().collect::<Vec<_>>(),
        );
        let mut computer = termination_fixture(child);
        loop {
            match computer.advance(64, 64, 64).unwrap() {
                ComputerAdvanceOutcome::CompilationRequested(_) => break,
                ComputerAdvanceOutcome::SliceExhausted => {}
                other => panic!("unexpected compilation: {other:?}"),
            }
        }
        computer
            .submit_terminal_key(terminate_key(TerminalKeyAction::Press))
            .unwrap();
        assert_eq!(
            ComputerAdvanceOutcome::ProcessExited(1),
            computer.advance(0, 0, 0).unwrap()
        );
        assert!(computer.pending_compilation.is_none());
    }

    #[test]
    fn ctrl_c_is_delivered_to_an_idle_shell_and_plain_c_remains_input() {
        let mut computer = termination_fixture(crate::execution::fixtures::empty_loop_artifact(1));
        computer.sessions[1].executable.as_mut().unwrap().0 =
            VirtualPath::parse_utf8("/bin/shell", &FileSystemLimits::testing()).unwrap();
        computer
            .submit_terminal_key(terminate_key(TerminalKeyAction::Press))
            .unwrap();
        assert_eq!(None, computer.pending_termination);
        assert_eq!(
            Some(ComputerTerminalEventKind::Key),
            computer.terminal_await_event().unwrap()
        );
        assert_eq!(67, computer.terminal_event_key().unwrap());
        assert_eq!(
            TerminalModifiers::CONTROL,
            computer.terminal_event_modifiers().unwrap()
        );
        computer.terminal_finish_event().unwrap();
        computer
            .submit_terminal_key(TerminalKeyEvent::new(
                TerminalKey::C,
                TerminalKeyAction::Press,
                TerminalModifiers::default(),
            ))
            .unwrap();
        assert_eq!(
            Some(ComputerTerminalEventKind::Key),
            computer.terminal_await_event().unwrap()
        );
        assert_eq!(67, computer.terminal_event_key().unwrap());
    }

    #[test]
    fn process_lifetime_events_bracket_the_real_child_execution() {
        let limits = FileSystemLimits::testing();
        let owner = FileCapability::new(path("/home", &limits), FileRights::OWNER);
        let mut filesystem = ComputerFileSystem::with_limits(limits);
        let child = crate::execution::fixtures::two_block_artifact(1, 1);
        let bytes = crate::test_encode::encode_artifact(child.decoded()).unwrap();
        filesystem
            .write_file(&owner, &path("/home/child", &limits), &bytes, true)
            .unwrap();
        let parent = crate::execution::fixtures::process_v2_run_artifact(
            &"/home/child".encode_utf16().collect::<Vec<_>>(),
            &[0, 0],
        );
        let mut computer =
            ComputerMachine::start_in_filesystem(parent, profile(), &[], &[], filesystem, owner)
                .unwrap();
        let mut events = Vec::new();
        loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted => {}
                ComputerAdvanceOutcome::ProcessEntered(id) => {
                    assert_eq!(2, computer.sessions.len());
                    events.push((true, id));
                }
                ComputerAdvanceOutcome::ProcessExited(id) => {
                    assert_eq!(1, computer.sessions.len());
                    events.push((false, id));
                }
                ComputerAdvanceOutcome::Halted(Some(ComputerValue::I32(0))) => break,
                other => panic!("unexpected process lifetime outcome: {other:?}"),
            }
        }
        assert_eq!(vec![(true, 1), (false, 1)], events);
    }

    #[cfg(feature = "fleet-scheduler")]
    #[test]
    fn fleet_adoption_distinguishes_unpublished_and_in_flight_requests() {
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let binding = CapabilityBinding::new("app", "entry", 1, 2, &operations);
        let mut machine = ComputerMachine::start(
            crate::execution::fixtures::capability_artifact(true, true, 1, 0),
            profile(),
            &[binding],
            &[],
        )
        .unwrap();
        assert_eq!(
            machine.advance(64, 64, 0).unwrap(),
            ComputerAdvanceOutcome::WaitingForHostQuota
        );
        assert!(machine.fleet_attachable_with_timers(&[]));
        let _ = external_request(&mut machine);
        assert!(!machine.fleet_attachable_with_timers(&[]));
    }

    #[cfg(feature = "fleet-scheduler")]
    #[test]
    fn local_queries_yield_to_a_runnable_process() {
        let start = || {
            ComputerMachine::start(
                crate::execution::fixtures::pid_queries_artifact(2),
                profile(),
                &[],
                &[],
            )
            .unwrap()
        };
        let mut computer = start();
        let mut child = start().sessions.pop().unwrap();
        child.scope_id = 1;
        child.local.background = true;
        computer.sessions.push(child);
        computer.local.supervised = true;
        for expected in [0, 1] {
            assert_eq!(
                computer.advance_counted(64, 64, 0, 64, true).unwrap(),
                (ComputerAdvanceOutcome::SliceExhausted, 1)
            );
            assert_eq!(computer.active_frame().scope_id, expected);
        }
    }

    #[test]
    fn background_request_survives_exhausted_host_quota() {
        let artifact = crate::execution::fixtures::capability_artifact(true, true, 1, 0);
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let bindings = [CapabilityBinding::new("app", "entry", 1, 2, &operations)];
        let mut computer =
            ComputerMachine::start(artifact.clone(), profile(), &bindings, &[]).unwrap();
        let parent = external_request(&mut computer);
        let mut child = ComputerMachine::start(artifact, profile(), &bindings, &[]).unwrap();
        let mut frame = child.sessions.pop().unwrap();
        frame.scope_id = 1;
        frame.local.background = true;
        computer.sessions.push(frame);
        computer.local.supervised = true;

        assert_eq!(
            computer.advance(64, 64, 0).unwrap(),
            ComputerAdvanceOutcome::WaitingForHostQuota
        );
        let request = external_request(&mut computer);
        assert_eq!(request.scope, 1);
        assert_ne!(request.id, parent.id);
        #[cfg(feature = "fleet-scheduler")]
        {
            // The parent's allowance exposed the child but did not pay for it.
            computer.local.active = 0;
            let mut pending = std::collections::HashSet::from([(parent.task_id, parent.id)]);
            computer.update_host_admission(&pending);
            assert!(computer.ready_peer());
            assert_eq!(external_request(&mut computer).id, request.id);
            pending.insert((request.task_id, request.id));
            computer.update_host_admission(&pending);
        }
        // Once both waits have owners, neither process should keep polling.
        assert!(!computer.ready_peer());
        assert_eq!(external_request(&mut computer).id, parent.id);
    }

    #[test]
    fn external_replies_route_to_their_own_live_process_and_never_rebind() {
        let artifact = crate::execution::fixtures::capability_artifact(true, true, 1, 0);
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let bindings = [CapabilityBinding::new("app", "entry", 1, 2, &operations)];
        let mut computer =
            ComputerMachine::start(artifact.clone(), profile(), &bindings, &[]).unwrap();
        let parent = external_request(&mut computer);
        // Suspend a parent that already owns a pending request, as a nested process does.
        let mut child = ComputerMachine::start(artifact, profile(), &bindings, &[]).unwrap();
        let mut frame = child.sessions.pop().unwrap();
        frame.scope_id = 1;
        computer.sessions.push(frame);
        computer.local.active = 1;
        let child_request = external_request(&mut computer);
        assert_eq!(parent.task_id, child_request.task_id);
        assert_eq!((parent.scope, child_request.scope), (0, 1));
        assert_ne!(parent.id, child_request.id);
        computer
            .resume_host_request_for(
                parent.task_id,
                parent.id,
                HostResponse::Success(HostValueInput::Unit),
            )
            .unwrap();
        assert_eq!(
            ComputerError::InvalidRequestId,
            computer
                .resume_host_request_for(
                    parent.task_id,
                    parent.id,
                    HostResponse::Success(HostValueInput::Unit)
                )
                .unwrap_err()
        );
        computer
            .resume_host_request_for(
                child_request.task_id,
                child_request.id,
                HostResponse::Success(HostValueInput::Unit),
            )
            .unwrap();
        computer.sessions.pop().unwrap();
        computer.local.active = 0;
        computer
            .external_requests
            .retain(|request| request.scope_id != 1);
        assert_eq!(
            ComputerError::InvalidRequestId,
            computer
                .resume_host_request_for(
                    child_request.task_id,
                    child_request.id,
                    HostResponse::Success(HostValueInput::Unit)
                )
                .unwrap_err()
        );
        assert_eq!(None, halt(&mut computer));
        assert!(computer.external_requests.is_empty());
    }

    fn external_request(computer: &mut ComputerMachine) -> super::ComputerHostRequest {
        loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted => {}
                ComputerAdvanceOutcome::HostRequestBatch(batch) => {
                    assert_eq!(1, batch.requests.len());
                    return batch.requests[0].clone();
                }
                other => panic!("unexpected external request outcome: {other:?}"),
            }
        }
    }

    fn halt(computer: &mut ComputerMachine) -> Option<ComputerValue> {
        loop {
            match computer.advance(64, 64, u32::MAX).unwrap() {
                ComputerAdvanceOutcome::SliceExhausted
                | ComputerAdvanceOutcome::ProcessEntered(_)
                | ComputerAdvanceOutcome::ProcessReplaced { .. }
                | ComputerAdvanceOutcome::ProcessExited(_) => {}
                ComputerAdvanceOutcome::Halted(value) => return value,
                other => panic!("unexpected compiler completion outcome: {other:?}"),
            }
        }
    }

    pub(super) fn profile() -> ExecutionProfile {
        ExecutionProfile {
            heap_bytes: 1024 * 1024,
            frame_storage_bytes: 1024 * 1024,
            maximum_call_depth: 64,
            maximum_coroutines: 64,
            maximum_channels: 64,
            maximum_channel_values: 4096,
            maximum_host_requests: 64,
            maximum_events: 64,
            maximum_slice_budget: u32::MAX,
            compiler_abi: [0; 32],
            platform_abi: [0; 32],
            maximum_host_arguments: 16,
            maximum_outbound_utf16_code_units: 4096,
            maximum_inbound_utf16_code_units: 4096,
            maximum_accepted_responses: 64,
            entry_argument_limits: crate::EntryArgumentLimits {
                maximum_count: 64,
                maximum_code_units_per_argument: 4096,
                maximum_total_code_units: 16_384,
            },
        }
    }

    #[test]
    fn root_vm_fault_keeps_the_detection_frame_and_all_callers_with_bytecode_fallback() {
        let mut computer = ComputerMachine::start(
            crate::execution::fixtures::nested_fault_artifact(),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        assert!(matches!(
            computer.advance(64, 64, 8).unwrap(),
            ComputerAdvanceOutcome::Faulted(VmFault::ReachedUnreachable)
        ));
        let trace = computer.failure_stacktrace();
        let frames = trace.lines().collect::<Vec<_>>();
        assert_eq!(3, frames.len(), "{trace}");
        assert!(frames[0].contains("block 2, instruction 0"), "{trace}");
        assert!(frames[1].contains("block 1, instruction 1"), "{trace}");
        assert!(frames[2].contains("block 0, instruction 1"), "{trace}");
    }
}

#[path = "checkpoint/computer.rs"]
#[allow(dead_code)]
mod checkpoint_state;

pub use crate::execution::checkpoint::CheckpointError as ComputerCheckpointError;
pub use checkpoint_state::{ComputerCheckpointLimits, ComputerRestoreEnvironment};
