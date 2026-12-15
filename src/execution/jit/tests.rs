use super::*;
use crate::execution::{
    checkpoint::{Reader, Writer},
    error::Outcome,
    fixtures,
    frame::FrameReservation,
    image::ExecutionImage,
    machine::Machine,
    prepared::{
        tests::{backed_arena, simple_code},
        *,
    },
};

fn native(code: &PreparedCode, len: usize) -> Arc<lower::CompiledRun> {
    Arc::new(
        lower::compile(
            lower::Plan::read(code, 0, len).unwrap(),
            Reservation::acquire().unwrap(),
        )
        .unwrap(),
    )
}

fn signature(run: &SimpleRun) -> (usize, u64, String) {
    (
        run.instruction,
        run.attempts,
        match &run.end {
            RunEnd::Boundary => "boundary".into(),
            RunEnd::Branch(target) => format!("branch:{target}"),
            RunEnd::Failure(InstructionFailure::Fault(fault)) => format!("fault:{fault:?}"),
            RunEnd::Failure(InstructionFailure::Trap(trap)) => format!("trap:{trap:?}"),
        },
    )
}

fn compare_run(
    code: &PreparedCode,
    compiled: &lower::CompiledRun,
    input: &[u8],
    limit: u64,
    headroom: u64,
) {
    let mut a = backed_arena(input.len() as u32);
    let mut b = backed_arena(input.len() as u32);
    let reservation = FrameReservation {
        base: 0,
        byte_len: input.len() as u32,
    };
    let mut reference = a.prepared_frame(reservation).unwrap();
    let mut candidate = b.prepared_frame(reservation).unwrap();
    reference.jit_bytes().copy_from_slice(input);
    candidate.jit_bytes().copy_from_slice(input);
    let expected = execute_run(
        code,
        &mut reference,
        0,
        0,
        compiled.len,
        RunBudget { limit, headroom },
        |_, _| unreachable!(),
    );
    let actual = if limit.min(headroom) >= compiled.len as u64
        && input.len() >= compiled.required_bytes as usize
    {
        compiled.execute(&mut candidate, 0, None)
    } else {
        execute_run(
            code,
            &mut candidate,
            0,
            0,
            compiled.len,
            RunBudget { limit, headroom },
            |_, _| unreachable!(),
        )
    };
    assert_eq!(signature(&expected), signature(&actual));
    assert_eq!(reference.jit_bytes(), candidate.jit_bytes());
}

#[test]
fn generated_numeric_operations_match_interpreter_edge_bits_and_random_inputs() {
    for opcode in (1..=142).filter(|&op| {
        lower::numeric_type(op).is_some()
            || matches!(
                op,
                I32_TO_F32
                    | I32_TO_I64
                    | U32_TO_I64
                    | I64_TO_I32
                    | U32_TO_F32
                    | F32_TO_I32
                    | F64_TO_I32
                    | I32_TO_F64
                    | U32_TO_F64
                    | BOOL_EQ
                    | BOOL_NE
            )
    }) {
        let code = simple_code(
            &(0..4)
                .map(|i| Operation {
                    opcode,
                    dst: 16 + i * 8,
                    lhs: 0,
                    rhs: 8,
                })
                .collect::<Vec<_>>(),
        );
        let compiled = native(&code, 4);
        let values = [
            0_u64,
            1,
            u64::MAX,
            16_777_217,
            0x4eff_ffff,
            0x4f00_0000,
            0xcf00_0001,
            2_147_483_647.75_f64.to_bits(),
            (-2_147_483_648.25_f64).to_bits(),
            0x7fff_ffff,
            0x8000_0000,
            0x8000_0000_0000_0000,
            0xffff_ffff,
            0x7f80_0000,
            0x7fc0_1234,
            0x7ff0_0000_0000_0000,
            0x7ff0_1234_5678_1234,
        ];
        for &lhs in &values {
            for &rhs in &values {
                let mut input = [0xa5; 64];
                input[..8].copy_from_slice(&lhs.to_le_bytes());
                input[8..16].copy_from_slice(&rhs.to_le_bytes());
                compare_run(&code, &compiled, &input, 4, u64::MAX);
            }
        }
        let mut random = 0x1234_5678_1234_5678_u64;
        for _ in 0..128 {
            let mut input = [0; 64];
            for chunk in input.as_chunks_mut::<8>().0 {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                chunk.copy_from_slice(&random.to_le_bytes());
            }
            compare_run(&code, &compiled, &input, 4, u64::MAX);
        }
    }
}

#[test]
fn integer_conversions_read_before_overlapping_writes() {
    let code = simple_code(&[
        Operation {
            opcode: I32_TO_I64,
            dst: 0,
            lhs: 4,
            rhs: 0,
        },
        Operation {
            opcode: I64_TO_I32,
            dst: 4,
            lhs: 0,
            rhs: 0,
        },
        Operation {
            opcode: U32_TO_I64,
            dst: 8,
            lhs: 4,
            rhs: 0,
        },
        Operation {
            opcode: I64_TO_I32,
            dst: 8,
            lhs: 8,
            rhs: 0,
        },
    ]);
    let compiled = native(&code, 4);
    assert_eq!(compiled.required_bytes, 16);
    for value in [i32::MIN, -1, 0, 1, i32::MAX] {
        let mut input = [0xa5; 16];
        input[4..8].copy_from_slice(&value.to_le_bytes());
        for cut in 0..=4 {
            compare_run(&code, &compiled, &input, cut, u64::MAX);
            compare_run(&code, &compiled, &input, 4, cut);
        }
    }
}

#[test]
fn native_fault_pc_prior_effects_branches_and_all_budget_cuts_match() {
    for terminal in [
        Operation {
            opcode: COPY_BOOL,
            dst: 24,
            lhs: 0,
            rhs: 0,
        },
        Operation {
            opcode: COPY_CHAR,
            dst: 24,
            lhs: 0,
            rhs: 0,
        },
        Operation {
            opcode: 13,
            dst: 24,
            lhs: 0,
            rhs: 8,
        },
        Operation {
            opcode: BRANCH,
            dst: 0,
            lhs: 7,
            rhs: 8,
        },
        Operation {
            opcode: JUMP,
            dst: 11,
            lhs: 0,
            rhs: 0,
        },
    ] {
        let code = simple_code(&[
            Operation {
                opcode: IMMEDIATE32,
                dst: 16,
                lhs: 123,
                rhs: 0,
            },
            Operation {
                opcode: COPY64,
                dst: 32,
                lhs: 0,
                rhs: 0,
            },
            Operation {
                opcode: NOP,
                ..Operation::default()
            },
            terminal,
        ]);
        let compiled = native(&code, 4);
        for value in [0_u32, 1, 2, 65535, 65536, u32::MAX] {
            let mut input = [0; 64];
            input[..4].copy_from_slice(&value.to_le_bytes());
            for limit in 0..=5 {
                for headroom in 0..=5 {
                    compare_run(&code, &compiled, &input, limit, headroom);
                }
            }
        }
    }
}

#[test]
fn overlapping_component_copies_are_sequential_and_unaligned() {
    let mut code = simple_code(
        &[Operation {
            opcode: COPIES,
            dst: 0,
            lhs: 2,
            rhs: 0,
        }; 4],
    );
    code.copies = vec![
        Copy {
            src: 1,
            dst: 3,
            width: 4,
        },
        Copy {
            src: 3,
            dst: 5,
            width: 8,
        },
    ]
    .into_boxed_slice();
    let compiled = native(&code, 4);
    compare_run(&code, &compiled, &[0x5a; 64], 4, 4);
    let mut input = [0; 64];
    for (i, x) in input.iter_mut().enumerate() {
        *x = i as u8;
    }
    compare_run(&code, &compiled, &input, 4, 4);
}

#[test]
fn compiled_entry_checks_short_frames_budgets_and_accounting_headroom() {
    let code = simple_code(
        &[Operation {
            opcode: COPY64,
            dst: 32,
            lhs: 0,
            rhs: 0,
        }; 4],
    );
    let owner = code.jit.get_or_init(|| Arc::new(JitState::default()));
    let slot = &owner.slots[slot_index(0)];
    slot.key.store(0, Ordering::Release);
    slot.native.set(native(&code, 4)).unwrap();
    for capacity in [16, 64] {
        let mut arena = backed_arena(capacity);
        let reservation = FrameReservation {
            base: 0,
            byte_len: capacity,
        };
        for (limit, headroom) in [(3, 8), (8, 3), (4, 4)] {
            let actual = try_execute(
                &code,
                |size, _| arena.jit_windows(reservation, size),
                Location {
                    block: None,
                    code_start: 0,
                    instruction: 0,
                    block_len: 4,
                },
                &RunBudget { limit, headroom },
                None,
                || panic!("prefix entry must not construct region state"),
            );
            assert_eq!(
                actual.is_some(),
                capacity == 64 && limit >= 4 && headroom >= 4
            );
        }
    }
}

#[test]
fn hotness_publication_and_executable_lifetime_are_shared_across_threads() {
    let code = Arc::new(simple_code(
        &[Operation {
            opcode: IMMEDIATE32,
            dst: 0,
            lhs: 77,
            rhs: 0,
        }; 4],
    ));
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let code = code.clone();
            scope.spawn(move || {
                let mut arena = backed_arena(64);
                let reservation = FrameReservation {
                    base: 0,
                    byte_len: 64,
                };
                for _ in 0..HOT {
                    let _ = try_execute(
                        &code,
                        |size, _| arena.jit_windows(reservation, size),
                        Location {
                            block: None,
                            code_start: 0,
                            instruction: 0,
                            block_len: 4,
                        },
                        &RunBudget {
                            limit: 4,
                            headroom: 4,
                        },
                        None,
                        || None,
                    );
                }
            });
        }
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while statistics(&code).pending != 0 && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(statistics(&code).compiled, 1);
    assert_eq!(statistics(&code).failures, 0);
    let native = code.jit.get().unwrap().slots[slot_index(0)]
        .native
        .get()
        .unwrap()
        .clone();
    let budget = code.jit.get().unwrap().budget.clone();
    assert_eq!(budget.usage().1.modules, 1);
    let weak = Arc::downgrade(&native);
    let mapped = native.mapped_counter.clone();
    assert!(mapped.load(Ordering::Relaxed) > 0);
    drop(code);
    let mut arena = backed_arena(64);
    let mut frame = arena
        .prepared_frame(FrameReservation {
            base: 0,
            byte_len: 64,
        })
        .unwrap();
    assert_eq!(native.execute(&mut frame, 0, None).attempts, 4);
    assert_eq!(frame.read::<4>(0).unwrap(), 77_u32.to_le_bytes());
    drop(native);
    assert!(weak.upgrade().is_none());
    assert_eq!(mapped.load(Ordering::Relaxed), 0);
    assert_eq!(budget.usage().1, resources::Usage::default());
}

fn checkpoint(machine: &Machine) -> Vec<u8> {
    let mut writer = Writer::new(8 * 1024 * 1024);
    machine.write_checkpoint_state(&mut writer).unwrap();
    writer.finish()
}

#[test]
fn jit_machine_matches_traces_and_checkpoint_bytes_at_slice_boundaries() {
    // Real verified control flow, frame overlap, calls, tasks, exceptions and GC paths.
    let mut artifacts: Vec<_> = fixtures::performance_workloads()
        .into_iter()
        .map(|x| x.artifact)
        .collect();
    let heap_fixture = artifacts.len();
    artifacts.extend([
        fixtures::jit_heap_loop_artifact(),
        fixtures::jit_numeric_loop_artifact(),
        fixtures::nested_call_artifact(),
        fixtures::nested_fault_artifact(),
        fixtures::task_spawn_join_artifact(),
        fixtures::channel_handoff_artifact(),
        fixtures::exception_artifact(true, true, false),
    ]);
    let mut hits = 0;
    for (artifact_index, artifact) in artifacts.into_iter().enumerate() {
        for traced in [false, true] {
            let image = ExecutionImage::admit(artifact.clone(), fixtures::profile()).unwrap();
            let mut a = if traced {
                Machine::new(image.clone())
            } else {
                Machine::new_untraced(image.clone())
            }
            .unwrap();
            let mut b = if traced {
                Machine::new(image)
            } else {
                Machine::new_untraced(image)
            }
            .unwrap();
            b.jit_enabled = true;
            a.start(&[]).unwrap();
            b.start(&[]).unwrap();
            for i in 0..600 {
                if i == 300 {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
                    while b.jit_statistics().pending != 0 {
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::yield_now();
                    }
                }
                let limit = [0, 1, 2, 3, 4, 64, 128][i % 7];
                let budget = a.minimum_run_budget().max(128);
                let expected = a.run_slice_with_retirement_limit(budget, 8, limit);
                let actual = b.run_slice_with_retirement_limit(budget, 8, limit);
                assert_eq!(format!("{expected:?}"), format!("{actual:?}"));
                if !traced {
                    assert_eq!(checkpoint(&a), checkpoint(&b));
                }
                assert_eq!(a.trace_digest(), b.trace_digest());
                if !traced && i % 31 == 0 {
                    let bytes = checkpoint(&b);
                    let mut reader =
                        Reader::new(&bytes, 8 * 1024 * 1024, 16 * 1024 * 1024).unwrap();
                    b.restore_checkpoint_state(&mut reader).unwrap();
                    reader.finish().unwrap();
                    assert!(
                        b.jit_enabled,
                        "restore must retain the local execution policy"
                    );
                }
            }
            if artifact_index == heap_fixture {
                assert!(
                    b.jit_statistics().hits > 0,
                    "heap loop must execute generated code"
                );
            }
            hits += b.jit_statistics().hits;
        }
    }
    assert!(hits > 0, "machine comparison must execute generated code");
}

#[path = "tests/heap.rs"]
mod heap;

#[test]
fn connected_regions_match_every_retirement_cut_fixed_budget_and_fault_pc() {
    for fault in [false, true] {
        let image = ExecutionImage::admit(
            fixtures::jit_connected_loop_artifact(fault),
            fixtures::profile(),
        )
        .unwrap();
        let owner = image
            .code()
            .jit
            .get_or_init(|| Arc::new(JitState::default()));
        for block in 0..3 {
            let plan = lower::Plan::region(&image, block).unwrap();
            let compiled = Arc::new(lower::compile(plan, Reservation::acquire().unwrap()).unwrap());
            let key = image.block(block).unwrap().code_start;
            let slot = &owner.slots[slot_index(key)];
            assert_eq!(slot.key.swap(key, Ordering::AcqRel), EMPTY);
            slot.native.set(compiled).unwrap();
        }
        for retirement in 0..=50 {
            for budget in image.minimum_slice_cost()..=image.minimum_slice_cost() + 20 {
                let mut a = Machine::new_untraced(image.clone()).unwrap();
                let mut b = Machine::new_untraced(image.clone()).unwrap();
                b.jit_enabled = true;
                a.start(&[]).unwrap();
                b.start(&[]).unwrap();
                for step in 0..10 {
                    let expected = a.run_slice_with_retirement_limit(budget, 8, retirement);
                    let actual = b.run_slice_with_retirement_limit(budget, 8, retirement);
                    assert_eq!(
                        format!("{expected:?}"),
                        format!("{actual:?}"),
                        "fault={fault} budget={budget} retirement={retirement} step={step}"
                    );
                    assert_eq!(
                        checkpoint(&a),
                        checkpoint(&b),
                        "fault={fault} budget={budget} retirement={retirement} step={step}"
                    );
                }
            }
        }
        assert!(statistics(image.code()).hits > 0);
    }
}

#[test]
fn capped_region_tails_match_machine_checkpoints_across_short_slices_and_restore() {
    let image = ExecutionImage::admit(
        fixtures::jit_large_region_artifact(true),
        fixtures::profile(),
    )
    .unwrap();
    let owner = image
        .code()
        .jit
        .get_or_init(|| Arc::new(JitState::default()));
    let compiled = Arc::new(
        lower::compile(
            lower::Plan::region(&image, 0).unwrap(),
            Reservation::acquire().unwrap(),
        )
        .unwrap(),
    );
    let key = image.block(0).unwrap().code_start;
    let slot = &owner.slots[slot_index(key)];
    assert_eq!(slot.key.swap(key, Ordering::AcqRel), EMPTY);
    slot.native.set(compiled).unwrap();
    for limit in [1, 20, 127, 128, 129] {
        let mut reference = Machine::new_untraced(image.clone()).unwrap();
        let mut candidate = Machine::new_untraced(image.clone()).unwrap();
        candidate.jit_enabled = true;
        reference.start(&[]).unwrap();
        candidate.start(&[]).unwrap();
        for step in 0..600 {
            let expected = reference.run_slice_with_retirement_limit(128, 8, limit);
            let actual = candidate.run_slice_with_retirement_limit(128, 8, limit);
            assert_eq!(
                format!("{expected:?}"),
                format!("{actual:?}"),
                "limit={limit} step={step}"
            );
            let bytes = checkpoint(&candidate);
            assert_eq!(checkpoint(&reference), bytes, "limit={limit} step={step}");
            if step % 31 == 0 {
                let mut reader = Reader::new(&bytes, 8 * 1024 * 1024, 16 * 1024 * 1024).unwrap();
                candidate.restore_checkpoint_state(&mut reader).unwrap();
                reader.finish().unwrap();
                candidate.jit_enabled = true;
            }
        }
    }
    assert!(statistics(image.code()).hits > 0);
}

#[test]
fn eager_regions_resume_across_tier_changes_and_never_compile_during_execution() {
    let image =
        ExecutionImage::admit(fixtures::jit_numeric_loop_artifact(), fixtures::profile()).unwrap();
    precompile(&image);
    let initial = statistics(image.code());
    assert!(initial.regions > 0);
    assert_eq!((initial.pending, initial.failures), (0, 0));
    let mut reference = Machine::new_untraced(image.clone()).unwrap();
    reference.start(&[]).unwrap();
    let mut bytes = checkpoint(&reference);
    for (i, limit) in [0, 1, 7, 8, 15, 32, 63, 128]
        .into_iter()
        .cycle()
        .take(128)
        .enumerate()
    {
        let mut reader = Reader::new(&bytes, 8 * 1024 * 1024, 16 * 1024 * 1024).unwrap();
        let mut resumed = Machine::read_checkpoint_state(image.clone(), &mut reader).unwrap();
        reader.finish().unwrap();
        assert!(!resumed.jit_enabled);
        if i % 3 != 0 {
            precompile(&image);
            resumed.jit_enabled = true;
        }
        let expected = reference.run_slice_with_retirement_limit(128, 8, limit);
        let actual = resumed.run_slice_with_retirement_limit(128, 8, limit);
        assert!(matches!(expected, Ok(Outcome::SliceExhausted)));
        assert!(matches!(actual, Ok(Outcome::SliceExhausted)));
        bytes = checkpoint(&resumed);
        assert_eq!(bytes, checkpoint(&reference), "step={i} credit={limit}");
    }
    let final_stats = statistics(image.code());
    assert!(final_stats.hits > initial.hits);
    assert_eq!(final_stats.compiled, initial.compiled);
    assert_eq!(final_stats.compile_ns, initial.compile_ns);
    assert_eq!((final_stats.pending, final_stats.failures), (0, 0));
}

#[test]
fn collision_uses_a_bounded_alternate_without_stealing_an_entry() {
    let owner = JitState::default();
    let mut keys = (0..).filter(|&key| slot_index(key) == SLOTS - 1);
    let first = keys.next().unwrap();
    let second = keys.next().unwrap();
    assert_eq!(owner.claim(first), Some(SLOTS - 1));
    assert_eq!(owner.claim(second), Some(0));
    assert_eq!(owner.claim(keys.next().unwrap()), None);
    assert_eq!(owner.claim(second), Some(0));
    assert_eq!(owner.claim(first), Some(SLOTS - 1));
}

#[test]
fn inline_leaf_and_post_call_backedge_preserve_every_cut_and_restore() {
    for divide in [false, true] {
        check_leaf_loop(divide, false);
    }
}

#[test]
fn direct_call_at_successor_entry_preserves_every_cut_and_restore() {
    for divide in [false, true] {
        check_leaf_loop(divide, true);
    }
}

fn check_leaf_loop(divide: bool, split_call: bool) {
    let cycle = 8 + u32::from(split_call);
    let call_block = if split_call { 2 } else { 1 };
    let resume = if split_call { 1 } else { 2 };
    let image = ExecutionImage::admit(
        fixtures::jit_leaf_loop_artifact(divide, split_call),
        fixtures::profile(),
    )
    .unwrap();
    let owner = image
        .code()
        .jit
        .get_or_init(|| Arc::new(JitState::default()));
    if split_call {
        assert!(lower::Plan::region_from(&image, 2, 0).is_none());
    }
    for (block, instruction) in [(1, 0), (call_block, resume)] {
        let plan = lower::Plan::region_from(&image, block, instruction);
        let native = lower::compile(plan.unwrap(), Reservation::acquire().unwrap()).unwrap();
        assert!(native.spare_bytes > 8);
        let key = image.block(block).unwrap().code_start + instruction;
        owner.slots[owner.claim(key).unwrap()]
            .native
            .set(Arc::new(native))
            .unwrap();
    }

    for limit in 0..=19 {
        for budget in image.minimum_slice_cost()..=image.minimum_slice_cost() + 13 {
            let mut a = Machine::new_untraced(image.clone()).unwrap();
            let mut b = Machine::new_untraced(image.clone()).unwrap();
            a.start(&[]).unwrap();
            b.start(&[]).unwrap();
            b.jit_enabled = true;
            for cut in [cycle + 3, limit, 1, 16, limit, 24] {
                let expected = a.run_slice_with_retirement_limit(budget, 8, cut);
                let actual = b.run_slice_with_retirement_limit(budget, 8, cut);
                assert_eq!(format!("{expected:?}"), format!("{actual:?}"));
                assert_eq!(
                    checkpoint(&a),
                    checkpoint(&b),
                    "limit={limit} budget={budget} cut={cut}"
                );
                let state = checkpoint(&b);
                let mut reader = Reader::new(&state, 8 * 1024 * 1024, 16 * 1024 * 1024).unwrap();
                b.restore_checkpoint_state(&mut reader).unwrap();
                reader.finish().unwrap();
            }
        }
    }
    // With a full quota the first call establishes stack depth. The
    // next complete loop must run in a single native invocation.
    let mut machine = Machine::new_untraced(image.clone()).unwrap();
    machine.jit_enabled = true;
    machine.start(&[]).unwrap();
    let quota = image.minimum_slice_cost() * 4;
    machine
        .run_slice_with_retirement_limit(quota, 8, cycle + 3)
        .unwrap();
    let before = statistics(image.code());
    machine
        .run_slice_with_retirement_limit(quota, 8, cycle)
        .unwrap();
    let after = statistics(image.code());
    assert_eq!(after.hits - before.hits, 1);
    assert_eq!(after.attempts - before.attempts, u64::from(cycle));

    // A cut just after the return lands at the resume PC. Run its three
    // remaining ops, then one full cycle including the call.
    machine
        .run_slice_with_retirement_limit(quota, 8, cycle - 3)
        .unwrap();
    let before = statistics(image.code());
    machine
        .run_slice_with_retirement_limit(quota, 8, cycle + 3)
        .unwrap();
    let after = statistics(image.code());
    assert_eq!(after.hits - before.hits, 1);
    assert_eq!(after.attempts - before.attempts, u64::from(cycle + 3));
}

#[test]
fn inline_nested_loop_deoptimizes_after_writes_and_on_bounds_failure() {
    let image = ExecutionImage::admit(
        fixtures::jit_nested_array_loop_artifact(),
        fixtures::profile(),
    )
    .unwrap();
    let owner = image
        .code()
        .jit
        .get_or_init(|| Arc::new(JitState::default()));
    // Isolate this region from background compilation of other entries.
    for slot in &owner.slots {
        slot.progress.store(FINISHED, Ordering::Relaxed);
    }
    let compiled = lower::compile(
        lower::Plan::region(&image, 2).unwrap(),
        Reservation::acquire().unwrap(),
    )
    .unwrap();
    assert_eq!(compiled.depth, 2);
    assert!(compiled.has_heap);
    let key = image.block(2).unwrap().code_start;
    owner.slots[owner.claim(key).unwrap()]
        .native
        .set(Arc::new(compiled))
        .unwrap();
    let mut native_fault = false;
    for limit in 0..=70 {
        for budget in [
            image.minimum_slice_cost(),
            image.minimum_slice_cost() + 4,
            64,
            1024,
        ] {
            let new = || {
                let mut vm = Machine::new_untraced(image.clone()).unwrap();
                vm.start(&[]).unwrap();
                vm
            };
            let mut reference = new();
            let mut candidate = new();
            candidate.jit_enabled = true;
            for (step, cut) in [limit, 1, 7, 23, 128, 128].into_iter().enumerate() {
                let before = statistics(image.code());
                let x = reference
                    .run_slice_with_retirement_limit(budget, 8, cut)
                    .unwrap();
                let y = candidate
                    .run_slice_with_retirement_limit(budget, 8, cut)
                    .unwrap();
                assert_eq!(x, y, "limit={limit} budget={budget} step={step}");
                let bytes = checkpoint(&candidate);
                let expected = checkpoint(&reference);
                assert!(
                    expected == bytes,
                    "checkpoint at limit={limit} budget={budget} step={step}, first mismatch {:?}",
                    expected.iter().zip(&bytes).position(|(a, b)| a != b)
                );
                if limit == 70 && budget == 1024 && step == 0 {
                    // The third pass traps in the innermost array load.
                    // Ordinary exception construction resumes on the next slice.
                    let stats = statistics(image.code());
                    assert_eq!(stats.hits - before.hits, 1);
                    assert_eq!(stats.attempts - before.attempts, 40);
                }
                if x.is_terminal() {
                    assert_eq!(x, Outcome::UncaughtException);
                    native_fault = true;
                    break;
                }
                let mut reader = Reader::new(&bytes, 8 * 1024 * 1024, 16 * 1024 * 1024).unwrap();
                let mut restored = new();
                restored.jit_enabled = step % 2 == 1;
                restored.restore_checkpoint_state(&mut reader).unwrap();
                reader.finish().unwrap();
                candidate = restored;
            }
        }
    }
    assert!(native_fault);
}

#[test]
fn guarded_dispatch_preserves_overrides_nulls_and_every_budget_cut() {
    use fixtures::DispatchProbe::*;
    for probe in [Interface, Virtual, Override] {
        let image =
            ExecutionImage::admit(fixtures::dispatch_fixture(probe), fixtures::profile()).unwrap();
        let owner = image
            .code()
            .jit
            .get_or_init(|| Arc::new(JitState::default()));
        for slot in &owner.slots {
            slot.progress.store(FINISHED, Ordering::Relaxed);
        }
        let plan = lower::Plan::region_from(&image, 2, 1).unwrap();
        let compiled = lower::compile(plan, Reservation::acquire().unwrap()).unwrap();
        assert_eq!(compiled.depth, 1);
        assert!(compiled.has_heap);
        // Null receivers are rejected by the verifier. Exercise the native
        // guard directly on a zeroed frame and verify no call has retired.
        let mut arena = backed_arena(128);
        let mut spare = backed_arena(128);
        let range = FrameReservation {
            base: 0,
            byte_len: 128,
        };
        let mut frame = arena.prepared_frame(range).unwrap();
        frame.jit_bytes().fill(0);
        let mut heap = crate::execution::heap::Heap::new(&image.storage_plan()).unwrap();
        let miss = compiled.execute_with_spare(
            &mut frame,
            HeapAccess {
                image: &image,
                heap: &mut heap,
            },
            RunState::new(1024, 1024, 1024, 0, 0),
            Some(spare.prepared_frame(range).unwrap()),
        );
        assert_eq!(
            (
                miss.site,
                miss.run.state.instruction,
                miss.run.state.attempts
            ),
            (0, 2, 1)
        );
        assert!(miss.run.failure.is_none());
        let key = image.block(2).unwrap().code_start + 1;
        owner.slots[owner.claim(key).unwrap()]
            .native
            .set(Arc::new(compiled))
            .unwrap();
        for limit in 0..=20 {
            let mut reference = Machine::new_untraced(image.clone()).unwrap();
            let mut candidate = Machine::new_untraced(image.clone()).unwrap();
            reference.use_reference_execution();
            candidate.jit_enabled = true;
            reference.start(&[]).unwrap();
            candidate.start(&[]).unwrap();
            let before = statistics(image.code());
            for cut in [limit, 1, 128, 128, 128] {
                let x = reference
                    .run_slice_with_retirement_limit(1024, 8, cut)
                    .unwrap();
                let y = candidate
                    .run_slice_with_retirement_limit(1024, 8, cut)
                    .unwrap();
                assert_eq!(x, y, "{probe:?} limit={limit}");
                assert!(
                    checkpoint(&candidate) == checkpoint(&reference),
                    "{probe:?} limit={limit}"
                );
                if x.is_terminal() {
                    assert!(matches!(x, Outcome::Halted(_)));
                    break;
                }
            }
            if limit == 20 {
                let after = statistics(image.code());
                assert_eq!(after.hits - before.hits, 1, "{probe:?}");
                assert_eq!(
                    after.attempts - before.attempts,
                    if probe == Override { 1 } else { 5 },
                    "{probe:?}"
                );
            }
        }
    }
}

#[test]
fn validation_failure_enters_cold_block_once_with_live_callee() {
    check_validation_exit(0, 0, 24);
}

#[test]
fn nested_exit_leaves_room_for_the_backedge_and_restores_the_live_callee() {
    check_validation_exit(7, 0, 64);
}

#[test]
fn shared_callee_restores_both_native_and_deferred_paths_at_every_cut() {
    check_validation_exit(2, 6, 128);
}

fn check_validation_exit(nested_calls: usize, helpers: usize, max_cut: u32) {
    let image = ExecutionImage::admit(
        fixtures::jit_validation_artifact(nested_calls, helpers),
        fixtures::profile(),
    )
    .unwrap();
    let owner = image
        .code()
        .jit
        .get_or_init(|| Arc::new(JitState::default()));
    for slot in &owner.slots {
        slot.progress.store(FINISHED, Ordering::Relaxed);
    }
    let plan = lower::Plan::region(&image, 1).unwrap();
    let compiled = lower::compile(plan, Reservation::acquire().unwrap()).unwrap();
    assert_eq!(compiled.depth, if helpers == 0 { 1 } else { 2 });
    let key = image.block(1).unwrap().code_start;
    owner.slots[owner.claim(key).unwrap()]
        .native
        .set(Arc::new(compiled))
        .unwrap();
    for budget in [image.minimum_slice_cost(), 1024] {
        for limit in 0..=max_cut {
            let mut reference = Machine::new_untraced(image.clone()).unwrap();
            let mut candidate = Machine::new_untraced(image.clone()).unwrap();
            candidate.jit_enabled = true;
            reference.start(&[]).unwrap();
            candidate.start(&[]).unwrap();
            let before = statistics(image.code());
            for step in 0..32 {
                let cut = if step == 0 { limit } else { 128 };
                let x = reference
                    .run_slice_with_retirement_limit(budget, 8, cut)
                    .unwrap();
                let y = candidate
                    .run_slice_with_retirement_limit(budget, 8, cut)
                    .unwrap();
                assert_eq!(x, y);
                let bytes = checkpoint(&candidate);
                assert!(
                    bytes == checkpoint(&reference),
                    "budget={budget} limit={limit} step={step}"
                );
                if x.is_terminal() {
                    assert_eq!(x, Outcome::UncaughtException);
                    break;
                }
                assert!(step < 31);
                let mut reader = Reader::new(&bytes, 8 * 1024 * 1024, 16 * 1024 * 1024).unwrap();
                candidate.restore_checkpoint_state(&mut reader).unwrap();
                reader.finish().unwrap();
            }
            if budget == 1024 && limit == max_cut {
                let after = statistics(image.code());
                if helpers == 0 {
                    assert_eq!(after.hits - before.hits, 1);
                    assert_eq!(after.attempts - before.attempts, 5);
                } else {
                    // One native success up to the second deferred call (21
                    // operations), then the failing validation prefix (5).
                    assert_eq!(after.hits - before.hits, 2);
                    assert_eq!(after.attempts - before.attempts, 21 + 5);
                }
            }
        }
    }
}

#[test]
fn integer_hash_and_reference_return_survive_inline_cuts_and_restore() {
    let image = ExecutionImage::admit(
        fixtures::jit_array_reference_artifact(),
        fixtures::profile(),
    )
    .unwrap();
    let owner = image
        .code()
        .jit
        .get_or_init(|| Arc::new(JitState::default()));
    for slot in &owner.slots {
        slot.progress.store(FINISHED, Ordering::Relaxed);
    }
    let compiled = lower::compile(
        lower::Plan::region(&image, 2).expect("inline reference call"),
        Reservation::acquire().unwrap(),
    )
    .unwrap();
    assert_eq!(compiled.depth, 1);
    let key = image.block(2).unwrap().code_start;
    owner.slots[owner.claim(key).unwrap()]
        .native
        .set(Arc::new(compiled))
        .unwrap();
    let new = |jit| {
        let mut vm = Machine::new_untraced(image.clone()).unwrap();
        vm.jit_enabled = jit;
        vm.start(&[]).unwrap();
        vm
    };
    for cut in 1..=140 {
        let mut a = new(false);
        let mut b = new(true);
        for (i, limit) in [cut, 1, 7, 256, 256].into_iter().enumerate() {
            let run = |m: &mut Machine| m.run_slice_with_retirement_limit(4096, 8, limit).unwrap();
            let x = run(&mut a);
            assert_eq!(x, run(&mut b));
            let bytes = checkpoint(&b);
            assert!(bytes == checkpoint(&a), "cut={cut}, step={i}");
            if x.is_terminal() {
                assert_eq!(x, Outcome::UncaughtException);
                break;
            }
            let mut reader = Reader::new(&bytes, 8 * 1024 * 1024, 16 * 1024 * 1024).unwrap();
            b = new(i % 2 == 0);
            b.restore_checkpoint_state(&mut reader).unwrap();
            reader.finish().unwrap();
        }
    }
    assert!(statistics(image.code()).hits > 0);
}

#[test]
fn batched_loops_restore_at_every_retirement_and_credit_cut() {
    for artifact in [
        fixtures::jit_counted_loop_artifact(false, 98),
        fixtures::jit_float_loop_artifact(),
        fixtures::jit_packed_loop_artifact(3, 5, 19, false),
        fixtures::jit_packed_loop_artifact(4, 2, 16, false),
    ] {
        check_batched_restoration(
            ExecutionImage::admit(artifact, fixtures::profile()).unwrap(),
            0..3,
        );
    }
    for (array, weighted) in [(false, false), (true, false), (true, true)] {
        let artifact = fixtures::jit_integer_reduction_artifact(array, weighted);
        check_batched_restoration(
            ExecutionImage::admit(artifact, fixtures::profile()).unwrap(),
            2..4,
        );
    }
}

#[test]
fn memory_groups_restore_at_every_cut_including_the_first_invalid_store_iteration() {
    for limit in [None, Some(9), Some(20)] {
        let artifact = fixtures::jit_array_update_artifact(limit);
        check_batched_restoration(
            ExecutionImage::admit(artifact, fixtures::profile()).unwrap(),
            2..4,
        );
    }
}

#[test]
fn conditional_updates_restore_at_every_cut_and_fault() {
    for limit in [None, Some(9), Some(20)] {
        let artifact = fixtures::jit_conditional_update_artifact(limit);
        check_batched_restoration(
            ExecutionImage::admit(artifact, fixtures::profile()).unwrap(),
            2..4,
        );
    }
}

#[test]
fn invariant_reduction_limits_preserve_short_tails_and_oversize_faults() {
    for limit in [i32::MIN, 0, 7, 9, 16, 17, 19, 20, i32::MAX] {
        let artifact = fixtures::jit_bounded_reduction_artifact(true, limit == 16, Some(limit));
        check_batched_restoration(
            ExecutionImage::admit(artifact, fixtures::profile()).unwrap(),
            2..4,
        );
    }
}

#[test]
fn checked_index_resumes_inside_nested_calls_and_across_cached_reads() {
    for diamond in [false, true] {
        check_batched_restoration(
            ExecutionImage::admit(
                fixtures::jit_checked_index_artifact(diamond),
                fixtures::profile(),
            )
            .unwrap(),
            2..3,
        );
    }
}

fn check_batched_restoration(image: ExecutionImage, entries: std::ops::Range<usize>) {
    let owner = image
        .code()
        .jit
        .get_or_init(|| Arc::new(JitState::default()));
    for slot in &owner.slots {
        slot.progress.store(FINISHED, Ordering::Relaxed);
    }
    for id in entries {
        let plan = lower::Plan::region(&image, id).unwrap();
        let compiled = lower::compile(plan, Reservation::acquire().unwrap()).unwrap();
        let key = image.block(id).unwrap().code_start;
        owner.slots[owner.claim(key).unwrap()]
            .native
            .set(Arc::new(compiled))
            .unwrap();
    }
    let fresh = |jit| {
        let mut vm = Machine::new_untraced(image.clone()).unwrap();
        vm.jit_enabled = jit;
        vm.start(&[]).unwrap();
        vm
    };
    // Sweep each limit independently. Restart at a different tier, then
    // finish in native code to catch double payment of the interrupted block.
    for cut in 0..=500 {
        for (limit, credit) in [(cut, 4096), (4096, cut + image.minimum_slice_cost())] {
            let mut reference = fresh(false);
            let mut candidate = fresh(true);
            let mut finished = false;
            for (step, (limit, credit)) in [(limit, credit), (3, 4096), (4096, 4096), (4096, 4096)]
                .into_iter()
                .enumerate()
            {
                let run = |vm: &mut Machine| {
                    vm.run_slice_with_retirement_limit(credit, 8, limit)
                        .unwrap()
                };
                let expected = run(&mut reference);
                assert_eq!(expected, run(&mut candidate));
                let bytes = checkpoint(&candidate);
                assert!(
                    checkpoint(&reference) == bytes,
                    "cut={cut} limit={limit} credit={credit} step={step}"
                );
                if expected.is_terminal() {
                    finished = true;
                    break;
                }
                let mut reader = Reader::new(&bytes, 8 * 1024 * 1024, 16 * 1024 * 1024).unwrap();
                candidate = fresh(step != 0);
                candidate.restore_checkpoint_state(&mut reader).unwrap();
                reader.finish().unwrap();
            }
            assert!(finished, "cut {cut}, limit {limit}, credit {credit}");
        }
    }
    assert!(statistics(image.code()).hits > 0);
}

#[test]
fn two_calls_in_one_block_restore_writes_and_exit_before_allocation() {
    let image = ExecutionImage::admit(
        fixtures::jit_store_then_allocate_artifact(),
        fixtures::profile(),
    )
    .unwrap();
    check_batched_restoration(image, 2..3);
}

#[test]
fn nested_dispatch_at_entry_preserves_paid_callers_and_override_fallback() {
    use fixtures::DispatchProbe::*;
    for probe in [Interface, Virtual, Override, Third] {
        for (wrappers, split) in [
            (0, true),
            (1, true),
            (2, true),
            (4, true),
            (1, false),
            (4, false),
        ] {
            let image = ExecutionImage::admit(
                fixtures::dispatch_chain(probe, wrappers, split),
                fixtures::profile(),
            )
            .unwrap();
            let owner = image
                .code()
                .jit
                .get_or_init(|| Arc::new(JitState::default()));
            for slot in &owner.slots {
                slot.progress.store(FINISHED, Ordering::Relaxed);
            }
            // Keep the short override case cold to force a miss. For the deep
            // case learn the real subclass before building the native region.
            let trained = wrappers == 4 && probe == Override;
            if trained {
                let mut warm = Machine::new_untraced(image.clone()).unwrap();
                warm.jit_enabled = true;
                warm.start(&[]).unwrap();
                assert!(matches!(
                    warm.run_slice_with_retirement_limit(1024, 8, 128).unwrap(),
                    Outcome::Halted(_)
                ));
                let pc = image.block(6 + usize::from(split)).unwrap().code_start;
                assert_eq!(owner.receiver_hints(pc), [Some(6), None, None]);
            }
            // Force the actual subclass into the second arm, both at an
            // unpaid successor and in a materialized or scalar wrapper.
            let mixed =
                probe == Override && (wrappers == 0 || wrappers == 2 || (wrappers == 1 && !split));
            let miss = probe == Third && wrappers == 1 && split;
            if mixed || probe == Third {
                let block = if wrappers == 0 {
                    3
                } else {
                    6 + usize::from(split)
                };
                let pc = image.block(block).unwrap().code_start;
                owner.observe_receiver(pc, 5);
                owner.observe_receiver(pc, 6);
                if probe == Third && !miss {
                    owner.observe_receiver(pc, 9);
                }
            }
            let plan = lower::Plan::region_from(&image, 2, 1).expect("inline nested dispatch");
            let compiled = lower::compile(plan, Reservation::acquire().unwrap()).unwrap();
            assert_eq!(compiled.depth, wrappers as usize + 1);
            let key = image.block(2).unwrap().code_start + 1;
            owner.slots[owner.claim(key).unwrap()]
                .native
                .set(Arc::new(compiled))
                .unwrap();
            for limit in 0..=32 {
                for budget in [
                    image.minimum_slice_cost(),
                    image.minimum_slice_cost() + 4,
                    1024,
                ] {
                    let mut a = Machine::new_untraced(image.clone()).unwrap();
                    let mut b = Machine::new_untraced(image.clone()).unwrap();
                    a.use_reference_execution();
                    b.jit_enabled = true;
                    a.start(&[]).unwrap();
                    b.start(&[]).unwrap();
                    let before = statistics(image.code());
                    let mut done = false;
                    for (quota, cut) in [(budget, limit), (1024, 1), (1024, 128), (1024, 128)] {
                        let x = a.run_slice_with_retirement_limit(quota, 8, cut).unwrap();
                        let y = b.run_slice_with_retirement_limit(quota, 8, cut).unwrap();
                        assert_eq!(x, y);
                        let bytes = checkpoint(&b);
                        assert!(
                            checkpoint(&a) == bytes,
                            "{probe:?} {wrappers} {limit} {budget}"
                        );
                        if x.is_terminal() {
                            assert!(matches!(x, Outcome::Halted(_)));
                            done = true;
                            break;
                        }
                        let mut reader =
                            Reader::new(&bytes, 8 * 1024 * 1024, 16 * 1024 * 1024).unwrap();
                        b.restore_checkpoint_state(&mut reader).unwrap();
                        reader.finish().unwrap();
                    }
                    assert!(done);
                    if limit == 32 && budget == 1024 {
                        let after = statistics(image.code());
                        assert_eq!(after.hits - before.hits, 1);
                        if !miss && (probe != Override || trained || mixed) {
                            assert_eq!(
                                after.attempts - before.attempts,
                                5 + u64::from(split)
                                    + 2 * u64::from(wrappers)
                                    + u64::from(wrappers == 2)
                                    + u64::from(probe == Third)
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn receiver_profile_bounds_distinct_types_and_never_aliases_collisions() {
    let owner = JitState::default();
    let other = 2 + owner.receivers.len();
    owner.observe_receiver(2, 0);
    owner.observe_receiver(2, 0);
    owner.observe_receiver(other, 7);
    assert_eq!(owner.receiver_hints(2), [Some(0), None, None]);
    assert_eq!(owner.receiver_hints(other), [None; 3]);
    owner.observe_receiver(2, 9);
    owner.observe_receiver(2, 0);
    owner.observe_receiver(2, 9);
    owner.observe_receiver(2, 4);
    owner.observe_receiver(2, 13);
    assert_eq!(owner.receiver_hints(2), [Some(0), Some(9), Some(4)]);
}

#[test]
fn shared_receiver_profile_keeps_three_distinct_concurrent_samples() {
    let owner = JitState::default();
    let start = std::sync::Barrier::new(6);
    std::thread::scope(|scope| {
        for ty in [0, 0, 7, 7, 31, 31] {
            let (owner, start) = (&owner, &start);
            scope.spawn(move || {
                start.wait();
                for _ in 0..64 {
                    owner.observe_receiver(17, ty);
                }
            });
        }
    });
    let mut hints = owner.receiver_hints(17);
    hints.sort_unstable();
    assert_eq!(hints, [Some(0), Some(7), Some(31)]);
}

#[test]
fn conditional_callee_preserves_every_cut_through_joins_and_early_returns() {
    for seed in [-4, 0, 9] {
        for early in [false, true] {
            let image = ExecutionImage::admit(
                fixtures::jit_conditional_callee(seed, early, false),
                fixtures::profile(),
            )
            .unwrap();
            check_batched_restoration(image, 1..2);
        }
    }
}

#[test]
fn cast_diversity_keeps_repeated_receivers_and_colliding_types_separate() {
    let jit = JitState::default();
    let other = jit.cast_sets.len() as u32;
    for n in 1..=128 {
        jit.observe_cast(0, 32);
        jit.observe_cast(other, n * 24);
    }
    assert!(!jit.diverse_cast(0));
    assert!(!jit.diverse_cast(other));
    for n in 1..=128 {
        jit.observe_cast(0, n * 24);
    }
    assert!(jit.diverse_cast(0));
    assert!(!jit.diverse_cast(other));
}
