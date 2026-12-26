use crate::{EntryArguments, VerifiedArtifact};

use super::{
    error::{AdmissionError, RunError},
    host::{
        AccountingSnapshot, AdvanceOutcome, CapabilityBinding, EntryArgumentLimits, EntryValue,
        ExecutionProfile, HostFailure, HostFailureKind, HostRequestBatchView, HostResponse,
        HostValueInput, HostValueSlot, HostValueType, HostValueView, ManagedAllocationFailure,
        QuotaExhaustion, QuotaKind, RequestId, ResolvedCapability, ResolvedOperation, ResumeError,
        TaskId, MAXIMUM_HOST_FAILURE_DETAIL_BYTES,
    },
    image::{AdmittedReference, ExecutionImage, ExecutionProfile as ImageProfile},
    machine::{Machine, MachineResourceSnapshot},
    requests::{
        HostRequestIdentity, PendingHostRequest, PendingRequestTable, RequestTableError,
        RequestTableLimits,
    },
    value::{EntryArgument, RuntimeValue},
};

/// Scheduler counters only. A full accounting snapshot also finalizes the trace digest.
#[derive(Clone, Copy)]
pub(crate) struct ExecutionCost {
    pub fixed: u64,
    pub dynamic: u64,
    pub maintenance: u64,
}

impl ExecutionCost {
    pub(crate) fn guest(self) -> u128 {
        u128::from(self.fixed) + u128::from(self.dynamic)
    }
}

pub struct Session {
    machine: Machine,
    capabilities: Box<[Option<ResolvedCapability>]>,
    entry_arguments: Box<[EntryArgument]>,
    outbound_utf16: Box<[u16]>,
    inbound_utf16: Box<[u16]>,
    outbound_bytes: Box<[u8]>,
    inbound_bytes: Box<[u8]>,
    inbound_is_bytes: bool,
    failure_detail: [u8; MAXIMUM_HOST_FAILURE_DETAIL_BYTES],
    failure_detail_length: usize,
    argument_slots: Box<[HostValueSlot]>,
    argument_count: usize,
    pending_requests: PendingRequestTable,
    terminal: Option<SessionTerminal>,
    next_request_id: u64,
    preparing_request: Option<PreparingRequest>,
    maximum_slice_budget: u32,
    inbound_length: usize,
    resuming_host_reference: bool,
    replies: std::collections::VecDeque<QueuedReply>,
    maximum_replies: usize,
    published_requests: u64,
    accepted_responses: u64,
    entry_argument_limits: EntryArgumentLimits,
    entry_contract: EntryArguments,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SessionResourceSnapshot {
    pub accounting: AccountingSnapshot,
    pub machine: MachineResourceSnapshot,
}

#[derive(Clone, Copy, Debug)]
struct PreparingRequest {
    id: RequestId,
    task: TaskId,
    capability: u32,
    operation: u32,
    argument: usize,
    string_offset: u32,
}

struct QueuedReply {
    task: TaskId,
    request: RequestId,
    value: CopiedReply,
}
enum CopiedReply {
    Scalar(Option<RuntimeValue>),
    String(Vec<u16>),
    ByteArray(Vec<u8>),
    Record(super::host::HostRecordValue),
    Failure(super::host::OwnedHostFailure),
}

#[derive(Clone, Copy, Debug)]
enum SessionTerminal {
    HostFailed(HostFailureKind),
    Faulted(super::error::VmFault),
    QuotaExhausted(QuotaExhaustion),
}

struct CapabilityResolution {
    capabilities: Box<[Option<ResolvedCapability>]>,
    mask: u32,
}

impl core::fmt::Debug for Session {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("Session")
            .field("capability_count", &self.capabilities.len())
            .field("entry_capacity", &self.entry_arguments.len())
            .field("outbound_utf16_capacity", &self.outbound_utf16.len())
            .field("inbound_utf16_capacity", &self.inbound_utf16.len())
            .field("pending_requests", &self.pending_requests)
            .field("terminal", &self.terminal)
            .finish_non_exhaustive()
    }
}

impl Session {
    #[cfg(feature = "fleet-scheduler")]
    pub(crate) fn can_transfer_requests(&self) -> bool {
        self.preparing_request.is_none() && !self.resuming_host_reference
    }

    #[cfg(feature = "fleet-scheduler")]
    pub(crate) fn pending_request_count(&self) -> usize {
        self.pending_requests.requests().len()
    }

    pub(crate) fn requests_accounted_for(
        &self,
        is_internal: impl Fn(TaskId, RequestId) -> bool,
    ) -> bool {
        // Queued replies already belong to the session and resume under the next grant.
        self.pending_requests.requests().iter().all(|request| {
            let identity = request.identity();
            is_internal(identity.task(), identity.request())
        })
    }

    #[cfg(feature = "jit-diagnostics")]
    pub(crate) fn jit_call_report(&self) -> String {
        self.machine.jit_call_report()
    }
    #[cfg(all(feature = "baseline-jit", feature = "guest-benchmark"))]
    pub(crate) fn precompile(&mut self) {
        self.machine.precompile();
        self.enable_jit();
    }

    #[cfg(feature = "baseline-jit")]
    pub(crate) fn jit_statistics(&self) -> super::jit::Statistics {
        self.machine.jit_statistics()
    }

    #[cfg(feature = "baseline-jit")]
    pub(crate) fn enable_jit(&mut self) {
        self.machine.jit_enabled = true;
    }

    #[cfg(feature = "execution-prototype")]
    pub(crate) fn use_reference_execution(&mut self) {
        self.machine.use_reference_execution();
    }

    #[cfg(feature = "execution-prototype")]
    pub(crate) fn prepare_execution(
        &mut self,
        mode: super::prototype::ExecutionMode,
    ) -> Result<super::prototype::PreparationStats, AdmissionError> {
        self.machine.prepare_execution(mode)
    }

    #[cfg(feature = "program-sharing-benchmark")]
    pub(crate) fn shared_code_identity(&self) -> (usize, Option<usize>) {
        self.machine.shared_code_identity()
    }

    #[cfg(feature = "program-sharing-benchmark")]
    pub(crate) fn allocation_layout_identity(&self) -> usize {
        self.machine.allocation_layout_identity()
    }

    #[cfg(feature = "program-sharing-benchmark")]
    pub(crate) fn write_memory_statistics(
        &self,
        process: usize,
        output: &mut dyn core::fmt::Write,
    ) -> core::fmt::Result {
        self.machine.write_memory_statistics(process, output)
    }

    pub(crate) fn failure_stack(&self) -> super::machine::FailureStack {
        self.machine.failure_stack()
    }

    pub(crate) fn exception_diagnostic(&self, artifact: &VerifiedArtifact) -> String {
        self.machine.exception_diagnostic(artifact.decoded())
    }

    /// Reads the bounded class/message/cause diagnostic using the admitted artifact's metadata.
    /// Returns an empty string when no exception is pending, and rejects a different artifact.
    /// This read does not advance execution or expose a managed reference.
    pub fn uncaught_exception_diagnostic(
        &self,
        artifact: &VerifiedArtifact,
    ) -> Result<String, super::error::DiagnosticError> {
        if !self.machine.owns_artifact(artifact) {
            return Err(super::error::DiagnosticError::ArtifactMismatch);
        }
        Ok(self.exception_diagnostic(artifact))
    }

    pub fn admit(
        artifact: VerifiedArtifact,
        profile: ExecutionProfile,
        bindings: &[CapabilityBinding<'_>],
    ) -> Result<Self, AdmissionError> {
        Self::admit_with_trace(artifact, profile, bindings, true)
    }

    pub(crate) fn admit_untraced(
        artifact: VerifiedArtifact,
        profile: ExecutionProfile,
        bindings: &[CapabilityBinding<'_>],
    ) -> Result<Self, AdmissionError> {
        Self::admit_with_trace(artifact, profile, bindings, false)
    }

    fn admit_with_trace(
        artifact: VerifiedArtifact,
        profile: ExecutionProfile,
        bindings: &[CapabilityBinding<'_>],
        trace_enabled: bool,
    ) -> Result<Self, AdmissionError> {
        let entry_contract = artifact.entry().arguments;
        let CapabilityResolution {
            capabilities,
            mask: capability_mask,
        } = resolve_capabilities(&artifact, bindings)?;
        let maximum_host_arguments = checked_usize(profile.maximum_host_arguments)?;
        let outbound_capacity = checked_usize(profile.maximum_outbound_utf16_code_units)?;
        let inbound_capacity = checked_usize(profile.maximum_inbound_utf16_code_units)?;
        let maximum_slice_budget = profile.maximum_slice_budget;
        let entry_argument_limits = profile.entry_argument_limits;
        let image_profile = ImageProfile {
            heap_bytes: profile.heap_bytes,
            frame_storage_bytes: profile.frame_storage_bytes,
            maximum_call_depth: profile.maximum_call_depth,
            maximum_coroutines: profile.maximum_coroutines,
            maximum_channels: profile.maximum_channels,
            maximum_channel_values: profile.maximum_channel_values,
            maximum_host_requests: profile.maximum_host_requests,
            maximum_events: profile.maximum_events,
            maximum_slice_budget: profile.maximum_slice_budget,
            compiler_abi: profile.compiler_abi,
            platform_abi: profile.platform_abi,
            capability_mask,
            host_references: Box::<[AdmittedReference]>::default(),
        };
        let image = ExecutionImage::admit_with_capabilities(
            artifact,
            image_profile,
            capabilities.as_ref(),
        )?;
        let machine = if trace_enabled {
            Machine::new(image)?
        } else {
            Machine::new_untraced(image)?
        };
        let entry_arguments = initialized_entries(maximum_host_arguments)?;
        let argument_slots = empty_argument_slots(maximum_host_arguments)?;
        let outbound_utf16 = zeroed_u16(outbound_capacity)?;
        let inbound_utf16 = zeroed_u16(inbound_capacity)?;
        let maximum_host_requests = checked_usize(profile.maximum_host_requests)?;
        let maximum_total_arguments = maximum_host_requests
            .checked_mul(maximum_host_arguments)
            .ok_or(AdmissionError::StoragePlanOverflow)?;
        let maximum_total_utf16 = maximum_host_requests
            .checked_mul(outbound_capacity)
            .ok_or(AdmissionError::StoragePlanOverflow)?;
        let pending_requests = PendingRequestTable::new(RequestTableLimits {
            maximum_requests: maximum_host_requests,
            maximum_arguments_per_request: maximum_host_arguments,
            maximum_total_arguments,
            maximum_utf16_per_request: outbound_capacity,
            maximum_total_utf16,
            maximum_merge_entries_per_request: 0,
            maximum_total_merge_entries: 0,
        });
        Ok(Self {
            machine,
            capabilities,
            entry_arguments,
            outbound_utf16,
            inbound_utf16,
            outbound_bytes: zeroed_u8(super::host::MAXIMUM_HOST_BYTE_ARRAY_BYTES)?,
            inbound_bytes: zeroed_u8(super::host::MAXIMUM_HOST_BYTE_ARRAY_BYTES)?,
            inbound_is_bytes: false,
            failure_detail: [0; MAXIMUM_HOST_FAILURE_DETAIL_BYTES],
            failure_detail_length: 0,
            argument_slots,
            argument_count: 0,
            pending_requests,
            terminal: None,
            next_request_id: 1,
            preparing_request: None,
            maximum_slice_budget,
            inbound_length: 0,
            resuming_host_reference: false,
            replies: std::collections::VecDeque::new(),
            maximum_replies: maximum_host_requests,
            published_requests: 0,
            accepted_responses: 0,
            entry_argument_limits,
            entry_contract,
        })
    }

    pub fn start(&mut self, arguments: &[EntryValue<'_>]) -> Result<(), RunError> {
        let expected = match self.entry_contract {
            EntryArguments::None => 0,
            EntryArguments::StringArray => 1,
        };
        if arguments.len() != expected {
            return Err(RunError::EntryArity {
                expected: expected as u16,
                supplied: u16::try_from(arguments.len()).unwrap_or(u16::MAX),
            });
        }
        if matches!(self.entry_contract, EntryArguments::StringArray)
            && !matches!(arguments, [EntryValue::StringArray(_)])
        {
            return Err(RunError::EntryType { parameter: 0 });
        }
        if arguments.len() > self.entry_arguments.len() {
            return Err(RunError::EntryArity {
                expected: u16::try_from(self.entry_arguments.len()).unwrap_or(u16::MAX),
                supplied: u16::try_from(arguments.len()).unwrap_or(u16::MAX),
            });
        }
        for (index, source) in arguments.iter().enumerate() {
            self.entry_arguments[index] = match *source {
                EntryValue::I32(value) => EntryArgument::unowned(RuntimeValue::I32(value)),
                EntryValue::I64(value) => EntryArgument::unowned(RuntimeValue::I64(value)),
                EntryValue::F32(value) => EntryArgument::unowned(RuntimeValue::F32(value)),
                EntryValue::F64(value) => EntryArgument::unowned(RuntimeValue::F64(value)),
                EntryValue::Bool(value) => EntryArgument::unowned(RuntimeValue::Bool(value)),
                EntryValue::Char(value) => EntryArgument::unowned(RuntimeValue::Char(value)),
                EntryValue::StringArray(values) => self
                    .machine
                    .materialize_entry_string_array(values, self.entry_argument_limits)?,
            };
        }
        self.machine.start(&self.entry_arguments[..arguments.len()])
    }

    pub fn advance(
        &mut self,
        guest_budget: u32,
        maintenance_budget: u32,
    ) -> Result<AdvanceOutcome<'_>, RunError> {
        self.advance_with_retirement_limit(guest_budget, maintenance_budget, u32::MAX)
    }

    pub fn advance_with_retirement_limit(
        &mut self,
        guest_budget: u32,
        maintenance_budget: u32,
        retirement_limit: u32,
    ) -> Result<AdvanceOutcome<'_>, RunError> {
        self.advance_with_retired(guest_budget, maintenance_budget, retirement_limit)
            .map(|(outcome, _)| outcome)
    }

    pub(crate) fn advance_with_retired(
        &mut self,
        guest_budget: u32,
        maintenance_budget: u32,
        retirement_limit: u32,
    ) -> Result<(AdvanceOutcome<'_>, u32), RunError> {
        let mut remaining_retirements = retirement_limit;
        let outcome = self.advance_with_remaining_retirements(
            guest_budget,
            maintenance_budget,
            &mut remaining_retirements,
        )?;
        Ok((outcome, retirement_limit - remaining_retirements))
    }

    fn advance_with_remaining_retirements<'a>(
        &'a mut self,
        guest_budget: u32,
        maintenance_budget: u32,
        remaining_retirements: &mut u32,
    ) -> Result<AdvanceOutcome<'a>, RunError> {
        if let Some(terminal) = self.terminal {
            return Ok(match terminal {
                SessionTerminal::HostFailed(kind) => AdvanceOutcome::HostFailed(HostFailure::new(
                    kind,
                    core::str::from_utf8(&self.failure_detail[..self.failure_detail_length])
                        .expect("accepted host failure detail must remain valid UTF-8"),
                )),
                SessionTerminal::Faulted(fault) => AdvanceOutcome::Faulted(fault),
                SessionTerminal::QuotaExhausted(exhaustion) => {
                    AdvanceOutcome::QuotaExhausted(exhaustion)
                }
            });
        }
        if let Some(outcome) = self.machine.terminal_outcome() {
            return self.map_machine_outcome(outcome, 0, 0, remaining_retirements);
        }
        // Outbound arguments still belong to the currently suspended Guest call.
        // Finish copying them before replies can temporarily switch to another task.
        if self.preparing_request.is_some()
            && !self.resuming_host_reference
            && !self.machine.record_response_pending()
        {
            return self.advance_request_preparation(guest_budget, maintenance_budget);
        }
        // A queued response may temporarily switch the active task and allocate.
        // Finish the current Guest instruction and its collection before doing so:
        // both the collector's root cursor and pending instruction belong to that task.
        if !self.replies.is_empty()
            && !self.resuming_host_reference
            && !self.machine.record_response_pending()
            && (self.machine.collection_active() || self.machine.has_pending_guest_instruction())
        {
            return self.run_and_map(guest_budget, maintenance_budget, remaining_retirements);
        }
        if !self.resuming_host_reference && !self.machine.record_response_pending() {
            while let Some(reply) = self.replies.pop_front() {
                let result = match reply.value {
                    CopiedReply::Scalar(value) => {
                        self.machine
                            .complete_task_capability(reply.task, reply.request, value)
                    }
                    CopiedReply::Failure(failure) => {
                        let role = match failure.kind() {
                            HostFailureKind::EndOfFile | HostFailureKind::InputOutput => 8,
                            _ => 7,
                        };
                        self.machine.complete_task_host_failure(
                            reply.task,
                            reply.request,
                            role,
                            failure.detail(),
                        )
                    }
                    CopiedReply::ByteArray(bytes) => {
                        self.inbound_bytes[..bytes.len()].copy_from_slice(&bytes);
                        self.inbound_length = bytes.len();
                        self.inbound_is_bytes = true;
                        self.machine
                            .begin_task_byte_array_response(reply.task, reply.request)
                            .map(|pending| self.resuming_host_reference = pending)
                    }
                    CopiedReply::String(units) => {
                        self.inbound_is_bytes = false;
                        self.inbound_utf16[..units.len()].copy_from_slice(&units);
                        self.inbound_length = units.len();
                        self.machine
                            .begin_task_host_response(reply.task, reply.request, units.is_empty())
                            .map(|pending| self.resuming_host_reference = pending)
                    }
                    CopiedReply::Record(value) => {
                        self.machine
                            .begin_task_record_response(reply.task, reply.request, value)
                    }
                };
                if let Err(fault) = result {
                    return self.establish_fault(fault);
                }
                if self.resuming_host_reference || self.machine.record_response_pending() {
                    break;
                }
            }
        }
        if self.machine.record_response_pending() {
            let outcome = self
                .machine
                .run_record_slice(guest_budget, maintenance_budget)?;
            if !self.machine.record_response_pending()
                && matches!(outcome, super::error::Outcome::SliceExhausted)
            {
                if let Err(fault) = self.machine.finish_task_host_response() {
                    return self.establish_fault(fault);
                }
            }
            // Materialization advances an accepted reply without retiring Guest instructions.
            // Do not report unrelated parked requests as a zero-progress host wait: the caller
            // must be able to continue the bounded response work and its following Guest slice.
            // A record is published atomically; Guest execution resumes in the next ordinary slice.
            if matches!(outcome, super::error::Outcome::SliceExhausted) {
                return Ok(AdvanceOutcome::SliceExhausted);
            }
            return self.map_machine_outcome(outcome, 0, 0, remaining_retirements);
        }
        if !self.machine.has_active_task()
            && !self.pending_requests.is_empty()
            && !self.resuming_host_reference
            && self.preparing_request.is_none()
        {
            return self.request_outcome().map_err(|_| RunError::NotRunnable);
        }
        if self.preparing_request.is_some() {
            return self.advance_request_preparation(guest_budget, maintenance_budget);
        }
        if self.resuming_host_reference {
            let before_guest = self.guest_units();
            let before_maintenance = self.machine.consumed_maintenance_cost();
            let outcome = self.machine.run_capability_reference_slice(
                if self.inbound_is_bytes {
                    super::text::HostReferenceSource::ByteArray(
                        &self.inbound_bytes[..self.inbound_length],
                    )
                } else {
                    super::text::HostReferenceSource::String(
                        &self.inbound_utf16[..self.inbound_length],
                    )
                },
                guest_budget,
                maintenance_budget,
            )?;
            self.resuming_host_reference = self.machine.capability_reference_response_pending();
            if !self.resuming_host_reference
                && self.machine.has_task_host_response()
                && matches!(outcome, super::error::Outcome::SliceExhausted)
            {
                if let Err(fault) = self.machine.finish_task_host_response() {
                    return self.establish_fault(fault);
                }
            }
            // Like record staging, accepted String/ByteArray replies make bounded progress
            // without retiring Guest instructions or creating a fresh host request.
            if matches!(outcome, super::error::Outcome::SliceExhausted) {
                return Ok(AdvanceOutcome::SliceExhausted);
            }
            return self.map_machine_outcome(
                outcome,
                guest_budget.saturating_sub(self.guest_units().saturating_sub(before_guest) as u32),
                maintenance_budget.saturating_sub(
                    self.machine
                        .consumed_maintenance_cost()
                        .saturating_sub(before_maintenance) as u32,
                ),
                remaining_retirements,
            );
        }
        self.run_and_map(guest_budget, maintenance_budget, remaining_retirements)
    }

    fn run_and_map(
        &mut self,
        guest_budget: u32,
        maintenance_budget: u32,
        remaining_retirements: &mut u32,
    ) -> Result<AdvanceOutcome<'_>, RunError> {
        let before_guest = self.guest_units();
        let before_maintenance = self.machine.consumed_maintenance_cost();
        let before_retirements = self.machine.retired_instructions();
        let outcome = self.machine.run_slice_with_retirement_limit(
            guest_budget,
            maintenance_budget,
            *remaining_retirements,
        )?;
        *remaining_retirements = remaining_retirements.saturating_sub(
            u32::try_from(self.machine.retired_instructions() - before_retirements)
                .unwrap_or(u32::MAX),
        );
        let used_guest = self.guest_units().saturating_sub(before_guest);
        let used_maintenance = self
            .machine
            .consumed_maintenance_cost()
            .saturating_sub(before_maintenance);
        self.map_machine_outcome(
            outcome,
            guest_budget.saturating_sub(u32::try_from(used_guest).unwrap_or(u32::MAX)),
            maintenance_budget.saturating_sub(u32::try_from(used_maintenance).unwrap_or(u32::MAX)),
            remaining_retirements,
        )
    }

    pub(crate) fn minimum_guest_budget(&self) -> u32 {
        self.machine.minimum_run_budget()
    }

    fn guest_units(&self) -> u64 {
        self.machine
            .consumed_fixed_cost()
            .saturating_add(self.machine.consumed_dynamic_cost())
    }

    fn map_machine_outcome(
        &mut self,
        outcome: super::error::Outcome,
        guest_budget: u32,
        maintenance_budget: u32,
        remaining_retirements: &mut u32,
    ) -> Result<AdvanceOutcome<'_>, RunError> {
        match outcome {
            super::error::Outcome::SliceExhausted => {
                if self.pending_requests.is_empty() {
                    Ok(AdvanceOutcome::SliceExhausted)
                } else {
                    self.request_outcome().map_err(|_| RunError::NotRunnable)
                }
            }
            super::error::Outcome::TasksWaiting => {
                if self.pending_requests.is_empty() {
                    Ok(AdvanceOutcome::SliceExhausted)
                } else {
                    self.request_outcome().map_err(|_| RunError::NotRunnable)
                }
            }
            super::error::Outcome::HostRequest => {
                let before_guest = self.guest_units();
                if !self.begin_request()? {
                    if let Some(terminal) = self.terminal {
                        return Ok(match terminal {
                            SessionTerminal::HostFailed(kind) => {
                                AdvanceOutcome::HostFailed(HostFailure::new(
                                    kind,
                                    core::str::from_utf8(
                                        &self.failure_detail[..self.failure_detail_length],
                                    )
                                    .expect("accepted host failure detail must remain valid UTF-8"),
                                ))
                            }
                            SessionTerminal::Faulted(fault) => AdvanceOutcome::Faulted(fault),
                            SessionTerminal::QuotaExhausted(exhaustion) => {
                                AdvanceOutcome::QuotaExhausted(exhaustion)
                            }
                        });
                    }
                    return Ok(AdvanceOutcome::SliceExhausted);
                }
                let guest_budget = guest_budget.saturating_sub(
                    u32::try_from(self.guest_units().saturating_sub(before_guest))
                        .unwrap_or(u32::MAX),
                );
                if self.machine.has_active_task()
                    && guest_budget >= self.machine.minimum_run_budget()
                    && *remaining_retirements != 0
                {
                    self.run_and_map(guest_budget, maintenance_budget, remaining_retirements)
                } else {
                    self.request_outcome().map_err(|_| RunError::NotRunnable)
                }
            }
            super::error::Outcome::AllocationExhausted(exhaustion) => Ok(
                AdvanceOutcome::AllocationExhausted(ManagedAllocationFailure {
                    diagnostic: exhaustion.diagnostic,
                    collection_attempted: exhaustion.collection_attempted,
                }),
            ),
            super::error::Outcome::Halted(value) => match value {
                None => {
                    self.pending_requests.clear();
                    Ok(AdvanceOutcome::Halted(None))
                }
                Some(value) => match runtime_view(value) {
                    Some(value) => {
                        self.pending_requests.clear();
                        Ok(AdvanceOutcome::Halted(Some(value)))
                    }
                    None => self.establish_fault(super::error::VmFault::InvalidValueType),
                },
            },
            super::error::Outcome::Crashed(trap) => Ok(AdvanceOutcome::Crashed(trap)),
            super::error::Outcome::UncaughtException => {
                self.pending_requests.clear();
                Ok(AdvanceOutcome::UncaughtException)
            }
            super::error::Outcome::Faulted(fault) => Ok(AdvanceOutcome::Faulted(fault)),
        }
    }

    pub fn resume(
        &mut self,
        request_id: RequestId,
        response: HostResponse<'_>,
    ) -> Result<(), ResumeError> {
        self.resume_for(TaskId::ROOT, request_id, response)
    }

    pub(crate) fn pending_host_request_for(
        &self,
        task: TaskId,
        request: RequestId,
    ) -> Option<super::host::HostRequestView<'_>> {
        let batch = HostRequestBatchView::new(self.pending_requests.requests(), &self.capabilities);
        (0..batch.len())
            .filter_map(|index| batch.get(index))
            .find(|pending| pending.task_id() == task && pending.id() == request)
    }

    pub fn resume_for(
        &mut self,
        task: TaskId,
        request_id: RequestId,
        response: HostResponse<'_>,
    ) -> Result<(), ResumeError> {
        if self.terminal.is_some() || self.machine.terminal_outcome().is_some() {
            return Err(ResumeError::NoPendingRequest);
        }
        let identity = HostRequestIdentity::new(task, request_id);
        let pending = self.pending_requests.get(identity).ok_or_else(|| {
            if self
                .pending_requests
                .requests()
                .iter()
                .any(|request| request.identity().request() == request_id)
            {
                ResumeError::WrongTask
            } else if self
                .pending_requests
                .requests()
                .iter()
                .any(|request| request.identity().task() == task)
            {
                ResumeError::WrongRequestId
            } else {
                ResumeError::NoPendingRequest
            }
        })?;
        let expected = self
            .capabilities
            .get(pending.capability() as usize)
            .and_then(Option::as_ref)
            .and_then(|capability| capability.operations.get(pending.operation() as usize))
            .ok_or(ResumeError::NoPendingRequest)?;
        if let HostResponse::Success(input) = response {
            if input.value_type() != expected.result {
                return Err(ResumeError::WrongResponseType);
            }
            if let HostValueInput::ByteArray(bytes) = input {
                if bytes.len() > self.inbound_bytes.len() {
                    return Err(ResumeError::ResponseTooLarge);
                }
            }
            if let HostValueInput::String(units) = input {
                if units.len() > self.inbound_utf16.len() {
                    return Err(ResumeError::ResponseTooLarge);
                }
            }
        }
        if let HostResponse::Success(HostValueInput::Record(record)) = response {
            if !expected
                .result_record
                .as_ref()
                .is_some_and(|schema| schema.accepts(record, self.inbound_utf16.len()))
            {
                return Err(ResumeError::WrongResponseType);
            }
        }
        if let HostResponse::Failure(failure) = response {
            if failure.detail().is_empty() {
                return Err(ResumeError::InvalidFailureDetail);
            }
            if failure.detail().len() > self.failure_detail.len() {
                return Err(ResumeError::ResponseTooLarge);
            }
            if failure.kind() == HostFailureKind::Cancelled {
                self.failure_detail[..failure.detail().len()]
                    .copy_from_slice(failure.detail().as_bytes());
                self.failure_detail_length = failure.detail().len();
                self.terminal = Some(SessionTerminal::HostFailed(failure.kind()));
                self.accept_response(request_id, response);
                let _ = self.pending_requests.take(identity);
                return Ok(());
            }
        }
        if self.replies.is_empty()
            && !self.resuming_host_reference
            && !self.machine.record_response_pending()
            && self.preparing_request.is_none()
            && !self.machine.collection_active()
            && !self.machine.has_pending_guest_instruction()
        {
            if let HostResponse::Success(HostValueInput::String(units)) = response {
                self.inbound_is_bytes = false;
                self.inbound_utf16[..units.len()].copy_from_slice(units);
                match self
                    .machine
                    .begin_task_host_response(task, request_id, units.is_empty())
                {
                    Ok(pending) => {
                        self.inbound_length = units.len();
                        self.resuming_host_reference = pending;
                    }
                    Err(fault) => self.terminal = Some(SessionTerminal::Faulted(fault)),
                }
                self.accept_response(request_id, response);
                let _ = self.pending_requests.take(identity);
                return Ok(());
            }
        }
        if self.replies.len() >= self.maximum_replies {
            return Err(ResumeError::ResponseTooLarge);
        }
        let copied = match response {
            HostResponse::Failure(failure) => {
                CopiedReply::Failure(super::host::OwnedHostFailure::copy_from(failure))
            }
            HostResponse::Success(input) => match input {
                HostValueInput::Unit => CopiedReply::Scalar(None),
                HostValueInput::I32(value) => CopiedReply::Scalar(Some(RuntimeValue::I32(value))),
                HostValueInput::I64(value) => CopiedReply::Scalar(Some(RuntimeValue::I64(value))),
                HostValueInput::F32(value) => CopiedReply::Scalar(Some(RuntimeValue::F32(value))),
                HostValueInput::F64(value) => CopiedReply::Scalar(Some(RuntimeValue::F64(value))),
                HostValueInput::Bool(value) => CopiedReply::Scalar(Some(RuntimeValue::Bool(value))),
                HostValueInput::Char(value) => CopiedReply::Scalar(Some(RuntimeValue::Char(value))),
                HostValueInput::String(units) => CopiedReply::String(units.to_vec()),
                HostValueInput::Record(value) => CopiedReply::Record(value.clone()),
                HostValueInput::ByteArray(bytes) => CopiedReply::ByteArray(bytes.to_vec()),
            },
        };
        if self.replies.is_empty()
            && !self.resuming_host_reference
            && !self.machine.record_response_pending()
        {
            if let CopiedReply::Scalar(value) = copied {
                self.machine
                    .complete_task_capability(task, request_id, value)
                    .map_err(|_| ResumeError::WrongResponseType)?;
                self.accept_response(request_id, response);
                let _ = self.pending_requests.take(identity);
                return Ok(());
            }
        }
        self.replies.push_back(QueuedReply {
            task,
            request: request_id,
            value: copied,
        });
        self.accept_response(request_id, response);
        let _ = self.pending_requests.take(identity);
        Ok(())
    }

    pub(crate) fn resume_internal(
        &mut self,
        request_id: RequestId,
        response: HostResponse<'_>,
    ) -> Result<(), ResumeError> {
        self.resume_internal_for(TaskId::ROOT, request_id, response)
    }

    pub(crate) fn internal_response_type(
        &self,
        task: TaskId,
        request_id: RequestId,
    ) -> Option<HostValueType> {
        let pending = self
            .pending_requests
            .get(HostRequestIdentity::new(task, request_id))?;
        self.capabilities
            .get(pending.capability() as usize)?
            .as_ref()?
            .operations
            .get(pending.operation() as usize)
            .map(|operation| operation.result)
    }

    pub(crate) fn resume_internal_for(
        &mut self,
        task: TaskId,
        request_id: RequestId,
        response: HostResponse<'_>,
    ) -> Result<(), ResumeError> {
        self.resume_for(task, request_id, response)?;
        self.published_requests = self
            .published_requests
            .checked_sub(1)
            .expect("an internal response always follows a published request");
        self.accepted_responses = self
            .accepted_responses
            .checked_sub(1)
            .expect("an internal response is always accepted");
        Ok(())
    }

    pub(crate) fn retired_instructions(&self) -> u64 {
        self.machine.retired_instructions()
    }

    pub(crate) fn execution_cost(&self) -> ExecutionCost {
        ExecutionCost {
            fixed: self.machine.consumed_fixed_cost(),
            dynamic: self.machine.consumed_dynamic_cost(),
            maintenance: self.machine.consumed_maintenance_cost(),
        }
    }

    pub fn accounting(&self) -> AccountingSnapshot {
        let cost = self.execution_cost();
        AccountingSnapshot {
            fixed_guest_units: cost.fixed,
            dynamic_guest_units: cost.dynamic,
            maintenance_units: cost.maintenance,
            entered_blocks: self.machine.entered_blocks(),
            executed_instructions: self.machine.executed_instructions(),
            retired_instructions: self.machine.retired_instructions(),
            published_requests: self.published_requests,
            accepted_responses: self.accepted_responses,
            trace_digest: self.machine.trace_digest(),
        }
    }

    #[cfg(test)]
    pub(super) fn test_collector_active(&self) -> bool {
        self.machine.test_collector_active()
    }

    #[cfg(test)]
    pub(super) fn test_preparing_request(&self) -> bool {
        self.preparing_request.is_some()
    }

    #[cfg(test)]
    pub(super) fn test_peak_active_frame_bytes(&self) -> u32 {
        self.machine.test_peak_active_frame_bytes()
    }

    #[cfg(test)]
    pub(super) fn test_collect_runtime_roots(&mut self) -> bool {
        if !self.machine.test_record_collection_safe() {
            return false;
        }
        self.machine.test_collect_exception_roots().unwrap();
        true
    }

    /// Parked internal requests do not make a session idle while execution or reply staging remains.
    pub(crate) fn has_runnable_work(&self) -> bool {
        self.machine.has_active_task()
            || self.preparing_request.is_some()
            || self.resuming_host_reference
            || self.machine.record_response_pending()
            || !self.replies.is_empty()
    }

    pub(crate) fn resource_snapshot(&self) -> SessionResourceSnapshot {
        let mut machine = self.machine.resource_snapshot();
        let reply_bytes = self.replies.capacity() * core::mem::size_of::<QueuedReply>()
            + self
                .replies
                .iter()
                .map(|reply| match &reply.value {
                    CopiedReply::Scalar(_) => 0,
                    CopiedReply::String(units) => units.capacity() * 2,
                    CopiedReply::ByteArray(bytes) => bytes.capacity(),
                    CopiedReply::Record(value) => value.resident_bytes(),
                    CopiedReply::Failure(failure) => failure.detail().len(),
                })
                .sum::<usize>();
        machine.mutable_resident_bytes = machine
            .mutable_resident_bytes
            .saturating_add(reply_bytes as u64)
            .saturating_add((self.outbound_bytes.len() + self.inbound_bytes.len()) as u64)
            .saturating_add(
                self.pending_requests
                    .requests()
                    .iter()
                    .map(|r| r.bytes().len() as u64)
                    .sum::<u64>(),
            );
        SessionResourceSnapshot {
            accounting: self.accounting(),
            machine,
        }
    }

    fn begin_request(&mut self) -> Result<bool, RunError> {
        let Some(next_request_id) = self.next_request_id.checked_add(1) else {
            self.terminal = Some(SessionTerminal::Faulted(
                super::error::VmFault::AccountingOverflow,
            ));
            return Ok(false);
        };
        let id = RequestId::new(self.next_request_id).ok_or(RunError::NotRunnable)?;
        let task = match self.machine.current_task() {
            Ok(task) => task,
            Err(fault) => {
                self.terminal = Some(SessionTerminal::Faulted(fault));
                return Ok(false);
            }
        };
        let prepared = (|| {
            let suspension = self.machine.capability_suspension()?;
            if suspension.arguments.len() > self.argument_slots.len() {
                return Err(super::error::VmFault::InvalidStoragePlan);
            }
            let schema = self
                .capabilities
                .get(suspension.capability as usize)
                .and_then(Option::as_ref)
                .and_then(|capability| capability.operations.get(suspension.operation as usize))
                .ok_or(super::error::VmFault::InvalidResolvedId)?;
            let mut outbound_used = 0_u32;
            let mut outbound_bytes_used = 0_u32;
            let mut contains_string = false;
            for (index, register) in suspension.arguments.iter().copied().enumerate() {
                if schema.arguments.get(index) == Some(&super::host::HostValueType::ByteArray) {
                    let length = self.machine.capability_byte_array_length(register)?;
                    self.argument_slots[index] = HostValueSlot::ByteArray {
                        start: outbound_bytes_used,
                        length,
                    };
                    outbound_bytes_used = outbound_bytes_used
                        .checked_add(length)
                        .ok_or(super::error::VmFault::AccountingOverflow)?;
                } else if let Some(super::host::HostValueType::CharArrayRange { start, end }) =
                    schema.arguments.get(index)
                {
                    contains_string = true;
                    let (_, length) = self
                        .machine
                        .capability_char_array_range(register, *start, *end)?;
                    self.argument_slots[index] = HostValueSlot::String {
                        start: outbound_used,
                        length,
                    };
                    outbound_used = outbound_used
                        .checked_add(length)
                        .ok_or(super::error::VmFault::AccountingOverflow)?;
                } else if schema.arguments.get(index) == Some(&super::host::HostValueType::String) {
                    contains_string = true;
                    let length = self.machine.capability_string_length(register)?;
                    self.argument_slots[index] = HostValueSlot::String {
                        start: outbound_used,
                        length,
                    };
                    outbound_used = outbound_used
                        .checked_add(length)
                        .ok_or(super::error::VmFault::AccountingOverflow)?;
                } else {
                    let value = self.machine.capability_argument(register)?;
                    let slot =
                        runtime_slot(value).ok_or(super::error::VmFault::UnsupportedInstruction)?;
                    self.argument_slots[index] = slot;
                }
            }
            Ok((
                suspension.capability,
                suspension.operation,
                suspension.arguments.len(),
                outbound_used,
                contains_string,
                outbound_bytes_used,
            ))
        })();
        let (
            capability,
            operation,
            argument_count,
            outbound_used,
            contains_string,
            outbound_bytes_used,
        ) = match prepared {
            Ok(prepared) => prepared,
            Err(fault) => {
                self.terminal = Some(SessionTerminal::Faulted(fault));
                return Ok(false);
            }
        };
        self.argument_count = argument_count;
        let outbound_limit = u64::try_from(self.outbound_utf16.len()).unwrap_or(u64::MAX);
        if u64::from(outbound_used) > outbound_limit {
            self.terminal = Some(SessionTerminal::QuotaExhausted(QuotaExhaustion {
                kind: QuotaKind::HostRequestCodeUnits,
                limit: outbound_limit,
                consumed: u64::from(outbound_used),
            }));
            return Ok(false);
        }
        if outbound_bytes_used as usize > self.outbound_bytes.len() {
            self.terminal = Some(SessionTerminal::QuotaExhausted(QuotaExhaustion {
                kind: QuotaKind::HostRequestBytes,
                limit: self.outbound_bytes.len() as u64,
                consumed: u64::from(outbound_bytes_used),
            }));
            return Ok(false);
        }
        if (contains_string && outbound_used != 0) || outbound_bytes_used != 0 {
            self.preparing_request = Some(PreparingRequest {
                id,
                task,
                capability,
                operation,
                argument: 0,
                string_offset: 0,
            });
            return Ok(false);
        }
        self.publish_prepared_request(id, task, next_request_id, capability, operation)?;
        Ok(true)
    }

    fn publish_prepared_request(
        &mut self,
        id: RequestId,
        task: TaskId,
        next_request_id: u64,
        capability: u32,
        operation: u32,
    ) -> Result<(), RunError> {
        self.next_request_id = next_request_id;
        let slots = self.argument_slots[..self.argument_count]
            .to_vec()
            .into_boxed_slice();
        let utf16_length = slots
            .iter()
            .filter_map(|slot| match slot {
                HostValueSlot::String { start, length } => start.checked_add(*length),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let utf16_length = usize::try_from(utf16_length).map_err(|_| RunError::NotRunnable)?;
        trace_request(
            &mut self.machine,
            id,
            capability,
            operation,
            &self.argument_slots[..self.argument_count],
            &self.outbound_utf16,
            &self.outbound_bytes,
        );
        let request = PendingHostRequest::ordinary(
            HostRequestIdentity::new(task, id),
            capability,
            operation,
            slots,
            self.outbound_utf16[..utf16_length]
                .to_vec()
                .into_boxed_slice(),
        );
        let byte_length = request
            .arguments()
            .iter()
            .filter_map(|slot| match slot {
                HostValueSlot::ByteArray { start, length } => start.checked_add(*length),
                _ => None,
            })
            .max()
            .unwrap_or(0) as usize;
        let request = request.with_bytes(
            self.outbound_bytes[..byte_length]
                .to_vec()
                .into_boxed_slice(),
        );
        if let Err(error) = self.pending_requests.insert(request) {
            self.terminal = Some(match error {
                RequestTableError::RequestLimit => {
                    SessionTerminal::QuotaExhausted(QuotaExhaustion {
                        kind: QuotaKind::HostRequests,
                        limit: u64::try_from(self.pending_requests.maximum_requests())
                            .unwrap_or(u64::MAX),
                        consumed: u64::try_from(self.pending_requests.requests().len() + 1)
                            .unwrap_or(u64::MAX),
                    })
                }
                _ => SessionTerminal::Faulted(super::error::VmFault::InvalidStoragePlan),
            });
            return Ok(());
        }
        self.published_requests += 1;
        if let Err(fault) = self.machine.suspend_capability_task(id) {
            self.terminal = Some(SessionTerminal::Faulted(fault));
        }
        Ok(())
    }

    fn accept_response(&mut self, request_id: RequestId, response: HostResponse<'_>) {
        self.accepted_responses += 1;
        trace_response(&mut self.machine, request_id, response);
    }

    fn advance_request_preparation(
        &mut self,
        guest_budget: u32,
        maintenance_budget: u32,
    ) -> Result<AdvanceOutcome<'_>, RunError> {
        if guest_budget == 0 || guest_budget > self.maximum_slice_budget {
            return Err(RunError::InvalidSliceBudget {
                minimum: 1,
                maximum: self.maximum_slice_budget,
                supplied: guest_budget,
            });
        }
        if maintenance_budget > self.maximum_slice_budget {
            return Err(RunError::InvalidSliceBudget {
                minimum: 0,
                maximum: self.maximum_slice_budget,
                supplied: maintenance_budget,
            });
        }
        let mut state = self.preparing_request.ok_or(RunError::NotRunnable)?;
        let mut remaining = guest_budget;
        while state.argument < self.argument_count {
            let (start, length, bytes) = match self.argument_slots[state.argument] {
                HostValueSlot::String { start, length } => (start, length, false),
                HostValueSlot::ByteArray { start, length } => (start, length, true),
                _ => {
                    state.argument += 1;
                    state.string_offset = 0;
                    continue;
                }
            };
            while state.string_offset < length && remaining != 0 {
                // One unit still covers at most eight bytes of one argument.
                // Stop at the accounting limit so the next unit faults at the
                // same point, after all preceding charges have been recorded.
                let units = if bytes {
                    let headroom = u64::MAX - self.machine.consumed_dynamic_cost();
                    (length - state.string_offset)
                        .div_ceil(8)
                        .min(remaining)
                        .min(u32::try_from(headroom).unwrap_or(u32::MAX).max(1))
                } else {
                    1
                };
                let end = state
                    .string_offset
                    .saturating_add(units.saturating_mul(8))
                    .min(length);
                let register = self
                    .machine
                    .capability_suspension()
                    .map_err(|_| RunError::NotRunnable)?
                    .arguments
                    .get(state.argument)
                    .copied()
                    .ok_or(RunError::NotRunnable)?;
                if bytes {
                    let from = start
                        .checked_add(state.string_offset)
                        .ok_or(RunError::NotRunnable)?;
                    let to = start.checked_add(end).ok_or(RunError::NotRunnable)?;
                    let destination = self
                        .outbound_bytes
                        .get_mut(from as usize..to as usize)
                        .ok_or(RunError::NotRunnable)?;
                    self.machine
                        .copy_capability_bytes(register, state.string_offset, destination)
                        .map_err(|_| RunError::NotRunnable)?;
                    state.string_offset = end;
                } else {
                    while state.string_offset < end {
                        let unit = if let Some(super::host::HostValueType::CharArrayRange {
                            start,
                            end,
                        }) = self
                            .capabilities
                            .get(state.capability as usize)
                            .and_then(Option::as_ref)
                            .and_then(|capability| {
                                capability.operations.get(state.operation as usize)
                            })
                            .and_then(|operation| operation.arguments.get(state.argument))
                        {
                            let (offset, _) = self
                                .machine
                                .capability_char_array_range(register, *start, *end)
                                .map_err(|_| RunError::NotRunnable)?;
                            self.machine
                                .capability_char_array_code_unit(
                                    register,
                                    offset + state.string_offset,
                                )
                                .map_err(|_| RunError::NotRunnable)?
                        } else {
                            self.machine
                                .capability_string_code_unit(register, state.string_offset)
                                .map_err(|_| RunError::NotRunnable)?
                        };
                        let destination = start
                            .checked_add(state.string_offset)
                            .and_then(|index| usize::try_from(index).ok())
                            .ok_or(RunError::NotRunnable)?;
                        *self
                            .outbound_utf16
                            .get_mut(destination)
                            .ok_or(RunError::NotRunnable)? = unit;
                        state.string_offset += 1;
                    }
                }
                if let Err(fault) = self.machine.charge_capability_dynamic(units) {
                    return self.establish_fault(fault);
                }
                remaining -= units;
            }
            if state.string_offset != length {
                self.preparing_request = Some(state);
                return Ok(AdvanceOutcome::SliceExhausted);
            }
            state.argument += 1;
            state.string_offset = 0;
        }
        self.preparing_request = None;
        let next_request_id = state.id.get().checked_add(1).ok_or(RunError::NotRunnable)?;
        self.publish_prepared_request(
            state.id,
            state.task,
            next_request_id,
            state.capability,
            state.operation,
        )?;
        if let Some(terminal) = self.terminal {
            return Ok(match terminal {
                SessionTerminal::HostFailed(kind) => AdvanceOutcome::HostFailed(HostFailure::new(
                    kind,
                    core::str::from_utf8(&self.failure_detail[..self.failure_detail_length])
                        .expect("accepted host failure detail must remain valid UTF-8"),
                )),
                SessionTerminal::Faulted(fault) => AdvanceOutcome::Faulted(fault),
                SessionTerminal::QuotaExhausted(exhaustion) => {
                    AdvanceOutcome::QuotaExhausted(exhaustion)
                }
            });
        }
        self.request_outcome().map_err(|_| RunError::NotRunnable)
    }

    fn request_outcome(&self) -> Result<AdvanceOutcome<'_>, super::error::VmFault> {
        if self.pending_requests.is_empty() {
            return Err(super::error::VmFault::CorruptLifecycle);
        }
        Ok(AdvanceOutcome::HostRequestBatch(HostRequestBatchView::new(
            self.pending_requests.requests(),
            &self.capabilities,
        )))
    }

    fn establish_fault(
        &mut self,
        fault: super::error::VmFault,
    ) -> Result<AdvanceOutcome<'_>, RunError> {
        self.terminal = Some(SessionTerminal::Faulted(fault));
        Ok(AdvanceOutcome::Faulted(fault))
    }

    fn establish_quota(
        &mut self,
        exhaustion: QuotaExhaustion,
    ) -> Result<AdvanceOutcome<'_>, RunError> {
        self.terminal = Some(SessionTerminal::QuotaExhausted(exhaustion));
        Ok(AdvanceOutcome::QuotaExhausted(exhaustion))
    }

    #[cfg(test)]
    pub(crate) fn test_set_next_request_id(&mut self, value: u64) {
        self.next_request_id = value;
    }

    #[cfg(test)]
    pub(super) fn test_reserved_mutable_bytes(&self) -> usize {
        self.machine.test_reserved_bytes()
            + self.entry_arguments.len() * core::mem::size_of::<EntryArgument>()
            + self.outbound_utf16.len() * core::mem::size_of::<u16>()
            + self.inbound_utf16.len() * core::mem::size_of::<u16>()
            + self.outbound_bytes.len()
            + self.inbound_bytes.len()
            + self.failure_detail.len()
            + self.argument_slots.len() * core::mem::size_of::<HostValueSlot>()
    }
}

fn trace_request(
    machine: &mut Machine,
    id: RequestId,
    capability: u32,
    operation: u32,
    arguments: &[HostValueSlot],
    utf16: &[u16],
    bytes: &[u8],
) {
    trace_field(machine, &[2]);
    trace_field(machine, &id.get().to_le_bytes());
    trace_field(machine, &capability.to_le_bytes());
    trace_field(machine, &operation.to_le_bytes());
    trace_field(
        machine,
        &u32::try_from(arguments.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    for argument in arguments {
        trace_slot(machine, *argument, utf16, bytes);
    }
}

fn trace_response(machine: &mut Machine, id: RequestId, response: HostResponse<'_>) {
    trace_field(machine, &[3]);
    trace_field(machine, &id.get().to_le_bytes());
    match response {
        HostResponse::Success(value) => {
            trace_field(machine, &[0]);
            trace_input(machine, value);
        }
        HostResponse::Failure(failure) => {
            trace_field(machine, &[1]);
            let kind = match failure.kind() {
                HostFailureKind::EndOfFile => 0,
                HostFailureKind::Unavailable => 1,
                HostFailureKind::InputOutput => 2,
                HostFailureKind::Cancelled => 3,
                HostFailureKind::Other => 4,
            };
            trace_field(machine, &[kind]);
            trace_field(machine, failure.detail().as_bytes());
        }
    }
}

fn trace_input(machine: &mut Machine, value: HostValueInput<'_>) {
    match value {
        HostValueInput::Unit => trace_field(machine, &[0]),
        HostValueInput::I32(value) => trace_scalar(machine, 1, &value.to_le_bytes()),
        HostValueInput::I64(value) => trace_scalar(machine, 2, &value.to_le_bytes()),
        HostValueInput::F32(value) => trace_scalar(machine, 3, &value.to_le_bytes()),
        HostValueInput::F64(value) => trace_scalar(machine, 4, &value.to_le_bytes()),
        HostValueInput::Bool(value) => trace_scalar(machine, 5, &[u8::from(value)]),
        HostValueInput::Char(value) => trace_scalar(machine, 6, &value.to_le_bytes()),
        HostValueInput::String(units) => trace_utf16(machine, units),
        HostValueInput::Record(value) => trace_record(machine, value),
        HostValueInput::ByteArray(bytes) => {
            trace_field(machine, &[9]);
            trace_field(machine, &(bytes.len() as u32).to_le_bytes());
            trace_field(machine, bytes);
        }
    }
}

fn trace_record(machine: &mut Machine, value: &super::host::HostRecordValue) {
    use super::host::HostRecordScalar as Value;
    trace_field(machine, &[8]);
    trace_field(machine, value.type_name.as_bytes());
    trace_field(machine, &(value.fields.len() as u32).to_le_bytes());
    for field in &value.fields {
        trace_field(machine, field.name.as_bytes());
        match &field.value {
            Value::I32(v) => trace_input(machine, HostValueInput::I32(*v)),
            Value::I64(v) => trace_input(machine, HostValueInput::I64(*v)),
            Value::F32(v) => trace_input(machine, HostValueInput::F32(*v)),
            Value::F64(v) => trace_input(machine, HostValueInput::F64(*v)),
            Value::Bool(v) => trace_input(machine, HostValueInput::Bool(*v)),
            Value::Char(v) => trace_input(machine, HostValueInput::Char(*v)),
            Value::String(v) => trace_input(machine, HostValueInput::String(v)),
            Value::Record(v) => trace_record(machine, v),
        }
    }
}

fn trace_slot(machine: &mut Machine, value: HostValueSlot, utf16: &[u16], bytes: &[u8]) {
    match value {
        HostValueSlot::Empty => trace_field(machine, &[0]),
        HostValueSlot::I32(value) => trace_scalar(machine, 1, &value.to_le_bytes()),
        HostValueSlot::I64(value) => trace_scalar(machine, 2, &value.to_le_bytes()),
        HostValueSlot::F32(value) => trace_scalar(machine, 3, &value.to_le_bytes()),
        HostValueSlot::F64(value) => trace_scalar(machine, 4, &value.to_le_bytes()),
        HostValueSlot::Bool(value) => trace_scalar(machine, 5, &[u8::from(value)]),
        HostValueSlot::Char(value) => trace_scalar(machine, 6, &value.to_le_bytes()),
        HostValueSlot::ByteArray { start, length } => {
            let data = bytes
                .get(start as usize..(start + length) as usize)
                .unwrap_or_default();
            trace_input(machine, HostValueInput::ByteArray(data));
        }
        HostValueSlot::String { start, length } => {
            let start = usize::try_from(start).unwrap_or(usize::MAX);
            let length = usize::try_from(length).unwrap_or(usize::MAX);
            let units = start
                .checked_add(length)
                .and_then(|end| utf16.get(start..end))
                .unwrap_or_default();
            trace_utf16(machine, units);
        }
    }
}

fn trace_scalar(machine: &mut Machine, tag: u8, payload: &[u8]) {
    trace_field(machine, &[tag]);
    trace_field(machine, payload);
}

fn trace_utf16(machine: &mut Machine, units: &[u16]) {
    trace_field(machine, &[7]);
    trace_field(
        machine,
        &u32::try_from(units.len()).unwrap_or(u32::MAX).to_le_bytes(),
    );
    for unit in units {
        trace_field(machine, &unit.to_le_bytes());
    }
}

fn trace_field(machine: &mut Machine, bytes: &[u8]) {
    machine.trace_host_field(bytes);
}

fn runtime_slot(value: RuntimeValue) -> Option<HostValueSlot> {
    match value {
        RuntimeValue::I32(value) => Some(HostValueSlot::I32(value)),
        RuntimeValue::I64(value) => Some(HostValueSlot::I64(value)),
        RuntimeValue::F32(value) => Some(HostValueSlot::F32(value)),
        RuntimeValue::F64(value) => Some(HostValueSlot::F64(value)),
        RuntimeValue::Bool(value) => Some(HostValueSlot::Bool(value)),
        RuntimeValue::Char(value) => Some(HostValueSlot::Char(value)),
        RuntimeValue::Null | RuntimeValue::Reference(_) => None,
    }
}

fn runtime_view(value: RuntimeValue) -> Option<HostValueView<'static>> {
    match runtime_slot(value)? {
        HostValueSlot::I32(value) => Some(HostValueView::I32(value)),
        HostValueSlot::I64(value) => Some(HostValueView::I64(value)),
        HostValueSlot::F32(value) => Some(HostValueView::F32(value)),
        HostValueSlot::F64(value) => Some(HostValueView::F64(value)),
        HostValueSlot::Bool(value) => Some(HostValueView::Bool(value)),
        HostValueSlot::Char(value) => Some(HostValueView::Char(value)),
        HostValueSlot::Empty | HostValueSlot::String { .. } | HostValueSlot::ByteArray { .. } => {
            None
        }
    }
}

fn resolve_capabilities(
    artifact: &VerifiedArtifact,
    bindings: &[CapabilityBinding<'_>],
) -> Result<CapabilityResolution, AdmissionError> {
    for (index, binding) in bindings.iter().enumerate() {
        if bindings[..index].iter().any(|prior| {
            prior.namespace() == binding.namespace()
                && prior.name() == binding.name()
                && prior.abi_major() == binding.abi_major()
        }) {
            return Err(AdmissionError::DuplicateCapabilityBinding);
        }
    }

    let decoded = artifact.decoded();
    let entry_module = decoded
        .modules
        .get(decoded.header.entry_module as usize)
        .ok_or(AdmissionError::InvalidEntry)?;
    let mut resolved = Vec::new();
    resolved
        .try_reserve_exact(decoded.capabilities.len())
        .map_err(|_| AdmissionError::AllocationFailed)?;
    let mut capability_mask = 0_u32;
    for (index, descriptor) in decoded.capabilities.iter().enumerate() {
        let namespace = entry_module
            .strings
            .get(descriptor.namespace as usize)
            .map(|range| range.slice(&decoded.bytes))
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
            .ok_or(AdmissionError::InvalidEntry)?;
        let name = entry_module
            .strings
            .get(descriptor.name as usize)
            .map(|range| range.slice(&decoded.bytes))
            .and_then(|bytes| core::str::from_utf8(bytes).ok())
            .ok_or(AdmissionError::InvalidEntry)?;
        let binding = bindings.iter().find(|binding| {
            binding.namespace() == namespace
                && binding.name() == name
                && binding.abi_major() == descriptor.abi_major
                && binding.abi_minor() >= descriptor.minimum_abi_minor
        });
        let Some(binding) = binding else {
            if descriptor.flags == 1 {
                return Err(AdmissionError::MissingCapability {
                    index: u8::try_from(index).unwrap_or(u8::MAX),
                });
            }
            resolved.push(None);
            continue;
        };
        if binding.operations().len() < descriptor.operation_count as usize {
            return Err(AdmissionError::CapabilityOperationCount {
                capability: u32::try_from(index)
                    .map_err(|_| AdmissionError::StoragePlanOverflow)?,
                required: descriptor.operation_count,
                available: u32::try_from(binding.operations().len())
                    .map_err(|_| AdmissionError::StoragePlanOverflow)?,
            });
        }
        let mut operations = Vec::new();
        operations
            .try_reserve_exact(binding.operations().len())
            .map_err(|_| AdmissionError::AllocationFailed)?;
        for (operation_index, schema) in binding.operations().iter().enumerate() {
            if !valid_merge_schema(schema) || !super::record::valid_operation(schema) {
                return Err(AdmissionError::CapabilitySchema {
                    capability: u32::try_from(index)
                        .map_err(|_| AdmissionError::StoragePlanOverflow)?,
                    operation: u32::try_from(operation_index)
                        .map_err(|_| AdmissionError::StoragePlanOverflow)?,
                });
            }
            let mut arguments = Vec::new();
            arguments
                .try_reserve_exact(schema.arguments.len())
                .map_err(|_| AdmissionError::AllocationFailed)?;
            arguments.extend_from_slice(schema.arguments);
            operations.push(ResolvedOperation {
                arguments: arguments.into_boxed_slice(),
                result: schema.result,
                asynchronous: schema.asynchronous,
                merge: schema.merge,
                result_record: schema.result_record.cloned(),
            });
        }
        if index < u32::BITS as usize {
            capability_mask |= 1_u32 << index;
        }
        resolved.push(Some(ResolvedCapability {
            namespace: boxed_str(namespace)?,
            name: boxed_str(name)?,
            abi_major: binding.abi_major(),
            abi_minor: binding.abi_minor(),
            operations: operations.into_boxed_slice(),
        }));
    }
    Ok(CapabilityResolution {
        capabilities: resolved.into_boxed_slice(),
        mask: capability_mask,
    })
}

fn valid_merge_schema(schema: &super::host::OperationSchema<'_>) -> bool {
    use super::host::{HostMergeEntrySource, HostMergeSchema, HostValueType};

    match schema.merge {
        HostMergeSchema::Ordinary => true,
        HostMergeSchema::LastWriteWins { source, .. }
            if schema.asynchronous && schema.result == HostValueType::Unit =>
        {
            match source {
                HostMergeEntrySource::ArgumentPair { key, value } => {
                    schema.arguments.get(usize::from(key)) == Some(&HostValueType::I32)
                        && schema.arguments.get(usize::from(value)) == Some(&HostValueType::I32)
                }
                HostMergeEntrySource::PackedFields {
                    argument,
                    width,
                    count,
                } => {
                    width != 0
                        && count != 0
                        && u16::from(width) * u16::from(count) <= 32
                        && schema.arguments.get(usize::from(argument)) == Some(&HostValueType::I32)
                }
            }
        }
        HostMergeSchema::LastWriteWins { .. } => false,
    }
}

fn boxed_str(value: &str) -> Result<Box<str>, AdmissionError> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(value.len())
        .map_err(|_| AdmissionError::AllocationFailed)?;
    bytes.extend_from_slice(value.as_bytes());
    String::from_utf8(bytes)
        .map(String::into_boxed_str)
        .map_err(|_| AdmissionError::InvalidEntry)
}

fn checked_usize(value: u32) -> Result<usize, AdmissionError> {
    usize::try_from(value).map_err(|_| AdmissionError::StoragePlanOverflow)
}

fn initialized_entries(length: usize) -> Result<Box<[EntryArgument]>, AdmissionError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|_| AdmissionError::AllocationFailed)?;
    values.resize(length, EntryArgument::unowned(RuntimeValue::I32(0)));
    Ok(values.into_boxed_slice())
}

fn empty_argument_slots(length: usize) -> Result<Box<[HostValueSlot]>, AdmissionError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|_| AdmissionError::AllocationFailed)?;
    values.resize(length, HostValueSlot::Empty);
    Ok(values.into_boxed_slice())
}

fn zeroed_u16(length: usize) -> Result<Box<[u16]>, AdmissionError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|_| AdmissionError::AllocationFailed)?;
    values.resize(length, 0);
    Ok(values.into_boxed_slice())
}

fn zeroed_u8(length: usize) -> Result<Box<[u8]>, AdmissionError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|_| AdmissionError::AllocationFailed)?;
    values.resize(length, 0);
    Ok(values.into_boxed_slice())
}

#[path = "checkpoint/session.rs"]
mod checkpoint_state;
