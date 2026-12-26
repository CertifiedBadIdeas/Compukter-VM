/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */

use super::*;

fn fleet(mut config: FleetConfig, inspect: bool) -> FleetScheduler {
    config.workers = 1;
    let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let machine = ComputerMachine::start(
        crate::execution::fixtures::two_unit_capability_calls_artifact(),
        profile(),
        &[binding],
        &[],
    )
    .unwrap();
    let inspections = if inspect {
        vec![RequestInspection {
            namespace: "app".into(),
            name: "entry".into(),
            abi_major: 1,
            abi_minor: 0,
            operation: 0,
            over_budget_detail: "group exceeds budget".into(),
        }]
    } else {
        Vec::new()
    };
    FleetScheduler::new_with_autonomous_frames(
        vec![(1, machine)],
        config,
        inspections,
        FleetMemoryLimits::default(),
    )
    .unwrap()
}

fn grant(fleet: &FleetScheduler, tick: u64) {
    fleet
        .grant_frame(
            1,
            tick,
            64,
            Duration::from_secs(1),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
}

fn request(fleet: &FleetScheduler) -> ComputerHostRequest {
    loop {
        match next(fleet) {
            FleetEvent::Requests { mut requests, .. } => return requests.remove(0),
            FleetEvent::Quiescent { .. } => {}
            other => panic!("{other:?}"),
        }
    }
}

fn quiescent(fleet: &FleetScheduler) -> u64 {
    match next(fleet) {
        FleetEvent::Quiescent { retired, .. } => retired,
        other => panic!("{other:?}"),
    }
}

#[test]
fn scheduled_timer_does_not_consume_the_last_external_request() {
    let machine = ComputerMachine::start(
        crate::execution::fixtures::timer_unit_artifact(2),
        profile(),
        &[],
        &[],
    )
    .unwrap();
    let fleet = FleetScheduler::new_with_autonomous_frames(
        vec![(1, machine)],
        FleetConfig {
            host_budget: 1,
            ..config()
        },
        Vec::new(),
        FleetMemoryLimits::default(),
    )
    .unwrap();
    grant(&fleet, 1);
    let FleetEvent::Quiescent {
        frame: Some(progress),
        ..
    } = next(&fleet)
    else {
        panic!("timer should be waiting locally");
    };
    assert_eq!(progress.requests_left, 1);
    assert_eq!(fleet.metrics().requests, 0);
    grant(&fleet, 3);
    assert!(matches!(
        next(&fleet),
        FleetEvent::Boundary {
            outcome: ComputerAdvanceOutcome::Halted(_),
            tick: 3,
            ..
        }
    ));
}

#[test]
fn reply_resumes_after_observational_report_without_another_grant() {
    let fleet = fleet(config(), false);
    grant(&fleet, 1);
    let first = request(&fleet);
    let before = quiescent(&fleet);
    fleet
        .reply(1, first.task_id, first.id, ReplyValue::Unit)
        .unwrap();
    let second = request(&fleet);
    assert_ne!(first.id, second.id);
    assert!(quiescent(&fleet) > before);
    fleet
        .reply(1, second.task_id, second.id, ReplyValue::Unit)
        .unwrap();
    assert!(matches!(
        next(&fleet),
        FleetEvent::Boundary {
            outcome: ComputerAdvanceOutcome::Halted(_),
            tick: 1,
            ..
        }
    ));
}

#[test]
fn internal_reply_after_external_publication_preserves_frame_credit() {
    let operations = [OperationSchema::asynchronous(&[], HostValueType::Unit)];
    let binding = CapabilityBinding::new("app", "entry", 1, 0, &operations);
    let mut machine = ComputerMachine::start(
        crate::execution::fixtures::external_request_then_terminal_wait_artifact(),
        profile(),
        &[binding],
        &[],
    )
    .unwrap();
    machine.terminal_mut().push_text("x").unwrap();
    let fleet = FleetScheduler::new_with_autonomous_frames(
        vec![(1, machine)],
        config(),
        Vec::new(),
        FleetMemoryLimits::default(),
    )
    .unwrap();
    grant(&fleet, 1);
    let pending = request(&fleet);
    // The external request was published first. Dispatching the other
    // task's already-issued terminal read can retire zero instructions.
    let FleetEvent::Quiescent {
        frame: Some(progress),
        ..
    } = next(&fleet)
    else {
        panic!("missing frame accounting");
    };
    assert_eq!(progress.reason, FleetWaitReason::Host);
    assert!(progress.instructions_left > 0);
    fleet
        .reply(1, pending.task_id, pending.id, ReplyValue::Unit)
        .unwrap();
    assert!(matches!(
        next(&fleet),
        FleetEvent::Boundary {
            outcome: ComputerAdvanceOutcome::Halted(_),
            tick: 1,
            ..
        }
    ));
}

#[test]
fn cost_resolution_resumes_without_another_grant() {
    let fleet = fleet(config(), true);
    grant(&fleet, 1);
    let inspected = match next(&fleet) {
        FleetEvent::Inspect { request, .. } => request,
        other => panic!("{other:?}"),
    };
    quiescent(&fleet);
    fleet
        .resolve_cost(1, inspected.task_id, inspected.id, 2)
        .unwrap();
    let dispatched = request(&fleet);
    assert_eq!(inspected.id, dispatched.id);
}

#[test]
fn replies_do_not_refill_request_credit_and_duplicate_frames_do_not_either() {
    let mut config = config();
    config.host_budget = 1;
    let fleet = fleet(config, false);
    grant(&fleet, 1);
    let first = request(&fleet);
    quiescent(&fleet);
    fleet
        .reply(1, first.task_id, first.id, ReplyValue::Unit)
        .unwrap();
    quiescent(&fleet);
    let retired = fleet.metrics().retired;
    grant(&fleet, 1);
    // A query is an ordered mailbox barrier, without injecting execution credit.
    fleet.terminal_update(1, 99, u64::MAX).unwrap();
    assert!(matches!(
        next(&fleet),
        FleetEvent::TerminalUpdate { request: 99, .. }
    ));
    assert_eq!(fleet.metrics().retired, retired);
    grant(&fleet, 2);
    assert_ne!(request(&fleet).id, first.id);
}

#[test]
fn expired_authorization_blocks_even_with_unspent_compute_credit() {
    let fleet = fleet(config(), false);
    fleet
        .grant_frame(1, 1, 64, Duration::from_secs(1), Instant::now())
        .unwrap();
    assert_eq!(quiescent(&fleet), 0);
    assert_eq!(fleet.metrics().advances, 0);
    grant(&fleet, 1);
    fleet.terminal_update(1, 99, u64::MAX).unwrap();
    assert!(matches!(next(&fleet), FleetEvent::TerminalUpdate { .. }));
    assert_eq!(fleet.metrics().advances, 0);
    grant(&fleet, 2);
    request(&fleet);
}

#[test]
fn zero_compute_credit_blocks_all_machines_on_the_same_worker() {
    let make = || {
        ComputerMachine::start(
            crate::execution::fixtures::empty_loop_artifact(1),
            profile(),
            &[],
            &[],
        )
        .unwrap()
    };
    let mut config = config();
    config.workers = 1;
    let fleet = FleetScheduler::new_with_autonomous_frames(
        vec![(1, make()), (2, make())],
        config,
        Vec::new(),
        FleetMemoryLimits::default(),
    )
    .unwrap();
    fleet
        .grant_frame(
            1,
            1,
            64,
            Duration::ZERO,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
    assert_eq!(quiescent(&fleet), 0);
    fleet
        .grant_frame(
            2,
            1,
            64,
            Duration::from_secs(1),
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
    assert_eq!(quiescent(&fleet), 0);
    assert_eq!(fleet.metrics().advances, 0);
    grant(&fleet, 2);
    assert!(quiescent(&fleet) > 0);
}

#[test]
fn frame_and_legacy_grants_are_not_interchangeable() {
    let fleet = fleet(config(), false);
    assert_eq!(fleet.grant(1, 1, 64), Err(SubmitError::InvalidInput));
    let legacy = FleetScheduler::new(Vec::new(), config()).unwrap();
    assert_eq!(
        legacy.grant_frame(1, 1, 64, Duration::ZERO, Instant::now()),
        Err(SubmitError::InvalidInput)
    );
}

#[test]
fn host_wait_does_not_spend_execution_time() {
    let fleet = fleet(config(), false);
    let allowance = Duration::from_millis(100);
    fleet
        .grant_frame(1, 1, 64, allowance, Instant::now() + Duration::from_secs(5))
        .unwrap();
    let first = request(&fleet);
    quiescent(&fleet);
    // Deliberately exceed the whole execution allowance while no native slice runs.
    thread::sleep(allowance + Duration::from_millis(20));
    fleet
        .reply(1, first.task_id, first.id, ReplyValue::Unit)
        .unwrap();
    assert_ne!(request(&fleet).id, first.id);
}

#[test]
fn reply_is_retained_without_execution_credit_until_a_fresh_frame() {
    let mut config = config();
    config.maximum_advances_per_tick = 1;
    let fleet = fleet(config, false);
    grant(&fleet, 1);
    let first = request(&fleet);
    quiescent(&fleet);
    fleet
        .reply(1, first.task_id, first.id, ReplyValue::Unit)
        .unwrap();
    // The query is an ordered mailbox barrier: the reply has been accepted,
    // but it must not authorize another native slice.
    fleet.terminal_update(1, 99, u64::MAX).unwrap();
    assert!(matches!(next(&fleet), FleetEvent::TerminalUpdate { .. }));
    let retired = fleet.metrics().retired;
    thread::sleep(Duration::from_millis(20));
    assert_eq!(fleet.metrics().advances, 1);
    assert_eq!(fleet.metrics().retired, retired);
    assert!(fleet.try_event().is_none());

    // A new Grant wakes the worker; the reply must not need retransmission.
    grant(&fleet, 2);
    let second = request(&fleet);
    assert_ne!(second.id, first.id);
    quiescent(&fleet);
    fleet
        .reply(1, second.task_id, second.id, ReplyValue::Unit)
        .unwrap();
    fleet.terminal_update(1, 100, u64::MAX).unwrap();
    assert!(matches!(next(&fleet), FleetEvent::TerminalUpdate { .. }));
    assert_eq!(fleet.metrics().advances, 2);
    grant(&fleet, 3);
    assert!(matches!(
        next(&fleet),
        FleetEvent::Boundary {
            outcome: ComputerAdvanceOutcome::Halted(_),
            tick: 3,
            ..
        }
    ));
}

#[test]
fn automatic_frames_preserve_retirement_limit() {
    let machine = ComputerMachine::start(
        crate::execution::fixtures::empty_loop_artifact(1),
        profile(),
        &[],
        &[],
    )
    .unwrap();
    let fleet = FleetScheduler::new_with_autonomous_frames(
        vec![(1, machine)],
        config(),
        Vec::new(),
        FleetMemoryLimits::default(),
    )
    .unwrap();
    for tick in [1, 2] {
        fleet
            .grant_frame(
                1,
                tick,
                1,
                Duration::from_secs(1),
                Instant::now() + Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(quiescent(&fleet), 1);
        assert_eq!(fleet.metrics().retired, tick);
    }
}

#[test]
fn progress_explains_budget_exhaustion_and_waiting_without_losing_unused_credit() {
    let fleet = fleet(config(), false);
    fleet
        .grant_frame(
            1,
            1,
            64,
            Duration::ZERO,
            Instant::now() + Duration::from_secs(5),
        )
        .unwrap();
    let FleetEvent::Quiescent {
        frame: Some(progress),
        ..
    } = next(&fleet)
    else {
        panic!("missing frame accounting");
    };
    assert_eq!(
        progress,
        FleetFrameProgress {
            execution_nanos: 0,
            instructions_left: 64,
            requests_left: 64,
            advances_left: 32,
            reason: FleetWaitReason::ExecutionTime,
        }
    );
    grant(&fleet, 2);
    request(&fleet);
    let FleetEvent::Quiescent {
        frame: Some(progress),
        ..
    } = next(&fleet)
    else {
        panic!("missing frame accounting");
    };
    assert_eq!(progress.reason, FleetWaitReason::Host);
    assert!(progress.instructions_left > 0);
    assert_eq!(progress.requests_left, 63);
    assert!(progress.execution_nanos > 0);
    fleet.stop_with_lifecycle_poll(1).unwrap();
    wait_lifecycle(&fleet, 1);
    let stopped = fleet.try_stopped(1).unwrap();
    let final_progress = stopped.quiescent.unwrap().frame.unwrap();
    assert_eq!(final_progress.execution_nanos, progress.execution_nanos);
}

#[test]
fn terminal_input_resumes_the_same_frame() {
    use crate::{TerminalKey, TerminalKeyAction, TerminalKeyEvent, TerminalModifiers};
    for canonical in [false, true] {
        let machine = ComputerMachine::start(
            crate::execution::fixtures::stdio_conformance_artifact(&[]),
            profile(),
            &[],
            &[],
        )
        .unwrap();
        let fleet = FleetScheduler::new_with_autonomous_frames(
            vec![(1, machine)],
            config(),
            Vec::new(),
            FleetMemoryLimits::default(),
        )
        .unwrap();
        fleet
            .grant_frame(
                1,
                1,
                100_000,
                Duration::from_secs(1),
                Instant::now() + Duration::from_secs(5),
            )
            .unwrap();
        assert!(matches!(
            next(&fleet),
            FleetEvent::Boundary {
                outcome: ComputerAdvanceOutcome::WaitingForTerminalEvent,
                ..
            }
        ));
        quiescent(&fleet);
        if canonical {
            fleet
                .canonical_line(1, "hello".encode_utf16().collect())
                .unwrap();
        } else {
            fleet.terminal_text(1, "hello".into()).unwrap();
            fleet.terminal_update(1, 99, u64::MAX).unwrap();
            loop {
                if matches!(next(&fleet), FleetEvent::TerminalUpdate { request: 99, .. }) {
                    break;
                }
            }
            fleet
                .terminal_key(
                    1,
                    TerminalKeyEvent::new(
                        TerminalKey::Enter,
                        TerminalKeyAction::Press,
                        TerminalModifiers::default(),
                    ),
                )
                .unwrap();
        }
        loop {
            match next(&fleet) {
                FleetEvent::Boundary {
                    outcome: ComputerAdvanceOutcome::Halted(_),
                    tick: 1,
                    ..
                } => break,
                FleetEvent::Quiescent {
                    frame: Some(progress),
                    ..
                } => {
                    assert!(
                        progress.instructions_left > 0 && progress.advances_left > 0,
                        "canonical={canonical}: {progress:?}"
                    );
                }
                FleetEvent::Boundary {
                    outcome: ComputerAdvanceOutcome::WaitingForTerminalEvent,
                    ..
                } => {}
                other => panic!("canonical={canonical}: {other:?}"),
            }
        }
    }
}

#[test]
fn fleet_clock_shares_capacity_rotates_remainders_and_drops_ineligible_computers() {
    let machines = (0..3)
        .map(|id| {
            (
                id,
                ComputerMachine::start(
                    crate::execution::fixtures::empty_loop_artifact(1),
                    profile(),
                    &[],
                    &[],
                )
                .unwrap(),
            )
        })
        .collect();
    let fleet = FleetScheduler::new_with_autonomous_frames(
        machines,
        config(),
        vec![],
        FleetMemoryLimits::default(),
    )
    .unwrap();
    let members = (0..3)
        .map(|machine| ClockMember {
            machine,
            demand: true,
            receipt: true,
            gated: false,
        })
        .collect::<Vec<_>>();
    let publish = |tick, cap, capacity, members| {
        fleet.publish_tick(
            tick,
            cap,
            capacity,
            Duration::from_secs(2),
            Instant::now() + Duration::from_secs(2),
            members,
        )
    };
    let mut totals = [0; 3];
    for tick in 1..=3 {
        publish(tick, 4, 2, (tick == 1).then_some(members.as_slice())).unwrap();
        let mut observed = HashSet::new();
        for _ in 0..3 {
            let FleetEvent::Quiescent {
                machine,
                tick: got,
                retired,
                ..
            } = next(&fleet)
            else {
                panic!("expected receipt");
            };
            assert_eq!(got, tick);
            assert!(observed.insert(machine));
            assert!(retired <= 1);
            totals[machine as usize] += retired;
        }
        assert_eq!(fleet.clock_usage()[0], tick * 2);
        assert_eq!(publish(tick, 4, 2, None), Err(SubmitError::InvalidInput));
    }
    assert_eq!(totals, [2, 2, 2]);
    publish(20, 3, 200, Some(&members[..1])).unwrap();
    assert!(matches!(
        next(&fleet),
        FleetEvent::Quiescent {
            machine: 0,
            tick: 20,
            retired: 3,
            ..
        }
    ));
    assert_eq!(fleet.clock_usage()[0], 9);
    assert_eq!(
        fleet.grant_frame(2, 20, 20, Duration::from_secs(1), Instant::now()),
        Err(SubmitError::InvalidInput)
    );
}

#[test]
fn stable_compute_roster_does_not_emit_a_receipt_on_each_tick() {
    let machine = ComputerMachine::start(
        crate::execution::fixtures::empty_loop_artifact(1),
        profile(),
        &[],
        &[],
    )
    .unwrap();
    let fleet = FleetScheduler::new_with_autonomous_frames(
        vec![(0, machine)],
        config(),
        vec![],
        FleetMemoryLimits::default(),
    )
    .unwrap();
    let members = [ClockMember {
        machine: 0,
        demand: true,
        receipt: false,
        gated: false,
    }];
    for tick in 1..=5 {
        fleet
            .publish_tick(
                tick,
                64,
                16,
                Duration::from_secs(1),
                Instant::now() + Duration::from_secs(5),
                (tick == 1).then_some(&members),
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while fleet.clock_usage()[0] != tick * 16 {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        if tick == 1 {
            assert!(matches!(
                next(&fleet),
                FleetEvent::Quiescent { tick: 1, .. }
            ));
        }
    }
    // A FIFO inspection is a worker barrier after the final slice.
    fleet.resource_snapshot(0, 40).unwrap();
    assert!(matches!(next(&fleet), FleetEvent::ResourceSnapshot { .. }));
}

fn busy_lane(count: u64) -> FleetScheduler {
    let machines = (0..count)
        .map(|id| {
            (
                id,
                ComputerMachine::start(
                    crate::execution::fixtures::empty_loop_artifact(1),
                    profile(),
                    &[],
                    &[],
                )
                .unwrap(),
            )
        })
        .collect();
    let mut cfg = config();
    cfg.workers = 1;
    FleetScheduler::new_with_autonomous_frames(machines, cfg, vec![], FleetMemoryLimits::default())
        .unwrap()
}

#[test]
fn one_slice_worker_rotates_even_when_world_ticks_skip_a_whole_roster() {
    let fleet = busy_lane(4);
    let members = [0, 1, 2, 3].map(|machine| ClockMember {
        machine,
        demand: true,
        receipt: true,
        gated: false,
    });
    let mut totals = [0; 4];
    for round in 1..=8 {
        fleet
            .publish_tick(
                round * 4,
                1,
                4,
                Duration::from_nanos(1),
                Instant::now() + Duration::from_secs(5),
                (round == 1).then_some(&members),
            )
            .unwrap();
        for _ in &members {
            let FleetEvent::Quiescent {
                machine,
                retired,
                tick,
                ..
            } = next(&fleet)
            else {
                panic!("expected a frame receipt");
            };
            assert_eq!(tick, round * 4);
            totals[machine as usize] += retired;
        }
    }
    assert_eq!(totals, [2; 4]);
}

#[test]
fn gated_clock_member_waits_for_ordered_input_while_another_computer_runs() {
    let fleet = busy_lane(2);
    let member = |machine, gated| ClockMember {
        machine,
        gated,
        demand: true,
        receipt: true,
    };
    let time = Duration::from_secs(2);
    let deadline = Instant::now() + time;
    let members = [member(0, true), member(1, false)];
    fleet
        .publish_tick(1, 8, 16, time, deadline, Some(&members))
        .unwrap();
    assert!(matches!(
        next(&fleet),
        FleetEvent::Quiescent {
            machine: 1,
            retired: 8,
            ..
        }
    ));
    assert_eq!(fleet.clock_usage()[0], 8);
    assert_eq!(
        fleet.publish_tick(2, 8, 16, time, deadline, Some(&[])),
        Err(SubmitError::Full)
    );
    fleet.release_clock_member(0, 1).unwrap();
    assert!(matches!(
        next(&fleet),
        FleetEvent::Quiescent {
            machine: 0,
            tick: 1,
            retired: 8,
            ..
        }
    ));
    fleet
        .publish_tick(2, 8, 16, time, deadline, Some(&[]))
        .unwrap();
    fleet.resource_snapshot(0, 100).unwrap();
    assert!(matches!(next(&fleet), FleetEvent::ResourceSnapshot { .. }));
    assert_eq!(fleet.clock_usage()[0], 16);
}

#[test]
fn detaching_a_gated_machine_cancels_its_clock_before_checkpoint() {
    let machine = ComputerMachine::start(
        crate::execution::fixtures::empty_loop_artifact(1),
        profile(),
        &[],
        &[],
    )
    .unwrap();
    let fleet = FleetScheduler::new_with_autonomous_frames(
        vec![(1, machine)],
        config(),
        vec![],
        FleetMemoryLimits::default(),
    )
    .unwrap();
    let members = [ClockMember {
        machine: 1,
        gated: true,
        demand: true,
        receipt: true,
    }];
    let time = Duration::from_secs(1);
    fleet
        .publish_tick(1, 64, 64, time, Instant::now() + time, Some(&members))
        .unwrap();
    fleet.detach_for_checkpoint(1, 1).unwrap();
    let limit = Instant::now() + Duration::from_secs(3);
    let completion = loop {
        if let Some(completion) = fleet.try_detached(1) {
            break completion;
        }
        assert!(Instant::now() < limit);
        std::thread::yield_now();
    };
    let FleetDetachResult::Detached { computer, timers } = completion.result else {
        panic!("checkpoint rejected");
    };
    assert!(fleet
        .publish_tick(2, 64, 64, time, Instant::now() + time, None)
        .is_err());
    assert_eq!(fleet.clock_usage()[0], 0);
    fleet
        .publish_tick(2, 64, 64, time, Instant::now() + time, Some(&[]))
        .unwrap();
    assert_eq!(fleet.clock_usage()[1], 64);
    let restored = fleet
        .attach_with_timers(computer, 100, timers)
        .map_err(|(e, _)| e)
        .unwrap();
    assert_ne!(restored, 1);
    let restored_roster = [ClockMember {
        machine: restored,
        demand: true,
        receipt: true,
        gated: false,
    }];
    fleet
        .publish_tick(
            100,
            2,
            1024,
            time,
            Instant::now() + time,
            Some(&restored_roster),
        )
        .unwrap();
    assert!(
        matches!(next(&fleet), FleetEvent::Quiescent { machine, tick:100, retired:2, .. } if machine==restored)
    );
    assert_eq!(fleet.clock_usage()[0], 2);
}

#[test]
fn interrupt_unwinds_without_guest_credit_and_parent_waits_for_a_fresh_frame() {
    use crate::{TerminalKey, TerminalKeyAction, TerminalKeyEvent, TerminalModifiers};

    for (credit, time, authorization) in [
        (0, Duration::from_secs(1), Duration::from_secs(5)),
        (1, Duration::from_secs(1), Duration::from_secs(5)),
        (64, Duration::ZERO, Duration::from_secs(5)),
        (64, Duration::from_secs(1), Duration::ZERO),
    ] {
        let computer = with_live_child(crate::execution::fixtures::empty_loop_artifact(1));
        let fleet = FleetScheduler::new_with_autonomous_frames(
            vec![(1, computer)],
            config(),
            vec![],
            FleetMemoryLimits::default(),
        )
        .unwrap();
        fleet
            .grant_frame(1, 1, credit, time, Instant::now() + authorization)
            .unwrap();
        let retired = quiescent(&fleet);
        assert_eq!(retired, u64::from(credit == 1));
        let advances = fleet.metrics().advances;
        fleet
            .terminal_key(
                1,
                TerminalKeyEvent::new(
                    TerminalKey::C,
                    TerminalKeyAction::Press,
                    TerminalModifiers::new(TerminalModifiers::CONTROL).unwrap(),
                ),
            )
            .unwrap();
        assert!(matches!(
            next(&fleet),
            FleetEvent::Boundary {
                tick: 1,
                outcome: ComputerAdvanceOutcome::ProcessExited(1),
                ..
            }
        ));
        assert_eq!(quiescent(&fleet), retired);
        assert_eq!(fleet.metrics().advances, advances);
        grant(&fleet, 2);
        assert!(matches!(
            next(&fleet),
            FleetEvent::Boundary {
                tick: 2,
                outcome: ComputerAdvanceOutcome::Halted(Some(ComputerValue::I32(130))),
                ..
            }
        ));
    }
}

#[test]
fn hibernation_replays_varying_grants_and_pending_interrupt_without_replaying_credit() {
    use crate::{
        ComputerCheckpointLimits, ComputerFileSystem, ComputerId, ComputerRestoreEnvironment,
        FileCapability, FileRights, FileSystemLimits, ProcessLimits, TerminalKey,
        TerminalKeyAction, TerminalKeyEvent, TerminalModifiers, VirtualPath,
    };

    let id = ComputerId::from_bytes([7; 16]);
    let limits = ComputerCheckpointLimits::default();
    let snapshot = |computer: &ComputerMachine| computer.checkpoint(id, b"host", limits).unwrap();
    let restore = |bytes: &[u8]| {
        let fs = FileSystemLimits::testing();
        let (machine, host) = ComputerMachine::restore_checkpoint(
            ComputerRestoreEnvironment {
                id,
                profile: profile(),
                process_limits: ProcessLimits::default(),
                addon_bindings: &[],
                filesystem: ComputerFileSystem::with_limits(fs),
                initial_file_capability: FileCapability::new(
                    VirtualPath::parse_utf8("/home", &fs).unwrap(),
                    FileRights::OWNER,
                ),
            },
            bytes,
            limits,
        )
        .unwrap();
        assert_eq!(host, b"host");
        assert_eq!(snapshot(&machine), bytes);
        machine
    };
    let mut reference = with_live_child(crate::execution::fixtures::empty_loop_artifact(7));
    let mut saved = snapshot(&reference);
    let fleet = FleetScheduler::new_with_autonomous_frames(
        vec![],
        config(),
        vec![],
        FleetMemoryLimits::default(),
    )
    .unwrap();
    // Fresh identities and large gaps in world time must leave a partially
    // paid block at its exact PC. Only the next grant authorizes progress.
    let mut tick = 0;
    for credit in [1, 0, 5, 1, 23, 8, 63] {
        tick += 1000;
        let actor = fleet
            .attach_with_timers(Box::new(restore(&saved)), tick, vec![])
            .unwrap_or_else(|(e, _)| panic!("attach: {e:?}"));
        fleet
            .grant_frame(
                actor,
                tick + 1,
                credit,
                Duration::from_secs(1),
                Instant::now() + Duration::from_secs(5),
            )
            .unwrap();
        assert_eq!(quiescent(&fleet), u64::from(credit));
        fleet.detach_for_checkpoint(actor, tick + 1).unwrap();
        wait_lifecycle(&fleet, actor);
        let FleetDetachResult::Detached { computer, timers } =
            fleet.try_detached(actor).unwrap().result
        else {
            panic!("detach refused")
        };
        assert!(timers.is_empty());
        saved = snapshot(&computer);
        assert_eq!(
            reference
                .advance_with_retirement_count(64, 64, 64, credit)
                .unwrap(),
            (ComputerAdvanceOutcome::SliceExhausted, u64::from(credit))
        );
        assert_eq!(saved, snapshot(&reference), "credit {credit}");
    }
    reference
        .submit_terminal_key(TerminalKeyEvent::new(
            TerminalKey::C,
            TerminalKeyAction::Press,
            TerminalModifiers::new(TerminalModifiers::CONTROL).unwrap(),
        ))
        .unwrap();
    let actor = fleet
        .attach(Box::new(restore(&snapshot(&reference))))
        .unwrap_or_else(|(e, _)| panic!("attach: {e:?}"));
    fleet
        .grant_frame(actor, tick + 2, 0, Duration::ZERO, Instant::now())
        .unwrap();
    assert!(matches!(
        next(&fleet),
        FleetEvent::Boundary {
            outcome: ComputerAdvanceOutcome::ProcessExited(1),
            ..
        }
    ));
    assert_eq!(quiescent(&fleet), 0);
    fleet.detach_for_checkpoint(actor, tick + 2).unwrap();
    wait_lifecycle(&fleet, actor);
    let FleetDetachResult::Detached { computer, .. } = fleet.try_detached(actor).unwrap().result
    else {
        panic!("detach refused")
    };
    assert_eq!(
        reference.advance(0, 0, 0).unwrap(),
        ComputerAdvanceOutcome::ProcessExited(1)
    );
    assert_eq!(snapshot(&computer), snapshot(&reference));
    let mut resumed = restore(&snapshot(&computer));
    assert_eq!(
        resumed.advance(64, 64, 64).unwrap(),
        ComputerAdvanceOutcome::Halted(Some(ComputerValue::I32(130)))
    );
}

#[test]
fn metered_clock_caps_work_across_slices_and_discards_unused_credit() {
    let fleet = busy_lane(1);
    let members = [ClockMember {
        machine: 0,
        demand: true,
        receipt: true,
        gated: false,
    }];
    let time = Duration::from_secs(3);
    for (tick, cap, expected) in [(1, 10, 10), (4, 500, 101), (5, 500, 101)] {
        let limits = ClockLimits {
            instructions: cap,
            capacity: 500,
            fuel: Some(101),
        };
        let deadline = Instant::now() + time;
        fleet
            .publish_metered_tick(
                tick,
                limits,
                time,
                deadline,
                (tick == 1).then_some(&members),
            )
            .unwrap();
        assert_eq!(
            fleet.publish_metered_tick(tick, limits, time, deadline, None),
            Err(SubmitError::InvalidInput)
        );
        let event = next(&fleet);
        let FleetEvent::Quiescent { retired, .. } = event else {
            panic!("missing receipt {event:?}")
        };
        assert_eq!(retired, expected);
    }
    assert_eq!(fleet.fuel_usage(), [212, 2]);
}

#[test]
fn metered_clock_charges_dynamic_array_work_without_retirement() {
    let machine = ComputerMachine::start(
        crate::execution::fixtures::array_allocation_artifact(32768),
        profile(),
        &[],
        &[],
    )
    .unwrap();
    let fleet = FleetScheduler::new_with_autonomous_frames(
        vec![(0, machine)],
        config(),
        vec![],
        FleetMemoryLimits::default(),
    )
    .unwrap();
    let members = [ClockMember {
        machine: 0,
        demand: true,
        receipt: true,
        gated: false,
    }];
    let time = Duration::from_secs(3);
    for tick in 1..=2 {
        let limits = ClockLimits {
            instructions: 500,
            capacity: 500,
            fuel: Some(100),
        };
        fleet
            .publish_metered_tick(
                tick,
                limits,
                time,
                Instant::now() + time,
                (tick == 1).then_some(&members),
            )
            .unwrap();
        let event = next(&fleet);
        let FleetEvent::Quiescent { retired, .. } = event else {
            panic!("missing receipt {event:?}")
        };
        if tick == 2 {
            assert_eq!(retired, 0);
        }
        assert_eq!(fleet.fuel_usage(), [100 * tick, tick]);
    }
}

fn pid_machine(count: usize) -> ComputerMachine {
    ComputerMachine::start(
        crate::execution::fixtures::pid_queries_artifact(count),
        profile(),
        &[],
        &[],
    )
    .unwrap()
}

#[test]
fn local_queries_share_one_autonomous_advance() {
    let fleet = FleetScheduler::new_with_autonomous_frames(
        vec![(1, pid_machine(2))],
        FleetConfig {
            maximum_advances_per_tick: 1,
            ..config()
        },
        Vec::new(),
        FleetMemoryLimits::default(),
    )
    .unwrap();
    grant(&fleet, 1);
    let event = next(&fleet);
    assert!(
        matches!(
            event,
            FleetEvent::Boundary {
                outcome: ComputerAdvanceOutcome::Halted(_),
                tick: 1,
                ..
            }
        ),
        "{event:?}"
    );
}

#[test]
fn local_queries_preserve_slice_limits() {
    let run = |guest, limit| {
        pid_machine(8)
            .advance_counted(guest, 64, 0, limit, true)
            .unwrap()
    };
    let slice = ComputerAdvanceOutcome::SliceExhausted;
    // A block charged at entry leaves no credit to start a new minimum slice.
    let mut machine = pid_machine(8);
    let minimum = machine.minimum_guest_budget();
    assert_eq!(run(minimum, 64), (slice.clone(), 1));
    assert_eq!(run(4096, 2), (slice.clone(), 2));
    assert_eq!(run(4096, 64), (slice.clone(), 5));
    assert_eq!(
        machine
            .advance_with_retirement_count(4096, 64, 0, 64)
            .unwrap(),
        (slice, 1)
    );
}
