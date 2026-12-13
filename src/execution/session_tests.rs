use super::{
    error::{AdmissionError, EntryArgumentLimit, RunError},
    fixtures,
    host::{
        AdvanceOutcome, CapabilityBinding, EntryArgumentLimits, EntryValue, ExecutionProfile,
        HostFailure, HostFailureKind, HostResponse, HostValueInput, HostValueType, HostValueView,
        OperationSchema, QuotaKind, RequestId, ResumeError, TaskId,
    },
    session::Session,
};
use crate::artifact::{Constant, ValueType};

fn profile() -> ExecutionProfile {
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
        entry_argument_limits: EntryArgumentLimits {
            maximum_count: 64,
            maximum_code_units_per_argument: 4096,
            maximum_total_code_units: 16_384,
        },
    }
}

fn operation() -> [OperationSchema<'static>; 1] {
    [OperationSchema::asynchronous(&[], HostValueType::Unit)]
}

fn only_request(outcome: AdvanceOutcome<'_>) -> super::host::HostRequestView<'_> {
    match outcome {
        AdvanceOutcome::HostRequestBatch(batch) if batch.len() == 1 => batch.get(0).unwrap(),
        other => panic!("expected one host request, got {other:?}"),
    }
}

#[test]
fn session_distinguishes_uncaught_exceptions_and_keeps_terminal_diagnostic() {
    let artifact = fixtures::exception_artifact(false, false, false);
    let mut session = Session::admit(artifact.clone(), profile(), &[]).unwrap();
    session.start(&[]).unwrap();
    assert_eq!(
        AdvanceOutcome::UncaughtException,
        session.advance(64, 64).unwrap()
    );
    assert_eq!(
        AdvanceOutcome::UncaughtException,
        session.advance(64, 64).unwrap()
    );
    assert!(session
        .exception_diagnostic(&artifact)
        .starts_with("Uncaught exception: "));
    assert_eq!(1, session.failure_stack().length);
}

#[test]
fn session_retirement_limit_is_shared_across_an_advance() {
    let mut session = Session::admit(fixtures::two_block_artifact(3, 5), profile(), &[]).unwrap();
    session.start(&[]).unwrap();
    assert_eq!(
        AdvanceOutcome::SliceExhausted,
        session.advance_with_retirement_limit(8, 0, 0).unwrap()
    );
    assert_eq!(0, session.accounting().retired_instructions);
    for expected in 1..8 {
        assert_eq!(
            AdvanceOutcome::SliceExhausted,
            session.advance_with_retirement_limit(8, 0, 1).unwrap()
        );
        assert_eq!(expected, session.accounting().retired_instructions);
    }
    assert_eq!(
        AdvanceOutcome::Halted(None),
        session.advance_with_retirement_limit(8, 0, 1).unwrap()
    );
    assert_eq!(8, session.accounting().retired_instructions);
}

#[test]
fn independent_tasks_publish_together_and_resume_out_of_order() {
    let operations = [
        OperationSchema::asynchronous(&[], HostValueType::I32),
        OperationSchema::asynchronous(&[], HostValueType::Unit),
    ];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut session =
        Session::admit(fixtures::two_task_host_artifact(), profile(), &[binding]).unwrap();
    session.start(&[]).unwrap();
    let started = session.resource_snapshot().machine;
    assert_eq!(3, started.task_capacity);
    assert_eq!(1, started.live_tasks);
    assert_eq!(1, started.runnable_tasks);
    assert_eq!(0, started.suspended_tasks);

    let AdvanceOutcome::HostRequestBatch(batch) = session.advance(64, 0).unwrap() else {
        panic!("tasks did not publish a host request batch")
    };
    assert_eq!(2, batch.len());
    let reader = batch.get(0).unwrap();
    let writer = batch.get(1).unwrap();
    assert_eq!(0, reader.operation());
    assert_eq!(1, writer.operation());
    assert_ne!(reader.task_id(), writer.task_id());
    let reader_identity = (reader.task_id(), reader.id());
    let writer_identity = (writer.task_id(), writer.id());
    let waiting = session.resource_snapshot().machine;
    assert_eq!(3, waiting.live_tasks);
    assert_eq!(0, waiting.runnable_tasks);
    assert_eq!(3, waiting.suspended_tasks);

    session
        .resume_for(
            writer_identity.0,
            writer_identity.1,
            HostResponse::Success(HostValueInput::Unit),
        )
        .unwrap();
    session
        .resume_for(
            reader_identity.0,
            reader_identity.1,
            HostResponse::Success(HostValueInput::I32(13)),
        )
        .unwrap();

    assert_eq!(
        AdvanceOutcome::Halted(None),
        session.advance(64, 0).unwrap()
    );
    let halted = session.resource_snapshot().machine;
    assert_eq!(0, halted.live_tasks);
    assert_eq!(0, halted.runnable_tasks);
    assert_eq!(0, halted.suspended_tasks);
    assert_eq!(0, halted.completed_tasks);
}

#[test]
fn host_string_response_waits_until_another_tasks_outbound_bytes_are_copied() {
    let operations = [
        OperationSchema::asynchronous(&[], HostValueType::ByteArray),
        OperationSchema::asynchronous(&[], HostValueType::String),
        OperationSchema::asynchronous(&[HostValueType::ByteArray], HostValueType::Unit),
    ];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut session = Session::admit(
        fixtures::outbound_bytes_and_waiting_string_tasks_artifact(),
        profile(),
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    let (reader, waiting) = match session.advance(64, 64).unwrap() {
        AdvanceOutcome::HostRequestBatch(batch) => {
            assert_eq!(2, batch.len());
            let first = batch.get(0).unwrap();
            let second = batch.get(1).unwrap();
            (
                (first.task_id(), first.id()),
                (second.task_id(), second.id()),
            )
        }
        other => panic!("expected two requests: {other:?}"),
    };
    let payload = vec![0x5a; 2048];
    session
        .resume_for(
            reader.0,
            reader.1,
            HostResponse::Success(HostValueInput::ByteArray(&payload)),
        )
        .unwrap();
    for _ in 0..200 {
        if session.test_preparing_request() {
            break;
        }
        match session.advance(64, 64).unwrap() {
            AdvanceOutcome::SliceExhausted | AdvanceOutcome::HostRequestBatch(_) => {}
            other => panic!("unexpected before outbound preparation: {other:?}"),
        }
    }
    assert!(session.test_preparing_request());
    let response = vec![65u16; 200];
    session
        .resume_for(
            waiting.0,
            waiting.1,
            HostResponse::Success(HostValueInput::String(&response)),
        )
        .unwrap();
    let outbound = loop {
        match session.advance(64, 64).unwrap() {
            AdvanceOutcome::SliceExhausted => {}
            AdvanceOutcome::HostRequestBatch(batch) => {
                let request = batch.get(0).unwrap();
                assert_eq!(2, request.operation());
                assert_eq!(
                    Some(HostValueView::ByteArray(&payload)),
                    request.arguments().get(0)
                );
                break (request.task_id(), request.id());
            }
            other => panic!("unexpected during outbound preparation: {other:?}"),
        }
    };
    session
        .resume_for(
            outbound.0,
            outbound.1,
            HostResponse::Success(HostValueInput::Unit),
        )
        .unwrap();
    for _ in 0..200 {
        match session.advance(64, 64).unwrap() {
            AdvanceOutcome::SliceExhausted => {}
            AdvanceOutcome::Halted(None) => return,
            other => panic!("unexpected after responses: {other:?}"),
        }
    }
    panic!("session did not halt");
}

#[test]
fn entry_string_array_is_materialized_as_one_owned_guest_argument() {
    let mut session = Session::admit(
        fixtures::entry_string_array_length_artifact(),
        profile(),
        &[],
    )
    .unwrap();
    let arguments = [
        Vec::<u16>::new().into_boxed_slice(),
        vec![0x0041, 0x0000, 0xd800, 0x0042].into_boxed_slice(),
    ];

    session
        .start(&[EntryValue::StringArray(&arguments)])
        .unwrap();
    assert_eq!(
        AdvanceOutcome::Halted(Some(super::host::HostValueView::I32(2))),
        session.advance(64, 0).unwrap(),
    );
}

#[test]
fn entry_string_array_bounds_are_checked_before_start() {
    let cases = [
        (
            EntryArgumentLimits {
                maximum_count: 1,
                maximum_code_units_per_argument: 8,
                maximum_total_code_units: 8,
            },
            vec![vec![1].into_boxed_slice(), vec![2].into_boxed_slice()],
            EntryArgumentLimit::Count,
        ),
        (
            EntryArgumentLimits {
                maximum_count: 2,
                maximum_code_units_per_argument: 1,
                maximum_total_code_units: 8,
            },
            vec![vec![1, 2].into_boxed_slice()],
            EntryArgumentLimit::ArgumentCodeUnits,
        ),
        (
            EntryArgumentLimits {
                maximum_count: 2,
                maximum_code_units_per_argument: 8,
                maximum_total_code_units: 1,
            },
            vec![vec![1].into_boxed_slice(), vec![2].into_boxed_slice()],
            EntryArgumentLimit::TotalCodeUnits,
        ),
    ];

    for (limits, arguments, expected) in cases {
        let mut execution_profile = profile();
        execution_profile.entry_argument_limits = limits;
        let mut session = Session::admit(
            fixtures::entry_string_array_length_artifact(),
            execution_profile,
            &[],
        )
        .unwrap();
        assert_eq!(
            Err(RunError::EntryArgumentLimit(expected)),
            session.start(&[EntryValue::StringArray(&arguments)]),
        );

        let empty: [Box<[u16]>; 0] = [];
        session.start(&[EntryValue::StringArray(&empty)]).unwrap();
        assert_eq!(
            AdvanceOutcome::Halted(Some(HostValueView::I32(0))),
            session.advance(64, 0).unwrap(),
        );
    }
}

#[test]
fn entry_string_array_preserves_utf16_code_units_verbatim() {
    let arguments = [
        vec![0x0041, 0x0000, 0xd800, 0x0042].into_boxed_slice(),
        Vec::<u16>::new().into_boxed_slice(),
    ];
    for (index, expected) in [(1, 0x0000), (2, 0xd800)] {
        let mut session = Session::admit(
            fixtures::entry_string_array_code_unit_artifact(0, index),
            profile(),
            &[],
        )
        .unwrap();
        session
            .start(&[EntryValue::StringArray(&arguments)])
            .unwrap();
        assert_eq!(
            AdvanceOutcome::Halted(Some(HostValueView::Char(expected))),
            session.advance(64, 0).unwrap(),
        );
    }
}

#[test]
fn entry_string_array_allocation_failure_leaves_session_pristine() {
    let mut execution_profile = profile();
    execution_profile.heap_bytes = 256;
    execution_profile
        .entry_argument_limits
        .maximum_code_units_per_argument = 4096;
    execution_profile
        .entry_argument_limits
        .maximum_total_code_units = 4096;
    let mut session = Session::admit(
        fixtures::entry_string_array_length_artifact(),
        execution_profile,
        &[],
    )
    .unwrap();
    let large = [vec![0x0100; 1024].into_boxed_slice()];
    assert_eq!(
        Err(RunError::EntryAllocationFailed),
        session.start(&[EntryValue::StringArray(&large)]),
    );

    let empty: [Box<[u16]>; 0] = [];
    session.start(&[EntryValue::StringArray(&empty)]).unwrap();
    assert_eq!(
        AdvanceOutcome::Halted(Some(HostValueView::I32(0))),
        session.advance(64, 0).unwrap(),
    );
}

#[test]
fn entry_argument_backing_failure_rolls_back_and_allows_a_later_start() {
    let mut limits = profile();
    limits.heap_bytes = 65536;
    let mut session =
        Session::admit(fixtures::entry_string_array_length_artifact(), limits, &[]).unwrap();
    let arguments = [vec![0x0100; 3000].into_boxed_slice()];
    let failure = super::tests::allocation_counter::fail_allocations_at_least(8192, 16);
    assert_eq!(
        Err(RunError::EntryAllocationFailed),
        session.start(&[EntryValue::StringArray(&arguments)])
    );
    drop(failure);
    session
        .start(&[EntryValue::StringArray(&arguments)])
        .unwrap();
    assert_eq!(
        AdvanceOutcome::Halted(Some(HostValueView::I32(1))),
        session.advance(64, 0).unwrap()
    );
}

#[test]
fn admission_resolves_exact_identity_major_and_minimum_minor() {
    let operations = operation();
    let binding = CapabilityBinding::new("app", "entry", 1, 2, &operations);
    Session::admit(
        fixtures::capability_artifact(true, true, 1, 0),
        profile(),
        &[binding],
    )
    .unwrap();
}

#[test]
fn admission_rejects_missing_and_incompatible_capabilities() {
    let artifact = || fixtures::capability_artifact(true, true, 1, 0);
    assert_eq!(
        AdmissionError::MissingCapability { index: 0 },
        Session::admit(artifact(), profile(), &[]).unwrap_err()
    );

    let operations = operation();
    for binding in [
        CapabilityBinding::new("wrong", "entry", 1, 2, &operations),
        CapabilityBinding::new("app", "wrong", 1, 2, &operations),
        CapabilityBinding::new("app", "entry", 2, 2, &operations),
        CapabilityBinding::new("app", "entry", 1, 1, &operations),
    ] {
        assert_eq!(
            AdmissionError::MissingCapability { index: 0 },
            Session::admit(artifact(), profile(), &[binding]).unwrap_err()
        );
    }
}

#[test]
fn admission_rejects_duplicate_bindings_and_short_operation_tables() {
    let operations = operation();
    let first = CapabilityBinding::new("app", "entry", 1, 2, &operations);
    let duplicate = CapabilityBinding::new("app", "entry", 1, 3, &operations);
    assert!(matches!(
        Session::admit(
            fixtures::capability_artifact(true, true, 1, 0),
            profile(),
            &[first, duplicate],
        ),
        Err(AdmissionError::DuplicateCapabilityBinding)
    ));

    let empty = [];
    let binding = CapabilityBinding::new("app", "entry", 1, 2, &empty);
    assert!(matches!(
        Session::admit(
            fixtures::capability_artifact(true, true, 1, 0),
            profile(),
            &[binding],
        ),
        Err(AdmissionError::CapabilityOperationCount { .. })
    ));
}

#[test]
fn admission_rejects_invoked_unbound_optional_calls_and_runs_sync_calls() {
    assert!(matches!(
        Session::admit(
            fixtures::capability_artifact(true, false, 1, 0),
            profile(),
            &[],
        ),
        Err(AdmissionError::MissingCapability { index: 0 })
    ));

    let operations = [OperationSchema::synchronous(&[], HostValueType::Unit)];
    let binding = CapabilityBinding::new("app", "entry", 1, 2, &operations);
    let mut session = Session::admit(
        fixtures::capability_artifact(false, true, 1, 0),
        profile(),
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();

    let request = only_request(session.advance(64, 0).unwrap());
    assert!(!request.asynchronous());
    let request_id = request.id();
    session
        .resume(request_id, HostResponse::Success(HostValueInput::Unit))
        .unwrap();
    assert_eq!(
        AdvanceOutcome::Halted(None),
        session.advance(64, 0).unwrap()
    );
}

fn scalar_case(
    value_type: ValueType,
    constant: Constant,
    host_type: HostValueType,
    expected: HostValueView<'static>,
    response: HostValueInput<'static>,
) {
    let arguments = [host_type];
    let operations = [OperationSchema::asynchronous(&arguments, host_type)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut session = Session::admit(
        fixtures::scalar_capability_artifact(value_type, constant),
        profile(),
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();

    let request_id = {
        let request = only_request(session.advance(64, 0).unwrap());
        assert_eq!("app", request.namespace());
        assert_eq!("entry", request.name());
        assert_eq!(0, request.operation());
        assert_eq!(Some(expected), request.arguments().get(0));
        request.id()
    };
    session
        .resume(request_id, HostResponse::Success(response))
        .unwrap();
    assert_eq!(
        AdvanceOutcome::Halted(Some(expected)),
        session.advance(64, 0).unwrap()
    );
}

#[test]
fn scalar_requests_round_trip_every_primitive_type() {
    for (value_type, constant, host_type, expected, response) in [
        (
            ValueType {
                kind: 1,
                flags: 0,
                nominal_type: crate::artifact::TypeId(u32::MAX),
            },
            Constant::I32(42),
            HostValueType::I32,
            HostValueView::I32(42),
            HostValueInput::I32(42),
        ),
        (
            ValueType {
                kind: 2,
                flags: 0,
                nominal_type: crate::artifact::TypeId(u32::MAX),
            },
            Constant::I64(42),
            HostValueType::I64,
            HostValueView::I64(42),
            HostValueInput::I64(42),
        ),
        (
            ValueType {
                kind: 3,
                flags: 0,
                nominal_type: crate::artifact::TypeId(u32::MAX),
            },
            Constant::F32(42),
            HostValueType::F32,
            HostValueView::F32(42),
            HostValueInput::F32(42),
        ),
        (
            ValueType {
                kind: 4,
                flags: 0,
                nominal_type: crate::artifact::TypeId(u32::MAX),
            },
            Constant::F64(42),
            HostValueType::F64,
            HostValueView::F64(42),
            HostValueInput::F64(42),
        ),
        (
            ValueType {
                kind: 5,
                flags: 0,
                nominal_type: crate::artifact::TypeId(u32::MAX),
            },
            Constant::Bool(true),
            HostValueType::Bool,
            HostValueView::Bool(true),
            HostValueInput::Bool(true),
        ),
        (
            ValueType {
                kind: 6,
                flags: 0,
                nominal_type: crate::artifact::TypeId(u32::MAX),
            },
            Constant::Char(42),
            HostValueType::Char,
            HostValueView::Char(42),
            HostValueInput::Char(42),
        ),
    ] {
        scalar_case(value_type, constant, host_type, expected, response);
    }
}

#[test]
fn suspend_callee_can_wait_for_and_return_a_host_response() {
    let operations = [OperationSchema::asynchronous(&[], HostValueType::I32)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut session = Session::admit(
        fixtures::suspend_scalar_capability_artifact(),
        profile(),
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();

    let (task_id, request_id) = match session.advance(128, 0).unwrap() {
        AdvanceOutcome::HostRequestBatch(batch) => {
            assert_eq!(1, batch.len());
            let request = batch.get(0).unwrap();
            assert!(request.asynchronous());
            (request.task_id(), request.id())
        }
        other => panic!("expected host request, got {other:?}"),
    };
    assert_eq!(TaskId::ROOT, task_id);
    session
        .resume_for(
            task_id,
            request_id,
            HostResponse::Success(HostValueInput::I32(7)),
        )
        .unwrap();
    assert_eq!(
        AdvanceOutcome::Halted(Some(HostValueView::I32(7))),
        session.advance(128, 0).unwrap()
    );
}

#[test]
fn waiting_poll_is_stable_and_invalid_responses_are_atomic() {
    let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
    let binding = CapabilityBinding::new("app", "entry", 1, 2, &operations);
    let mut session = Session::admit(
        fixtures::capability_artifact(true, true, 1, 0),
        profile(),
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    let first_id = only_request(session.advance(64, 0).unwrap()).id();
    let waiting_accounting = session.accounting();
    let repeated_id = only_request(session.advance(1, 1).unwrap()).id();
    assert_eq!(first_id, repeated_id);
    assert_eq!(waiting_accounting, session.accounting());
    assert_eq!(
        ResumeError::WrongResponseType,
        session
            .resume(first_id, HostResponse::Success(HostValueInput::I32(7)))
            .unwrap_err()
    );
    assert_eq!(waiting_accounting, session.accounting());
    assert!(matches!(
        session.advance(1, 1).unwrap(),
        AdvanceOutcome::HostRequestBatch(_)
    ));
    assert_eq!(
        ResumeError::WrongRequestId,
        session
            .resume(
                RequestId::new(first_id.get() + 1).unwrap(),
                HostResponse::Success(HostValueInput::Unit)
            )
            .unwrap_err()
    );
    assert_eq!(waiting_accounting, session.accounting());
    assert!(matches!(
        session.advance(1, 1).unwrap(),
        AdvanceOutcome::HostRequestBatch(_)
    ));
    session
        .resume(first_id, HostResponse::Success(HostValueInput::Unit))
        .unwrap();
    assert_eq!(
        ResumeError::NoPendingRequest,
        session
            .resume(first_id, HostResponse::Success(HostValueInput::Unit))
            .unwrap_err()
    );
    assert_eq!(
        AdvanceOutcome::Halted(None),
        session.advance(64, 0).unwrap()
    );
}

#[test]
fn task_owned_request_rejects_the_wrong_task_and_resumes_the_owner_once() {
    let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
    let binding = CapabilityBinding::new("app", "entry", 1, 2, &operations);
    let mut session = Session::admit(
        fixtures::capability_artifact(true, true, 1, 0),
        profile(),
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();

    let request = only_request(session.advance(64, 0).unwrap());
    assert_eq!(TaskId::ROOT, request.task_id());
    let request_id = request.id();
    let other = TaskId::new(2).unwrap();
    assert_eq!(
        ResumeError::WrongTask,
        session
            .resume_for(
                other,
                request_id,
                HostResponse::Success(HostValueInput::Unit),
            )
            .unwrap_err(),
    );
    assert!(matches!(
        session.advance(1, 1).unwrap(),
        AdvanceOutcome::HostRequestBatch(batch)
            if batch.get(0).is_some_and(|request| request.task_id() == TaskId::ROOT && request.id() == request_id)
    ));

    session
        .resume_for(
            TaskId::ROOT,
            request_id,
            HostResponse::Success(HostValueInput::Unit),
        )
        .unwrap();
    assert_eq!(
        ResumeError::NoPendingRequest,
        session
            .resume_for(
                TaskId::ROOT,
                request_id,
                HostResponse::Success(HostValueInput::Unit),
            )
            .unwrap_err(),
    );
}

#[test]
fn request_ids_are_monotonic_and_overflow_faults_before_publication() {
    let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut session = Session::admit(
        fixtures::two_unit_capability_calls_artifact(),
        profile(),
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    let first = only_request(session.advance(64, 0).unwrap()).id();
    session
        .resume(first, HostResponse::Success(HostValueInput::Unit))
        .unwrap();
    let second = only_request(session.advance(64, 0).unwrap()).id();
    assert!(second.get() > first.get());

    let overflow_binding = CapabilityBinding::new("app", "entry", 1, 2, &operations);
    let mut overflow = Session::admit(
        fixtures::capability_artifact(true, true, 1, 0),
        profile(),
        &[overflow_binding],
    )
    .unwrap();
    overflow.start(&[]).unwrap();
    overflow.test_set_next_request_id(u64::MAX);
    assert!(matches!(
        overflow.advance(64, 0).unwrap(),
        AdvanceOutcome::Faulted(_)
    ));
}

#[test]
fn string_request_id_overflow_faults_before_copying_or_dynamic_charge() {
    let units = [
        0x0041, 0xd800, 0x0100, 0x0042, 0x0043, 0x0044, 0x0045, 0x0046, 0x0047,
    ];
    let mut session = string_session(&units, false, false, profile());
    session.test_set_next_request_id(u64::MAX);

    assert_eq!(
        AdvanceOutcome::Faulted(super::error::VmFault::AccountingOverflow),
        session.advance(64, 0).unwrap()
    );
    let accounting = session.accounting();
    assert_eq!(0, accounting.dynamic_guest_units);
    assert_eq!(0, accounting.published_requests);
    assert_eq!(0, accounting.accepted_responses);
}

#[test]
fn cancelled_host_failure_is_a_stable_terminal_outcome() {
    let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
    let binding = CapabilityBinding::new("app", "entry", 1, 2, &operations);
    let mut session = Session::admit(
        fixtures::capability_artifact(true, true, 1, 0),
        profile(),
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    let request = only_request(session.advance(64, 0).unwrap());
    assert_eq!(TaskId::ROOT, request.task_id());
    let id = request.id();
    let failure = HostFailure::new(HostFailureKind::Cancelled, "Request was cancelled");
    session
        .resume_for(TaskId::ROOT, id, HostResponse::Failure(failure))
        .unwrap();
    assert_eq!(
        AdvanceOutcome::HostFailed(failure),
        session.advance(64, 0).unwrap()
    );
    assert_eq!(
        AdvanceOutcome::HostFailed(failure),
        session.advance(1, 1).unwrap()
    );
    assert_eq!(
        ResumeError::NoPendingRequest,
        session
            .resume_for(TaskId::ROOT, id, HostResponse::Failure(failure))
            .unwrap_err(),
    );
}

#[test]
fn ordinary_host_failures_raise_at_the_original_call_without_double_retirement() {
    for kind in [
        HostFailureKind::EndOfFile,
        HostFailureKind::InputOutput,
        HostFailureKind::Unavailable,
        HostFailureKind::Other,
    ] {
        let artifact = fixtures::capability_artifact(true, true, 1, 0);
        let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
        let binding = CapabilityBinding::new("app", "entry", 1, 2, &operations);
        let mut session = Session::admit(artifact.clone(), profile(), &[binding]).unwrap();
        session.start(&[]).unwrap();
        let id = only_request(session.advance(64, 0).unwrap()).id();
        let retired = session.accounting().retired_instructions;
        session
            .resume(
                id,
                HostResponse::Failure(HostFailure::new(kind, "host failure")),
            )
            .unwrap();
        for attempt in 0..1000 {
            let outcome = session.advance_with_retirement_limit(1, 1, 1).unwrap();
            if outcome == AdvanceOutcome::UncaughtException {
                assert_eq!(retired, session.accounting().retired_instructions);
                let diagnostic = session.uncaught_exception_diagnostic(&artifact).unwrap();
                assert!(diagnostic.contains("host failure"), "{diagnostic}");
                let foreign = fixtures::capability_artifact(true, true, 2, 0);
                assert_eq!(
                    Err(crate::DiagnosticError::ArtifactMismatch),
                    session.uncaught_exception_diagnostic(&foreign)
                );
                assert_eq!(0, session.failure_stack().frames[0].instruction);
                break;
            }
            assert_eq!(AdvanceOutcome::SliceExhausted, outcome);
            assert_eq!(retired, session.accounting().retired_instructions);
            assert!(attempt < 999, "factory did not finish");
        }
    }
}

#[test]
fn host_exception_factory_oom_remains_noncatchable() {
    let artifact = fixtures::capability_artifact(true, true, 1, 0);
    let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
    let binding = CapabilityBinding::new("app", "entry", 1, 2, &operations);
    let mut constrained = profile();
    constrained.heap_bytes = 32;
    let mut session = Session::admit(artifact, constrained, &[binding]).unwrap();
    session.start(&[]).unwrap();
    let id = only_request(session.advance(64, 0).unwrap()).id();
    session
        .resume(
            id,
            HostResponse::Failure(HostFailure::new(
                HostFailureKind::InputOutput,
                "message does not fit in heap",
            )),
        )
        .unwrap();
    for attempt in 0..1000 {
        match session.advance(1, 1).unwrap() {
            AdvanceOutcome::SliceExhausted => assert!(attempt < 999),
            AdvanceOutcome::AllocationExhausted(_) => return,
            outcome => panic!("unexpected host factory outcome: {outcome:?}"),
        }
    }
}

#[test]
fn invalid_or_oversized_host_failure_detail_keeps_the_request_pending() {
    let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
    let binding = CapabilityBinding::new("app", "entry", 1, 2, &operations);
    let mut session = Session::admit(
        fixtures::capability_artifact(true, true, 1, 0),
        profile(),
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    let id = only_request(session.advance(64, 0).unwrap()).id();

    assert_eq!(
        ResumeError::InvalidFailureDetail,
        session
            .resume(
                id,
                HostResponse::Failure(HostFailure::new(HostFailureKind::Other, ""))
            )
            .unwrap_err()
    );
    let oversized = "x".repeat(super::host::MAXIMUM_HOST_FAILURE_DETAIL_BYTES + 1);
    assert_eq!(
        ResumeError::ResponseTooLarge,
        session
            .resume(
                id,
                HostResponse::Failure(HostFailure::new(HostFailureKind::Other, &oversized)),
            )
            .unwrap_err()
    );
    assert!(matches!(
        session.advance(1, 1).unwrap(),
        AdvanceOutcome::HostRequestBatch(batch)
            if batch.get(0).is_some_and(|request| request.id() == id)
    ));
}

fn string_session(
    code_units: &[u16],
    dynamic: bool,
    duplicate_argument: bool,
    mut execution_profile: ExecutionProfile,
) -> Session {
    execution_profile.maximum_host_arguments = 2;
    let argument_types: &[HostValueType] = if duplicate_argument {
        &[HostValueType::String, HostValueType::String]
    } else {
        &[HostValueType::String]
    };
    let operations = [OperationSchema::asynchronous(
        argument_types,
        HostValueType::Unit,
    )];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut session = Session::admit(
        fixtures::string_capability_artifact(code_units, dynamic, duplicate_argument),
        execution_profile,
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    session
}

fn advance_to_request(session: &mut Session) -> (RequestId, Vec<Vec<u16>>) {
    assert_eq!(
        AdvanceOutcome::SliceExhausted,
        session.advance(64, 1).unwrap()
    );
    loop {
        match session.advance(1, 1).unwrap() {
            AdvanceOutcome::SliceExhausted => {}
            AdvanceOutcome::HostRequestBatch(batch) => {
                let request = batch.get(0).unwrap();
                let values = (0..request.arguments().len())
                    .map(|index| match request.arguments().get(index).unwrap() {
                        HostValueView::String(value) => value.to_vec(),
                        other => panic!("unexpected argument: {other:?}"),
                    })
                    .collect();
                return (request.id(), values);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
}

#[test]
fn outbound_string_preserves_literal_utf16_without_prefix_publication() {
    let units = [
        0x0041, 0xd83d, 0xde00, 0xd800, 0x00ff, 0x0100, 0xdc00, 0x0042, 0x0043,
    ];
    let mut session = string_session(&units, false, false, profile());
    let (id, arguments) = advance_to_request(&mut session);
    assert_eq!(vec![units.to_vec()], arguments);
    session
        .resume(id, HostResponse::Success(HostValueInput::Unit))
        .unwrap();
    assert_eq!(
        AdvanceOutcome::Halted(None),
        session.advance(64, 0).unwrap()
    );
}

#[test]
fn outbound_string_reads_compact_latin1_and_utf16_dynamic_backings() {
    for units in [&[0x0041, 0x00ff][..], &[0x0100, 0xd800][..]] {
        let mut session = string_session(units, true, true, profile());
        let (id, arguments) = advance_to_request(&mut session);
        let doubled = units
            .iter()
            .chain(units.iter())
            .copied()
            .collect::<Vec<_>>();
        assert_eq!(vec![doubled.clone(), doubled], arguments);
        session
            .resume(id, HostResponse::Success(HostValueInput::Unit))
            .unwrap();
        assert_eq!(
            AdvanceOutcome::Halted(None),
            session.advance(64, 0).unwrap()
        );
    }
}

#[test]
fn outbound_string_limit_exhausts_before_request_publication() {
    let units = [0x0041; 9];
    let mut limited = profile();
    limited.maximum_outbound_utf16_code_units = 8;
    let mut session = string_session(&units, false, false, limited);
    let outcome = session.advance(64, 0).unwrap();
    let AdvanceOutcome::QuotaExhausted(exhaustion) = outcome else {
        panic!("unexpected outcome: {outcome:?}");
    };
    assert_eq!(QuotaKind::HostRequestCodeUnits, exhaustion.kind);
    assert_eq!(8, exhaustion.limit);
    assert_eq!(9, exhaustion.consumed);
    let expected = exhaustion;
    assert_eq!(
        AdvanceOutcome::QuotaExhausted(expected),
        session.advance(1, 1).unwrap()
    );
}

fn string_response_session(mut execution_profile: ExecutionProfile) -> (Session, RequestId) {
    execution_profile.maximum_host_arguments = 0;
    let operations = [OperationSchema::asynchronous(&[], HostValueType::String)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut session = Session::admit(
        fixtures::string_response_capability_artifact(),
        execution_profile,
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    let id = only_request(session.advance(64, 0).unwrap()).id();
    (session, id)
}

fn kotlin_string_hash(units: &[u16]) -> i32 {
    units.iter().fold(0_i32, |hash, unit| {
        hash.wrapping_mul(31).wrapping_add(i32::from(*unit))
    })
}

#[test]
fn inbound_string_materializes_exact_utf16_in_compact_managed_storage() {
    for units in [
        &[][..],
        &[0x0041, 0x00ff][..],
        &[0x0100, 0xd83d, 0xde00, 0xd800, 0xdc00][..],
    ] {
        let (mut session, id) = string_response_session(profile());
        session
            .resume(id, HostResponse::Success(HostValueInput::String(units)))
            .unwrap();
        assert_eq!(
            ResumeError::NoPendingRequest,
            session
                .resume(id, HostResponse::Success(HostValueInput::String(units)))
                .unwrap_err()
        );
        if !units.is_empty() {
            assert_eq!(
                AdvanceOutcome::SliceExhausted,
                session.advance(1, 1).unwrap()
            );
        }
        let terminal = loop {
            match session.advance(64, 1).unwrap() {
                AdvanceOutcome::SliceExhausted => {}
                outcome => break outcome,
            }
        };
        assert_eq!(
            AdvanceOutcome::Halted(Some(HostValueView::I32(kotlin_string_hash(units)))),
            terminal
        );
    }
}

#[test]
fn oversized_inbound_string_is_correctable_and_keeps_request_pending() {
    let mut limited = profile();
    limited.maximum_inbound_utf16_code_units = 2;
    let (mut session, id) = string_response_session(limited);
    assert_eq!(
        ResumeError::ResponseTooLarge,
        session
            .resume(
                id,
                HostResponse::Success(HostValueInput::String(&[0x41, 0x42, 0x43])),
            )
            .unwrap_err()
    );
    assert!(matches!(
        session.advance(1, 1).unwrap(),
        AdvanceOutcome::HostRequestBatch(batch) if batch.get(0).is_some_and(|request| request.id() == id)
    ));
    session
        .resume(
            id,
            HostResponse::Success(HostValueInput::String(&[0x41, 0x42])),
        )
        .unwrap();
}

#[test]
fn inbound_string_oom_uses_the_managed_allocation_outcome() {
    let mut tiny = profile();
    tiny.heap_bytes = 32;
    let (mut session, id) = string_response_session(tiny);
    let units = [0x0100; 64];
    session
        .resume(id, HostResponse::Success(HostValueInput::String(&units)))
        .unwrap();
    let outcome = loop {
        match session.advance(1, 1).unwrap() {
            AdvanceOutcome::SliceExhausted => {}
            outcome => break outcome,
        }
    };
    assert!(matches!(outcome, AdvanceOutcome::AllocationExhausted(_)));
}

#[test]
fn inbound_string_collects_dead_guest_string_and_retries_once() {
    let mut constrained = profile();
    constrained.heap_bytes = 64;
    constrained.maximum_host_arguments = 0;
    let operations = [OperationSchema::asynchronous(&[], HostValueType::String)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut session = Session::admit(
        fixtures::string_response_gc_retry_artifact(),
        constrained,
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    let id = loop {
        match session.advance(64, 1).unwrap() {
            AdvanceOutcome::SliceExhausted => {}
            AdvanceOutcome::HostRequestBatch(batch) => break batch.get(0).unwrap().id(),
            other => panic!("unexpected outcome: {other:?}"),
        }
    };
    let units = [0x0101; 8];
    session
        .resume(id, HostResponse::Success(HostValueInput::String(&units)))
        .unwrap();
    let terminal = loop {
        match session.advance(64, 1).unwrap() {
            AdvanceOutcome::SliceExhausted => {}
            outcome => break outcome,
        }
    };
    assert_eq!(
        AdvanceOutcome::Halted(Some(HostValueView::I32(kotlin_string_hash(&units)))),
        terminal
    );
}

fn unit_loop_session(maximum_requests: u32, maximum_responses: u64) -> Session {
    let mut execution_profile = profile();
    execution_profile.maximum_host_arguments = 0;
    execution_profile.maximum_host_requests = maximum_requests;
    execution_profile.maximum_accepted_responses = maximum_responses;
    let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut session = Session::admit(
        fixtures::unit_capability_loop_artifact(maximum_requests),
        execution_profile,
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    session
}

#[test]
fn determinism_is_independent_of_wait_poll_count() {
    let run = |polls: usize| {
        let mut session = unit_loop_session(1, 1);
        let id = only_request(session.advance(64, 0).unwrap()).id();
        let waiting = session.accounting();
        for _ in 0..polls {
            assert!(matches!(
                session.advance(1, 1).unwrap(),
                AdvanceOutcome::HostRequestBatch(_)
            ));
            assert_eq!(waiting, session.accounting());
        }
        session
            .resume(id, HostResponse::Success(HostValueInput::Unit))
            .unwrap();
        only_request(session.advance(64, 0).unwrap());
        let accounting = session.accounting();
        assert_eq!(2, accounting.published_requests);
        assert_eq!(1, accounting.accepted_responses);
        accounting
    };
    assert_eq!(run(0), run(17));
}

#[test]
fn request_and_response_accounting_is_not_a_lifetime_quota() {
    const ITERATIONS: u64 = 128;
    let mut session = unit_loop_session(1, 0);

    for _ in 0..ITERATIONS {
        let id = only_request(session.advance(64, 0).unwrap()).id();
        session
            .resume(id, HostResponse::Success(HostValueInput::Unit))
            .unwrap();
    }

    let accounting = session.accounting();
    assert_eq!(ITERATIONS, accounting.published_requests);
    assert_eq!(ITERATIONS, accounting.accepted_responses);
    assert!(matches!(
        session.advance(64, 0).unwrap(),
        AdvanceOutcome::HostRequestBatch(_)
    ));
}

#[test]
fn steady_state_request_resume_allocates_nothing() {
    const ITERATIONS: u32 = 10_000;
    let mut session = unit_loop_session(ITERATIONS + 1, u64::from(ITERATIONS + 1));
    super::tests::allocation_counter::reset_and_enable();
    for _ in 0..ITERATIONS {
        let id = only_request(session.advance(64, 0).unwrap()).id();
        session
            .resume(id, HostResponse::Success(HostValueInput::Unit))
            .unwrap();
    }
    let allocations = super::tests::allocation_counter::disable_and_read();
    assert_eq!(0, allocations);
}

#[test]
fn string_response_heap_growth_is_bounded_then_reuses_backing() {
    const ITERATIONS: u32 = 10_000;
    let mut execution_profile = profile();
    execution_profile.heap_bytes = 16384;
    execution_profile.maximum_host_arguments = 0;
    execution_profile.maximum_host_requests = 2 * ITERATIONS + 1;
    execution_profile.maximum_accepted_responses = u64::from(2 * ITERATIONS + 1);
    let operations = [OperationSchema::asynchronous(&[], HostValueType::String)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut string_session = Session::admit(
        fixtures::string_response_loop_artifact(2 * ITERATIONS + 1),
        execution_profile,
        &[binding],
    )
    .unwrap();
    string_session.start(&[]).unwrap();
    let units = [0x0041, 0xd800, 0xdc00, 0x0100];
    for pass in 0..2 {
        super::tests::allocation_counter::reset_and_enable();
        for _ in 0..ITERATIONS {
            let id = loop {
                match string_session.advance(64, 64).unwrap() {
                    AdvanceOutcome::SliceExhausted => {}
                    AdvanceOutcome::HostRequestBatch(batch) => break batch.get(0).unwrap().id(),
                    other => panic!("{other:?}"),
                }
            };
            string_session
                .resume(id, HostResponse::Success(HostValueInput::String(&units)))
                .unwrap();
        }
        let allocations = super::tests::allocation_counter::disable_and_read();
        if pass == 0 {
            assert!(allocations <= 2, "unexpected storage churn: {allocations}");
        } else {
            assert_eq!(0, allocations);
        }
    }
}

#[test]
fn terminal_vertical_conformance() {
    const OUTPUT: &[u16] = &[0x003e, 0x0020, 0xd83d, 0xde00];
    const INPUT: &[u16] = &[0x0041, 0xd800, 0x0100, 0xdc00, 0x0042];
    let mut execution_profile = profile();
    execution_profile.maximum_host_arguments = 1;
    execution_profile.maximum_host_requests = 3;
    execution_profile.maximum_accepted_responses = 3;
    let string_argument = [HostValueType::String];
    let operations = [
        OperationSchema::asynchronous(&string_argument, HostValueType::Unit),
        OperationSchema::asynchronous(&string_argument, HostValueType::Unit),
        OperationSchema::asynchronous(&[], HostValueType::String),
    ];
    let binding = CapabilityBinding::new("compukter", "terminal", 1, 0, &operations);
    let mut session = Session::admit(
        fixtures::terminal_conformance_artifact(OUTPUT),
        execution_profile,
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();

    for (operation, expected_id) in [(0, 1), (1, 2)] {
        let id = loop {
            match session.advance(64, 64).unwrap() {
                AdvanceOutcome::SliceExhausted => {}
                AdvanceOutcome::HostRequestBatch(batch) => {
                    let request = batch.get(0).unwrap();
                    assert_eq!("compukter", request.namespace());
                    assert_eq!("terminal", request.name());
                    assert_eq!(1, request.abi_major());
                    assert_eq!(0, request.abi_minor());
                    assert_eq!(operation, request.operation());
                    assert_eq!(
                        Some(HostValueView::String(OUTPUT)),
                        request.arguments().get(0)
                    );
                    assert_eq!(expected_id, request.id().get());
                    break request.id();
                }
                other => panic!("{other:?}"),
            }
        };
        session
            .resume(id, HostResponse::Success(HostValueInput::Unit))
            .unwrap();
    }

    let read_id = loop {
        match session.advance(64, 64).unwrap() {
            AdvanceOutcome::SliceExhausted => {}
            AdvanceOutcome::HostRequestBatch(batch) => {
                let request = batch.get(0).unwrap();
                assert_eq!("compukter", request.namespace());
                assert_eq!("terminal", request.name());
                assert_eq!(1, request.abi_major());
                assert_eq!(0, request.abi_minor());
                assert_eq!(2, request.operation());
                assert!(request.arguments().is_empty());
                assert_eq!(3, request.id().get());
                break request.id();
            }
            other => panic!("{other:?}"),
        }
    };
    session
        .resume(
            read_id,
            HostResponse::Success(HostValueInput::String(INPUT)),
        )
        .unwrap();

    let expected_terminal =
        AdvanceOutcome::Halted(Some(HostValueView::I32(kotlin_string_hash(INPUT))));
    loop {
        match session.advance(64, 64).unwrap() {
            AdvanceOutcome::SliceExhausted => {}
            outcome => {
                assert_eq!(expected_terminal, outcome);
                break;
            }
        }
    }
    assert_eq!(expected_terminal, session.advance(1, 1).unwrap());

    let accounting = session.accounting();
    assert_eq!(23, accounting.fixed_guest_units);
    assert_eq!(6, accounting.dynamic_guest_units);
    assert_eq!(0, accounting.maintenance_units);
    assert_eq!(4, accounting.entered_blocks);
    assert_eq!(6, accounting.executed_instructions);
    assert_eq!(3, accounting.published_requests);
    assert_eq!(3, accounting.accepted_responses);
    assert_eq!(
        [
            99, 109, 11, 239, 223, 207, 143, 41, 220, 195, 247, 164, 39, 46, 230, 24, 170, 226, 30,
            220, 125, 232, 134, 202, 93, 106, 43, 235, 72, 174, 121, 226,
        ],
        accounting.trace_digest
    );
}

#[test]
#[ignore = "records a hardware-specific host-session performance baseline"]
fn host_session_performance_baseline() {
    use std::time::Instant;

    const WARMUP: u32 = 10_000;
    const ITERATIONS: u32 = 100_000;
    let mut session =
        unit_loop_session(WARMUP + ITERATIONS + 1, u64::from(WARMUP + ITERATIONS + 1));
    let cycle = |session: &mut Session| {
        let id = only_request(session.advance(64, 0).unwrap()).id();
        session
            .resume(id, HostResponse::Success(HostValueInput::Unit))
            .unwrap();
    };
    for _ in 0..WARMUP {
        cycle(&mut session);
    }
    let reserved = session.test_reserved_mutable_bytes();
    let started = Instant::now();
    for _ in 0..ITERATIONS {
        cycle(&mut session);
    }
    let elapsed = started.elapsed();
    println!("iterations\telapsed_ns\trequest_resume_per_s\treserved_mutable_bytes");
    println!(
        "{ITERATIONS}\t{}\t{:.0}\t{reserved}",
        elapsed.as_nanos(),
        f64::from(ITERATIONS) / elapsed.as_secs_f64(),
    );
}

/// Run explicitly with COMPUKTER_FRAME_BENCHMARK_ARTIFACTS and COMPUKTER_FRAME_BENCHMARK_REPORT.
/// Measures exact high-water bytes reserved by simultaneously active frames, including suspended frames.
/// This excludes frame metadata and the preallocated arena capacity, and performs no CPU measurement.
#[test]
#[ignore = "requires generated object-collection benchmark artifacts"]
fn object_collection_active_frame_measurement() {
    use std::{fs, path::PathBuf, sync::Arc};

    let directory = PathBuf::from(std::env::var("COMPUKTER_FRAME_BENCHMARK_ARTIFACTS").unwrap());
    let report = PathBuf::from(std::env::var("COMPUKTER_FRAME_BENCHMARK_REPORT").unwrap());
    let manifest = fs::read_to_string(directory.join("manifest.tsv")).unwrap();
    let arguments = [HostValueType::String];
    let operations = [
        OperationSchema::asynchronous(&[], HostValueType::String),
        OperationSchema::synchronous(&arguments, HostValueType::Unit),
        OperationSchema::synchronous(&arguments, HostValueType::Unit),
    ];
    let binding = CapabilityBinding::new("compukter", "stdio", 1, 0, &operations);
    let mut output = String::from("id\tconstruction_peak_active_frame_bytes\tcompletion_peak_active_frame_bytes\tframe_arena_capacity_bytes\tconfigured_frame_limit_bytes\tmutable_execution_resident_bytes\n");
    let mut count = 0;
    for line in manifest.lines().skip(1) {
        let fields: Vec<_> = line.split('\t').collect();
        assert_eq!(10, fields.len());
        let artifact = crate::verify_artifact(
            Arc::from(fs::read(directory.join(format!("{}.cpkt", fields[0]))).unwrap()),
            crate::ArtifactLimits::default(),
        )
        .unwrap();
        let frame_arena_capacity = artifact.decoded().manifest.required_stack_bytes;
        let mut execution_profile = profile();
        execution_profile.heap_bytes = 16 * 1024 * 1024;
        let mut session = Session::admit(artifact, execution_profile.clone(), &[binding]).unwrap();
        session.start(&[]).unwrap();
        let mut outputs = 0;
        let mut construction_peak = 0;
        let mut halted = false;
        for _ in 0..100_000 {
            match session.advance(4096, 4096).unwrap() {
                AdvanceOutcome::SliceExhausted => {}
                AdvanceOutcome::HostRequestBatch(batch) => {
                    assert_eq!(1, batch.len());
                    let request = batch.get(0).unwrap();
                    assert_eq!("compukter", request.namespace());
                    assert_eq!("stdio", request.name());
                    assert_eq!(1, request.operation());
                    let text = match request.arguments().get(0) {
                        Some(HostValueView::String(text)) => String::from_utf16(text).unwrap(),
                        other => panic!("unexpected output: {other:?}"),
                    };
                    let identity = (request.task_id(), request.id());
                    assert_eq!(
                        if outputs == 0 {
                            "ready\n".to_owned()
                        } else {
                            format!("{}\n", fields[6])
                        },
                        text
                    );
                    outputs += 1;
                    if outputs == 1 {
                        construction_peak = session.test_peak_active_frame_bytes();
                    }
                    session
                        .resume_for(
                            identity.0,
                            identity.1,
                            HostResponse::Success(HostValueInput::Unit),
                        )
                        .unwrap();
                }
                AdvanceOutcome::Halted(None) => {
                    halted = true;
                    break;
                }
                outcome => panic!("unexpected measurement outcome: {outcome:?}"),
            }
        }
        assert!(halted, "{} did not halt", fields[0]);
        assert_eq!(2, outputs);
        output.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            fields[0],
            construction_peak,
            session.test_peak_active_frame_bytes(),
            frame_arena_capacity,
            execution_profile.frame_storage_bytes,
            session.resource_snapshot().machine.mutable_resident_bytes
        ));
        count += 1;
    }
    assert_eq!(14, count);
    fs::write(report, output).unwrap();
}

pub(crate) fn record_schema() -> super::host::HostRecordSchema {
    use super::host::{HostRecordField, HostRecordSchema};
    HostRecordSchema {
        type_name: "fixture.Snapshot".into(),
        fields: vec![
            HostRecordField {
                name: "tick".into(),
                value_type: HostValueType::I64,
                record: None,
            },
            HostRecordField {
                name: "position".into(),
                value_type: HostValueType::Record,
                record: Some(Box::new(HostRecordSchema {
                    type_name: "fixture.Vector".into(),
                    fields: vec![HostRecordField {
                        name: "x".into(),
                        value_type: HostValueType::F64,
                        record: None,
                    }],
                })),
            },
            HostRecordField {
                name: "label".into(),
                value_type: HostValueType::String,
                record: None,
            },
        ],
    }
}

pub(crate) fn record_value(bits: u64, units: usize) -> super::host::HostRecordValue {
    use super::host::{HostRecordMember, HostRecordScalar as Value, HostRecordValue};
    HostRecordValue {
        type_name: "fixture.Snapshot".into(),
        fields: vec![
            HostRecordMember {
                name: "tick".into(),
                value: Value::I64(i64::MIN),
            },
            HostRecordMember {
                name: "position".into(),
                value: Value::Record(Box::new(HostRecordValue {
                    type_name: "fixture.Vector".into(),
                    fields: vec![HostRecordMember {
                        name: "x".into(),
                        value: Value::F64(bits),
                    }],
                })),
            },
            HostRecordMember {
                name: "label".into(),
                value: Value::String(vec![0xd800; units]),
            },
        ],
    }
}

#[test]
fn records_copy_validate_and_publish_only_after_budgeted_materialization() {
    let schema = record_schema();
    let operations = [OperationSchema::asynchronous_record(&[], &schema)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut session = Session::admit(
        fixtures::record_response_artifact(13, true),
        profile(),
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    let id = only_request(session.advance(64, 0).unwrap()).id();
    let bits = 0x7ff0000000000042;
    let mut wrong = record_value(bits, 17);
    wrong.fields[0].name = "spoof".into();
    assert_eq!(
        Err(ResumeError::WrongResponseType),
        session.resume(id, HostResponse::Success(HostValueInput::Record(&wrong)))
    );
    let mut value = record_value(bits, 128);
    let before = session.accounting();
    session
        .resume(id, HostResponse::Success(HostValueInput::Record(&value)))
        .unwrap();
    value.fields.clear();
    assert_eq!(
        before.dynamic_guest_units,
        session.accounting().dynamic_guest_units
    );
    assert_eq!(
        before.executed_instructions,
        session.accounting().executed_instructions
    );
    assert_eq!(
        Err(ResumeError::NoPendingRequest),
        session.resume(id, HostResponse::Success(HostValueInput::Record(&value)))
    );
    let mut slices = 0;
    let mut collections = 0;
    loop {
        let dynamic = session.accounting().dynamic_guest_units;
        let outcome = session.advance(6, 6).unwrap();
        match outcome {
            AdvanceOutcome::SliceExhausted => slices += 1,
            AdvanceOutcome::Halted(Some(HostValueView::F64(actual))) => {
                assert_eq!(bits, actual);
                break;
            }
            other => panic!("{other:?}"),
        }
        assert!(session.accounting().dynamic_guest_units - dynamic <= 6);
        collections += usize::from(session.test_collect_runtime_roots());
        assert!(slices < 200);
    }
    assert!(slices > 3);
    assert!(collections > 0);
    assert_eq!(1, session.accounting().accepted_responses);
}

#[test]
fn record_admission_requires_runtime_and_exact_nested_layout() {
    let schema = record_schema();
    let operations = [OperationSchema::asynchronous_record(&[], &schema)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    assert!(matches!(
        Session::admit(
            fixtures::record_response_artifact(12, false),
            profile(),
            &[binding]
        ),
        Err(AdmissionError::CapabilitySchema { .. })
    ));
    let mut wrong = record_schema();
    wrong.fields[0].value_type = HostValueType::F64;
    let operations = [OperationSchema::asynchronous_record(&[], &wrong)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    assert!(matches!(
        Session::admit(
            fixtures::record_response_artifact(13, false),
            profile(),
            &[binding]
        ),
        Err(AdmissionError::CapabilitySchema { .. })
    ));
}

#[test]
fn record_allocation_failure_is_budgeted_bounded_and_releases_unpublished_storage() {
    let schema = record_schema();
    let operations = [OperationSchema::asynchronous_record(&[], &schema)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut limits = profile();
    limits.heap_bytes = 1024;
    let mut session = Session::admit(
        fixtures::record_response_artifact(13, false),
        limits,
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    let id = only_request(session.advance(64, 0).unwrap()).id();
    let value = record_value(1f64.to_bits(), 500);
    let resident = session.resource_snapshot().machine.mutable_resident_bytes;
    session
        .resume(id, HostResponse::Success(HostValueInput::Record(&value)))
        .unwrap();
    assert!(session.resource_snapshot().machine.mutable_resident_bytes > resident);
    for attempt in 0..2000 {
        match session.advance(6, 6).unwrap() {
            AdvanceOutcome::SliceExhausted => assert!(attempt < 1999),
            AdvanceOutcome::AllocationExhausted(failure) => {
                assert!(failure.collection_attempted);
                assert!(session.accounting().maintenance_units > 0);
                assert!(matches!(
                    session.advance(6, 6).unwrap(),
                    AdvanceOutcome::AllocationExhausted(_)
                ));
                return;
            }
            other => panic!("{other:?}"),
        }
    }
    panic!("record allocation did not reach a terminal outcome");
}

#[test]
fn other_task_responses_do_not_replace_an_incomplete_record_frame() {
    for resume_during_materialization in [false, true] {
        let schema = record_schema();
        let operations = [
            OperationSchema::asynchronous_record(&[], &schema),
            OperationSchema::asynchronous(&[], HostValueType::I32),
        ];
        let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        let mut session = Session::admit(
            fixtures::record_and_scalar_tasks_artifact(),
            profile(),
            &[binding],
        )
        .unwrap();
        session.start(&[]).unwrap();
        let AdvanceOutcome::HostRequestBatch(batch) = session.advance(64, 0).unwrap() else {
            panic!("no task requests");
        };
        assert_eq!(2, batch.len());
        let record = batch.get(0).unwrap();
        let scalar = batch.get(1).unwrap();
        let record = (record.task_id(), record.id());
        let scalar = (scalar.task_id(), scalar.id());
        session
            .resume_for(
                record.0,
                record.1,
                HostResponse::Success(HostValueInput::Record(&record_value(
                    (-0.0f64).to_bits(),
                    128,
                ))),
            )
            .unwrap();
        if resume_during_materialization {
            let before = session.accounting();
            assert!(
                matches!(session.advance(6, 0).unwrap(), AdvanceOutcome::SliceExhausted),
                "bounded response materialization must permit another slice even while another task waits for its host"
            );
            let after = session.accounting();
            assert_eq!(before.executed_instructions, after.executed_instructions);
            assert!(after.dynamic_guest_units > before.dynamic_guest_units);
            assert!(after.dynamic_guest_units - before.dynamic_guest_units <= 6);
        }
        session
            .resume_for(
                scalar.0,
                scalar.1,
                HostResponse::Success(HostValueInput::I32(42)),
            )
            .unwrap();
        let mut halted = false;
        for _ in 0..100 {
            match session.advance(64, 64).unwrap() {
                AdvanceOutcome::SliceExhausted => {}
                AdvanceOutcome::Halted(None) => {
                    halted = true;
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(halted);
        assert_eq!(2, session.accounting().accepted_responses);
    }
}

#[test]
fn reference_response_progress_is_not_an_unrelated_parked_host_wait() {
    for byte_array in [false, true] {
        let operations = [
            OperationSchema::asynchronous(
                &[],
                if byte_array {
                    HostValueType::ByteArray
                } else {
                    HostValueType::String
                },
            ),
            OperationSchema::asynchronous(&[], HostValueType::I32),
        ];
        let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        let mut session = Session::admit(
            fixtures::reference_and_scalar_tasks_artifact(byte_array),
            profile(),
            &[binding],
        )
        .unwrap();
        session.start(&[]).unwrap();
        let AdvanceOutcome::HostRequestBatch(batch) = session.advance(64, 0).unwrap() else {
            panic!("no task requests")
        };
        assert_eq!(2, batch.len());
        let reference = (batch.get(0).unwrap().task_id(), batch.get(0).unwrap().id());
        let scalar = (batch.get(1).unwrap().task_id(), batch.get(1).unwrap().id());
        let bytes = [0x80; 128];
        let units = [0x1234; 128];
        session
            .resume_for(
                reference.0,
                reference.1,
                HostResponse::Success(if byte_array {
                    HostValueInput::ByteArray(&bytes)
                } else {
                    HostValueInput::String(&units)
                }),
            )
            .unwrap();
        let before = session.accounting();
        assert!(
            matches!(
                session.advance(6, 0).unwrap(),
                AdvanceOutcome::SliceExhausted
            ),
            "accepted reference materialization must permit another bounded slice"
        );
        let after = session.accounting();
        assert_eq!(before.executed_instructions, after.executed_instructions);
        assert!(after.dynamic_guest_units > before.dynamic_guest_units);
        assert!(after.dynamic_guest_units - before.dynamic_guest_units <= 6);
        session
            .resume_for(
                scalar.0,
                scalar.1,
                HostResponse::Success(HostValueInput::I32(42)),
            )
            .unwrap();
        let mut halted = false;
        for _ in 0..100 {
            match session.advance(64, 64).unwrap() {
                AdvanceOutcome::SliceExhausted => (),
                AdvanceOutcome::Halted(None) => {
                    halted = true;
                    break;
                }
                other => panic!("{other:?}"),
            }
        }
        assert!(halted);
        assert_eq!(2, session.accounting().accepted_responses);
    }
}

fn byte_array_operations() -> [OperationSchema<'static>; 2] {
    [
        OperationSchema::asynchronous(&[], HostValueType::ByteArray),
        OperationSchema::asynchronous(&[HostValueType::ByteArray], HostValueType::Unit),
    ]
}

#[test]
fn byte_arrays_preserve_all_bits_and_copy_response_before_returning() {
    for expected in [vec![], (0..=255).collect::<Vec<u8>>(), vec![255; 4096]] {
        let operations = byte_array_operations();
        let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        let mut session = Session::admit(
            fixtures::byte_array_capability_artifact(1),
            profile(),
            &[binding],
        )
        .unwrap();
        session.start(&[]).unwrap();
        let id = only_request(session.advance(64, 0).unwrap()).id();
        let mut source = expected.clone();
        session
            .resume(
                id,
                HostResponse::Success(HostValueInput::ByteArray(&source)),
            )
            .unwrap();
        source.fill(17);
        let mut slices = 0;
        let echo_id = loop {
            slices += 1;
            assert!(slices < 3000);
            match session.advance(8, 1).unwrap() {
                AdvanceOutcome::SliceExhausted => (),
                AdvanceOutcome::HostRequestBatch(batch) => {
                    let echo = batch.get(0).unwrap();
                    assert_eq!(1, echo.operation());
                    assert_eq!(
                        Some(HostValueView::ByteArray(expected.as_slice())),
                        echo.arguments().get(0)
                    );
                    break echo.id();
                }
                other => panic!("unexpected byte response: {other:?}"),
            }
        };
        session
            .resume(echo_id, HostResponse::Success(HostValueInput::Unit))
            .unwrap();
        assert_eq!(
            AdvanceOutcome::Halted(Some(HostValueView::I32(expected.len() as i32))),
            session.advance(64, 0).unwrap()
        );
    }
}

#[test]
fn byte_array_partial_blocks_keep_argument_boundaries_and_slice_costs() {
    let operations = [
        OperationSchema::asynchronous(&[], HostValueType::ByteArray),
        OperationSchema::asynchronous(
            &[HostValueType::ByteArray, HostValueType::ByteArray],
            HostValueType::Unit,
        ),
    ];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    for len in [1, 7, 8, 9, 15, 16, 17, 257, 2047, 2048] {
        let data = (0..len).map(|i| (i * 43) as u8).collect::<Vec<_>>();
        let mut totals = Vec::new();
        for budget in [8, 1024] {
            let mut session = Session::admit(
                fixtures::byte_array_capability_artifact_with_arguments(1, 2),
                profile(),
                &[binding],
            )
            .unwrap();
            session.start(&[]).unwrap();
            let id = only_request(session.advance(64, 0).unwrap()).id();
            session
                .resume(id, HostResponse::Success(HostValueInput::ByteArray(&data)))
                .unwrap();
            for _ in 0..1024 {
                let before = session.accounting().dynamic_guest_units;
                let done = match session.advance(budget, 64).unwrap() {
                    AdvanceOutcome::SliceExhausted => false,
                    AdvanceOutcome::HostRequestBatch(batch) => {
                        let request = batch.get(0).unwrap();
                        for argument in 0..2 {
                            assert_eq!(
                                request.arguments().get(argument),
                                Some(HostValueView::ByteArray(&data))
                            );
                        }
                        true
                    }
                    other => panic!("unexpected byte-array outcome {other:?}"),
                };
                let total = session.accounting().dynamic_guest_units;
                assert!(total - before <= u64::from(budget));
                if done {
                    totals.push(total);
                    break;
                }
            }
        }
        assert_eq!(totals.len(), 2);
        assert_eq!(totals[0], totals[1]);
    }
}

#[test]
fn byte_array_wrong_type_and_oversize_leave_request_retryable() {
    let operations = byte_array_operations();
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut session = Session::admit(
        fixtures::byte_array_capability_artifact(1),
        profile(),
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    let id = only_request(session.advance(64, 0).unwrap()).id();
    let before = session.accounting();
    assert_eq!(
        Err(ResumeError::WrongResponseType),
        session.resume(id, HostResponse::Success(HostValueInput::String(&[])))
    );
    assert_eq!(
        Err(ResumeError::ResponseTooLarge),
        session.resume(
            id,
            HostResponse::Success(HostValueInput::ByteArray(&vec![0; 4097]))
        )
    );
    assert_eq!(before, session.accounting());
    assert_eq!(id, only_request(session.advance(64, 0).unwrap()).id());
    session
        .resume(
            id,
            HostResponse::Success(HostValueInput::ByteArray(&[0, 128, 255])),
        )
        .unwrap();
}

#[test]
fn byte_array_schema_rejects_int_and_unsigned_byte_arrays() {
    for storage in [0, 2] {
        let operations = byte_array_operations();
        let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        assert!(Session::admit(
            fixtures::byte_array_capability_artifact(storage),
            profile(),
            &[binding]
        )
        .is_err());
    }
}

#[test]
fn byte_array_outbound_aggregate_is_bounded_before_publication() {
    let operations = [
        OperationSchema::asynchronous(&[], HostValueType::ByteArray),
        OperationSchema::asynchronous(
            &[HostValueType::ByteArray, HostValueType::ByteArray],
            HostValueType::Unit,
        ),
    ];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut session = Session::admit(
        fixtures::byte_array_capability_artifact_with_arguments(1, 2),
        profile(),
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    let id = only_request(session.advance(64, 0).unwrap()).id();
    session
        .resume(
            id,
            HostResponse::Success(HostValueInput::ByteArray(&vec![17; 4096])),
        )
        .unwrap();
    for _ in 0..100 {
        match session.advance(64, 64).unwrap() {
            AdvanceOutcome::SliceExhausted => (),
            AdvanceOutcome::QuotaExhausted(quota) => {
                assert_eq!(QuotaKind::HostRequestBytes, quota.kind);
                assert_eq!(4096, quota.limit);
                assert_eq!(8192, quota.consumed);
                assert_eq!(1, session.accounting().published_requests);
                return;
            }
            other => panic!("{other:?}"),
        }
    }
    panic!("expected aggregate byte quota");
}

#[test]
fn byte_array_oom_uses_managed_array_exhaustion() {
    let operations = byte_array_operations();
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut limits = profile();
    limits.heap_bytes = 256;
    let mut session = Session::admit(
        fixtures::byte_array_capability_artifact(1),
        limits,
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    let id = only_request(session.advance(64, 0).unwrap()).id();
    session
        .resume(
            id,
            HostResponse::Success(HostValueInput::ByteArray(&vec![0; 4096])),
        )
        .unwrap();
    assert!(matches!(
        session.advance(64, 64).unwrap(),
        AdvanceOutcome::AllocationExhausted(_)
    ));
}

#[test]
fn char_array_ranges_copy_only_selected_units_and_enforce_host_quota() {
    let arguments = [
        HostValueType::CharArrayRange { start: 1, end: 2 },
        HostValueType::I32,
        HostValueType::I32,
    ];
    let operations = [OperationSchema::synchronous(
        &arguments,
        HostValueType::Unit,
    )];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    for (start, end, expected) in [
        (1, 4, vec![0xd83d, 0xde00, 'Z' as u16]),
        (2, 3, vec![0xde00]),
        (4, 4, vec![]),
    ] {
        let mut session = Session::admit_untraced(
            fixtures::char_array_range_artifact(start, end, 8192),
            profile(),
            &[binding],
        )
        .unwrap();
        session.start(&[]).unwrap();
        let id = loop {
            match session.advance(64, 64).unwrap() {
                AdvanceOutcome::SliceExhausted => (),
                AdvanceOutcome::HostRequestBatch(batch) => {
                    let request = batch.get(0).unwrap();
                    assert_eq!(
                        Some(HostValueView::String(&expected)),
                        request.arguments().get(0)
                    );
                    break request.id();
                }
                other => panic!("{other:?}"),
            }
        };
        session
            .resume(id, HostResponse::Success(HostValueInput::Unit))
            .unwrap();
        assert_eq!(
            AdvanceOutcome::Halted(Some(HostValueView::I32(start))),
            session.advance(64, 64).unwrap()
        );
    }
    for (start, end) in [(-1, 3), (3, 2), (0, 8193)] {
        let mut session = Session::admit_untraced(
            fixtures::char_array_range_artifact(start, end, 8192),
            profile(),
            &[binding],
        )
        .unwrap();
        session.start(&[]).unwrap();
        loop {
            match session.advance(64, 64).unwrap() {
                AdvanceOutcome::SliceExhausted => (),
                AdvanceOutcome::Faulted(_) => break,
                other => panic!("invalid range was published: {other:?}"),
            }
        }
    }
    let mut limits = profile();
    limits.maximum_outbound_utf16_code_units = 2;
    let mut session = Session::admit_untraced(
        fixtures::char_array_range_artifact(1, 4, 8192),
        limits,
        &[binding],
    )
    .unwrap();
    session.start(&[]).unwrap();
    loop {
        match session.advance(64, 64).unwrap() {
            AdvanceOutcome::SliceExhausted => (),
            AdvanceOutcome::QuotaExhausted(quota) => {
                assert_eq!(QuotaKind::HostRequestCodeUnits, quota.kind);
                assert_eq!(3, quota.consumed);
                break;
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn char_array_range_schema_rejects_wrong_arrays_bounds_and_results() {
    let artifact = fixtures::char_array_range_artifact(1, 4, 64);
    let wrong_array = [
        HostValueType::ByteArray,
        HostValueType::I32,
        HostValueType::I32,
    ];
    let operations = [OperationSchema::synchronous(
        &wrong_array,
        HostValueType::Unit,
    )];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    assert!(Session::admit_untraced(artifact, profile(), &[binding]).is_err());
    for arguments in [
        vec![
            HostValueType::CharArrayRange { start: 0, end: 1 },
            HostValueType::I32,
        ],
        vec![
            HostValueType::CharArrayRange { start: 1, end: 2 },
            HostValueType::I32,
        ],
        vec![
            HostValueType::CharArrayRange { start: 1, end: 2 },
            HostValueType::Bool,
            HostValueType::I32,
        ],
    ] {
        assert!(!super::record::valid_operation(
            &OperationSchema::synchronous(&arguments, HostValueType::Unit)
        ));
    }
    assert!(!super::record::valid_operation(
        &OperationSchema::synchronous(&[], HostValueType::CharArrayRange { start: 0, end: 0 })
    ));
}

#[test]
fn inline_records_copy_nested_values_without_snapshot_or_vector_allocations() {
    let schema = record_schema();
    let operations = [OperationSchema::asynchronous_record(&[], &schema)];
    let bindings = [CapabilityBinding::new("app", "entry", 1, 0, &operations)];
    let mut session = Session::admit(
        fixtures::inline_record_response_artifact(),
        profile(),
        &bindings,
    )
    .unwrap();
    session.start(&[]).unwrap();
    let id = only_request(session.advance(64, 0).unwrap()).id();
    let bits = 0x7ff0000000000042;
    session
        .resume(
            id,
            HostResponse::Success(HostValueInput::Record(&record_value(bits, 0))),
        )
        .unwrap();
    let mut slices = 0;
    loop {
        match session.advance_with_retirement_limit(8, 64, 1).unwrap() {
            AdvanceOutcome::SliceExhausted => {
                slices += 1;
                session.test_collect_runtime_roots();
            }
            AdvanceOutcome::Halted(Some(HostValueView::F64(actual))) => {
                assert_eq!(bits, actual);
                break;
            }
            other => panic!("{other:?}"),
        }
        assert!(slices < 100);
    }
    assert!(slices >= 1);
    assert_eq!(0, session.resource_snapshot().machine.heap_used_bytes);
    assert_eq!(0, session.resource_snapshot().machine.live_objects);
}

#[test]
fn shared_program_revalidates_each_capability_and_record_schema() {
    let artifact = fixtures::record_response_artifact(13, false);
    let schema = record_schema();
    let operations = [OperationSchema::asynchronous_record(&[], &schema)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let valid = Session::admit(artifact.clone(), profile(), &[binding]).unwrap();
    let mut wrong = record_schema();
    wrong.fields[0].value_type = HostValueType::F64;
    let operations = [OperationSchema::asynchronous_record(&[], &wrong)];
    let wrong_binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    assert!(matches!(
        Session::admit(artifact.clone(), profile(), &[wrong_binding]),
        Err(AdmissionError::CapabilitySchema { .. })
    ));
    assert!(matches!(
        Session::admit(artifact.clone(), profile(), &[]),
        Err(AdmissionError::MissingCapability { .. })
    ));
    drop(valid);
    // A failed binding must not poison either the program cache or later admission.
    Session::admit(artifact, profile(), &[binding]).unwrap();
}

#[test]
fn host_reference_reply_during_concat_collection_does_not_corrupt_session() {
    for byte_array in [false, true] {
        let kind = if byte_array {
            HostValueType::ByteArray
        } else {
            HostValueType::String
        };
        let operations = [OperationSchema::asynchronous(&[], kind)];
        let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
        let mut limits = profile();
        limits.heap_bytes = 64;
        let mut session = Session::admit(
            fixtures::concat_and_waiting_host_artifact(byte_array),
            limits,
            &[binding],
        )
        .unwrap();
        session.start(&[]).unwrap();
        let request = loop {
            match session.advance(64, 0).unwrap() {
                AdvanceOutcome::HostRequestBatch(batch) => {
                    let request = batch.get(0).unwrap();
                    break (request.task_id(), request.id());
                }
                AdvanceOutcome::SliceExhausted => {}
                other => panic!("before request: {other:?}"),
            }
        };
        for _ in 0..100 {
            if session.test_collector_active() {
                break;
            }
            assert_eq!(
                AdvanceOutcome::SliceExhausted,
                session.advance(64, 0).unwrap()
            );
        }
        assert!(
            session.test_collector_active(),
            "concat must begin a collection"
        );
        let response = if byte_array {
            HostValueInput::ByteArray(&[65])
        } else {
            HostValueInput::String(&[65])
        };
        session
            .resume_for(request.0, request.1, HostResponse::Success(response))
            .unwrap();
        assert_eq!(
            AdvanceOutcome::SliceExhausted,
            session.advance(64, 0).unwrap()
        );
        for _ in 0..1000 {
            match session.advance(64, 1).unwrap() {
                AdvanceOutcome::SliceExhausted => {}
                AdvanceOutcome::Halted(None) => {
                    assert_eq!(1, session.accounting().accepted_responses);
                    break;
                }
                other => panic!("after response: {other:?}"),
            }
        }
        assert_eq!(
            AdvanceOutcome::Halted(None),
            session.advance(64, 1).unwrap()
        );
    }
}
