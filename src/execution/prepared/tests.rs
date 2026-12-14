use super::*;
use crate::artifact::Instruction;
use crate::execution::{
    checkpoint::{Reader, Writer},
    fixtures,
    frame::{FrameArena, FrameReservation},
    image::ExecutionImage,
    machine::Machine,
    value::EntryArgument,
};

#[test]
fn repeated_field_descriptors_share_an_identity() {
    let image = ExecutionImage::admit(
        fixtures::primitive_field_roundtrip_cases().remove(0),
        fixtures::profile(),
    )
    .unwrap();
    assert_eq!(image.code().fields.len(), 1);
}

#[test]
fn operation_lookup_checks_logical_end_before_cache_line_padding() {
    let mut code = PreparedCode {
        #[cfg(feature = "baseline-jit")]
        jit: std::sync::OnceLock::new(),
        lines: vec![
            Line([Operation::default(); 4]),
            Line([Operation::default(); 4]),
        ]
        .into_boxed_slice(),
        len: 5,
        cold: Box::new([]),
        copies: Box::new([]),
        fields: Box::new([]),
        arguments: Box::new([]),
        reference: Box::new([]),
    };
    for index in 0..code.len {
        code.lines[index / 4].0[index % 4] = Operation {
            opcode: (ARRAY_LOAD + 7) | NON_NULL,
            dst: index as u32 * 4,
            lhs: 0x1234_5678,
            rhs: u32::MAX,
        };
    }
    for index in 0..code.len {
        let operation = code.operation(index).unwrap();
        assert_eq!(operation.opcode, (ARRAY_LOAD + 7) | NON_NULL);
        assert_eq!(operation.dst, index as u32 * 4);
        assert_eq!(operation.lhs, 0x1234_5678);
        assert_eq!(operation.rhs, u32::MAX);
    }
    for index in [5, 6, 7, 8, usize::MAX] {
        assert!(code.operation(index).is_none());
    }
}

fn state(machine: &Machine) -> Vec<u8> {
    let mut writer = Writer::new(8 * 1024 * 1024);
    machine.write_checkpoint_state(&mut writer).unwrap();
    writer.finish()
}

fn compare(artifact: crate::VerifiedArtifact, args: &[EntryArgument], steps: usize) {
    let mut profile = fixtures::profile();
    profile.heap_bytes = 16 * 1024;
    let image = ExecutionImage::admit(artifact, profile).unwrap();
    let mut reference = Machine::new_untraced(image.clone()).unwrap();
    let mut prepared = Machine::new_untraced(image).unwrap();
    reference.start(args).unwrap();
    prepared.start(args).unwrap();
    for step in 0..steps {
        reference.use_reference_execution();
        let limit = [0, 1, 2, 1, 3, 64][step % 6];
        let budget = reference.minimum_run_budget().max(128);
        let expected = reference.run_slice_with_retirement_limit(budget, 8, limit);
        let actual = prepared.run_slice_with_retirement_limit(budget, 8, limit);
        assert_eq!(
            format!("{expected:?}"),
            format!("{actual:?}"),
            "step {step}"
        );
        assert_eq!(state(&reference), state(&prepared), "step {step}");
        let encoded = state(&prepared);
        let mut reader = Reader::new(&encoded, 8 * 1024 * 1024, 16 * 1024 * 1024).unwrap();
        prepared.restore_checkpoint_state(&mut reader).unwrap();
        reader.finish().unwrap();
    }
}

#[test]
fn default_executor_matches_reference_at_instruction_and_checkpoint_boundaries() {
    for case in fixtures::scalar_cases() {
        compare(case.artifact, &case.args, 20);
    }
    for workload in fixtures::performance_workloads() {
        compare(workload.artifact, &[], 50);
    }
    for artifact in [
        fixtures::nested_call_artifact(),
        fixtures::nested_fault_artifact(),
        fixtures::task_spawn_join_artifact(),
        fixtures::channel_handoff_artifact(),
        fixtures::exception_artifact(true, true, false),
    ] {
        compare(artifact, &[], 100);
    }
}

#[test]
fn prepared_calls_preserve_dispatch_stack_initialization_and_suspension_boundaries() {
    for artifact in [
        fixtures::dynamic_dispatch_artifact(),
        fixtures::suspend_value_call_artifact(),
        fixtures::recursive_artifact(3),
        fixtures::recursive_suspend_artifact(3),
        fixtures::lazy_type_initializer_artifact(),
        fixtures::actively_used_failing_type_initializer_artifact(),
        fixtures::inline_value_artifact(0),
        fixtures::inline_reference_root_artifact(),
        fixtures::inline_task_argument_artifact(),
    ] {
        compare(artifact, &[], 150);
    }
}

#[test]
fn argument_transfers_validate_canonical_values_and_frame_bounds() {
    let mut arena = backed_arena(128);
    let source = FrameReservation {
        base: 0,
        byte_len: 16,
    };
    let destination = FrameReservation {
        base: 32,
        byte_len: 16,
    };
    for (kind, valid, invalid) in [(5, 1_u32, 2_u32), (6, 65535, 65536)] {
        let transfer = ArgumentTransfer {
            src: 4,
            dst: 8,
            kind,
            width: 4,
        };
        arena
            .write_prepared(source, 4, valid.to_le_bytes())
            .unwrap();
        arena.validate_argument(source, transfer).unwrap();
        arena
            .transfer_argument(source, destination, transfer)
            .unwrap();
        assert_eq!(
            arena.read_prepared::<4>(destination, 8).unwrap(),
            valid.to_le_bytes()
        );
        arena
            .write_prepared(source, 4, invalid.to_le_bytes())
            .unwrap();
        assert_eq!(
            arena.validate_argument(source, transfer),
            Err(VmFault::InvalidValueType)
        );
    }
    let transfer = ArgumentTransfer {
        src: 12,
        dst: 12,
        kind: 2,
        width: 8,
    };
    assert_eq!(
        arena.validate_argument(source, transfer),
        Err(VmFault::InvalidStoragePlan)
    );
    assert_eq!(
        arena.transfer_argument(source, destination, transfer),
        Err(VmFault::InvalidStoragePlan)
    );
}

#[test]
fn inline_argument_spans_preserve_bytes_initialization_and_reservation_bounds() {
    let mut arena = backed_arena(128);
    let source = FrameReservation {
        base: 0,
        byte_len: 32,
    };
    let destination = FrameReservation {
        base: 64,
        byte_len: 32,
    };
    let transfer = ArgumentTransfer {
        src: 4,
        dst: 8,
        kind: 8,
        width: 24,
    };
    assert_eq!(
        arena.transfer_argument(source, destination, transfer),
        Err(VmFault::InvalidStoragePlan)
    );
    let bits: [u8; 24] = core::array::from_fn(|index| (index * 7) as u8);
    arena.write_prepared(source, 4, bits).unwrap();
    arena
        .transfer_argument(source, destination, transfer)
        .unwrap();
    assert_eq!(arena.read_prepared::<24>(destination, 8).unwrap(), bits);
    let short = FrameReservation {
        byte_len: 24,
        ..destination
    };
    assert_eq!(
        arena.transfer_argument(source, short, transfer),
        Err(VmFault::InvalidStoragePlan)
    );
}

#[test]
fn wide_inline_arguments_transfer_without_an_encoding_size_limit() {
    use crate::execution::{
        frame::{ComponentLayout, FrameLayout, ValueLayout},
        image::ResolvedValueType,
        FunctionKey, TypeKey,
    };
    let function = |index| {
        let layout = FrameLayout {
            byte_len: 320,
            alignment: 8,
            values: vec![ValueLayout {
                components: (0..40)
                    .map(|index| ComponentLayout {
                        offset: index * 8,
                        atom: PhysicalAtom::F64,
                    })
                    .collect(),
            }]
            .into_boxed_slice(),
        };
        ResolvedFunction {
            key: FunctionKey {
                module: 0,
                function: index,
            },
            register_count: 1,
            parameter_count: 1,
            registers: vec![ResolvedValueType {
                kind: 8,
                nullable: false,
                nominal: Some(TypeKey { module: 0, ty: 0 }),
            }]
            .into_boxed_slice(),
            register_accesses: vec![layout.value_access(8, 0)].into_boxed_slice(),
            frame_layout: layout,
            safepoints: Box::new([]),
            result: ResolvedValueType {
                kind: 0,
                nullable: false,
                nominal: None,
            },
            first_block: 0,
            block_count: 1,
            static_owner: None,
            handlers: Box::new([]),
        }
    };
    let functions = [function(0), function(1)];
    let mut builder = CodeBuilder::default();
    builder
        .push_block(
            vec![ResolvedInstruction::CallDirect {
                dst: u16::MAX,
                target: 1,
                args: vec![0].into_boxed_slice(),
            }],
            &functions[0],
            &functions,
            &[],
            |_, _| None,
            &[],
        )
        .unwrap();
    let code = builder.finish().unwrap();
    let mut arena = backed_arena(1024);
    let source = FrameReservation {
        base: 0,
        byte_len: 320,
    };
    let destination = FrameReservation {
        base: 512,
        byte_len: 320,
    };
    let bits: [u8; 320] = core::array::from_fn(|index| (index % 251) as u8);
    arena.write_prepared(source, 0, bits).unwrap();
    for transfer in &code.arguments {
        arena.validate_argument(source, *transfer).unwrap();
        arena
            .transfer_argument(source, destination, *transfer)
            .unwrap();
    }
    assert_eq!(arena.read_prepared::<320>(destination, 0).unwrap(), bits);
}

#[test]
fn prepared_scalar_frame_bounds_remain_checked() {
    let mut arena = backed_arena(64);
    let frame = FrameReservation {
        base: 16,
        byte_len: 16,
    };
    for offset in [16, u32::MAX] {
        assert!(arena.read_prepared::<4>(frame, offset).is_err());
        assert!(arena.write_prepared(frame, offset, [0; 4]).is_err());
    }
    assert!(arena
        .read_prepared::<8>(
            FrameReservation {
                base: 60,
                byte_len: 16
            },
            0
        )
        .is_err());
}

#[test]
fn prepared_heap_operations_match_reference_results_traps_and_checkpoints() {
    for artifact in fixtures::primitive_field_roundtrip_cases() {
        compare(artifact, &[], 60);
    }
    for (storage, value, expected) in [(1, 255, -1), (2, 65535, -1), (3, -1, 255), (4, -1, 65535)] {
        compare(
            fixtures::packed_array_roundtrip_artifact(storage, value, expected),
            &[],
            60,
        );
    }
    for (artifact, _) in fixtures::primitive_array_roundtrip_cases() {
        compare(artifact, &[], 60);
    }
    for set in [false, true] {
        compare(
            fixtures::static_roundtrip_artifact(),
            &[
                EntryArgument::unowned(RuntimeValue::Bool(set)),
                EntryArgument::unowned(RuntimeValue::I32(42)),
            ],
            100,
        );
    }
    for index in [-1, 0, 1, i32::MAX] {
        let args = [EntryArgument::unowned(RuntimeValue::I32(index))];
        compare(fixtures::array_bounds_artifact(), &args, 60);
        compare(fixtures::failed_array_store_artifact(), &args, 60);
    }
    for artifact in [
        fixtures::field_roundtrip_artifact(),
        fixtures::reference_field_roundtrip_artifact(),
        fixtures::reference_array_roundtrip_artifact(),
        fixtures::nonnull_zero_field_artifact(),
        fixtures::lazy_type_initializer_artifact(),
        fixtures::actively_used_failing_type_initializer_artifact(),
    ] {
        compare(artifact, &[], 100);
    }
}

#[test]
fn prepared_inline_values_preserve_components_references_calls_and_tasks() {
    for artifact in [
        fixtures::inline_value_artifact(0),
        fixtures::inline_value_artifact(1),
        fixtures::inline_reference_root_artifact(),
        fixtures::inline_task_argument_artifact(),
    ] {
        compare(artifact, &[], 100);
    }
}

pub(in crate::execution) fn binary(group: u32, form: u8) -> Instruction {
    match group {
        0 => Instruction::Add {
            form,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        1 => Instruction::Sub {
            form,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        2 => Instruction::Mul {
            form,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        3 => Instruction::Div {
            form,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        4 => Instruction::Rem {
            form,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        7 => Instruction::Equal {
            form,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        8 => Instruction::NotEqual {
            form,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        9 => Instruction::Less {
            form,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        10 => Instruction::LessEqual {
            form,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        11 => Instruction::Greater {
            form,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        12 => Instruction::GreaterEqual {
            form,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        _ => unreachable!(),
    }
}

pub(in crate::execution) fn values(kind: u8) -> Vec<RuntimeValue> {
    match kind {
        1 => [0, 1, -1, i32::MIN, i32::MAX]
            .into_iter()
            .map(RuntimeValue::I32)
            .collect(),
        2 => [0, 1, -1, i64::MIN, i64::MAX]
            .into_iter()
            .map(RuntimeValue::I64)
            .collect(),
        3 => [
            0,
            0x8000_0000,
            0x3fc0_0000,
            0x7f80_0000,
            0xff80_0000,
            0x7fc0_1234,
        ]
        .into_iter()
        .map(RuntimeValue::F32)
        .collect(),
        4 => [
            0,
            0x8000_0000_0000_0000,
            0x3ff8_0000_0000_0000,
            0x7ff0_0000_0000_0000,
            0xfff0_0000_0000_0000,
            0x7ff8_0000_0000_1234,
        ]
        .into_iter()
        .map(RuntimeValue::F64)
        .collect(),
        _ => unreachable!(),
    }
}

#[test]
fn integer_conversions_keep_signedness_and_checkpoint_boundaries() {
    for form in 0..=3 {
        for (kinds, input, opcode) in [
            (
                [1, 2],
                RuntimeValue::I32(i32::MIN),
                if form & 1 == 0 {
                    I32_TO_I64
                } else {
                    U32_TO_I64
                },
            ),
            ([2, 1], RuntimeValue::I64(0x1234_5678_89ab_cdef), I64_TO_I32),
        ] {
            let artifact = fixtures::unsigned_operation_artifact(
                &kinds,
                1,
                Instruction::Convert {
                    form,
                    dst: 1,
                    src: 0,
                },
            );
            let image = ExecutionImage::admit(artifact.clone(), fixtures::profile()).unwrap();
            assert_eq!(image.operation(0, 0).unwrap().opcode, opcode);
            compare(artifact, &[EntryArgument::unowned(input)], 6);
        }
    }
}

#[test]
fn default_numeric_operations_match_reference_on_integer_and_float_edges() {
    for form in [1, 2, 3, 4, 8, 9] {
        let kind = if form >= 8 { form - 7 } else { form };
        for group in (0..5).chain(7..13) {
            let artifact = fixtures::unsigned_operation_artifact(
                &[kind, kind, if group >= 7 { 5 } else { kind }],
                2,
                binary(group, form),
            );
            let mut profile = fixtures::profile();
            profile.heap_bytes = 16 * 1024;
            let image = ExecutionImage::admit(artifact, profile).unwrap();
            for lhs in values(kind) {
                for rhs in values(kind) {
                    let args = [EntryArgument::unowned(lhs), EntryArgument::unowned(rhs)];
                    let mut reference = Machine::new_untraced(image.clone()).unwrap();
                    let mut prepared = Machine::new_untraced(image.clone()).unwrap();
                    reference.use_reference_execution();
                    reference.start(&args).unwrap();
                    prepared.start(&args).unwrap();
                    assert_eq!(
                        reference.run_slice(128, 8).unwrap(),
                        prepared.run_slice(128, 8).unwrap(),
                        "form={form} group={group} lhs={lhs:?} rhs={rhs:?}"
                    );
                    assert_eq!(
                        reference.consumed_fixed_cost(),
                        prepared.consumed_fixed_cost()
                    );
                    assert_eq!(
                        reference.executed_instructions(),
                        prepared.executed_instructions()
                    );
                    assert_eq!(
                        reference.retired_instructions(),
                        prepared.retired_instructions()
                    );
                }
            }
        }
    }
}

pub(in crate::execution) fn backed_arena(capacity: u32) -> FrameArena {
    let mut arena = FrameArena::new(capacity).unwrap();
    arena
        .push(&crate::execution::frame::FrameLayout {
            byte_len: capacity,
            alignment: 8,
            values: Box::new([]),
        })
        .unwrap();
    arena
}

pub(in crate::execution) fn simple_code(operations: &[Operation]) -> PreparedCode {
    let mut lines = Vec::new();
    for chunk in operations.chunks(4) {
        let mut line = [Operation::default(); 4];
        line[..chunk.len()].copy_from_slice(chunk);
        lines.push(Line(line));
    }
    PreparedCode {
        #[cfg(feature = "baseline-jit")]
        jit: std::sync::OnceLock::new(),
        lines: lines.into_boxed_slice(),
        len: operations.len(),
        cold: Box::new([]),
        copies: Box::new([]),
        fields: Box::new([]),
        arguments: Box::new([]),
        reference: Box::new([]),
    }
}

#[test]
fn simple_runs_stop_at_every_limit_and_resume_before_control_or_lifecycle() {
    let code = simple_code(&[
        Operation {
            opcode: IMMEDIATE32,
            dst: 0,
            lhs: 17,
            rhs: 0,
        },
        Operation {
            opcode: COPY32,
            dst: 4,
            lhs: 0,
            rhs: 0,
        },
        Operation {
            opcode: 1,
            dst: 4,
            lhs: 0,
            rhs: 4,
        },
        Operation {
            opcode: JUMP,
            dst: 9,
            lhs: 0,
            rhs: 0,
        },
        Operation::default(),
    ]);
    let reservation = FrameReservation {
        base: 0,
        byte_len: 8,
    };
    for limit in 0..=5 {
        let mut arena = backed_arena(16);
        let mut window = arena.prepared_frame(reservation).unwrap();
        let first = execute_run(
            &code,
            &mut window,
            0,
            0,
            5,
            RunBudget {
                limit,
                headroom: u64::MAX,
            },
            |_, _| unreachable!(),
        );
        assert_eq!(first.attempts, limit.min(4));
        assert_eq!(first.instruction, limit.min(3) as usize);
        if limit >= 4 {
            assert!(matches!(first.end, RunEnd::Branch(9)));
        } else {
            assert!(matches!(first.end, RunEnd::Boundary));
            let second = execute_run(
                &code,
                &mut window,
                0,
                first.instruction,
                5,
                RunBudget {
                    limit: 5,
                    headroom: u64::MAX,
                },
                |_, _| unreachable!(),
            );
            assert_eq!(first.attempts + second.attempts, 4);
            assert!(matches!(second.end, RunEnd::Branch(9)));
        }
        assert_eq!(window.read::<4>(4).unwrap(), 34_u32.to_le_bytes());
        let cold = execute_run(
            &code,
            &mut window,
            0,
            4,
            5,
            RunBudget {
                limit: 5,
                headroom: u64::MAX,
            },
            |_, _| unreachable!(),
        );
        assert_eq!((cold.instruction, cold.attempts), (4, 0));
        assert!(matches!(cold.end, RunEnd::Boundary));
    }
}

#[test]
fn simple_runs_keep_faulting_pc_and_attempts_without_executing_later_writes() {
    let code = simple_code(&[
        Operation {
            opcode: IMMEDIATE32,
            dst: 0,
            lhs: 42,
            rhs: 0,
        },
        Operation {
            opcode: 13,
            dst: 0,
            lhs: 0,
            rhs: 4,
        },
        Operation {
            opcode: IMMEDIATE32,
            dst: 0,
            lhs: 99,
            rhs: 0,
        },
    ]);
    let mut arena = backed_arena(16);
    let mut window = arena
        .prepared_frame(FrameReservation {
            base: 0,
            byte_len: 8,
        })
        .unwrap();
    let run = execute_run(
        &code,
        &mut window,
        0,
        0,
        3,
        RunBudget {
            limit: 10,
            headroom: u64::MAX,
        },
        |_, _| unreachable!(),
    );
    assert_eq!((run.instruction, run.attempts), (1, 2));
    assert!(matches!(
        run.end,
        RunEnd::Failure(InstructionFailure::Trap(
            crate::execution::error::GuestTrap::DivisionByZero
        ))
    ));
    assert_eq!(window.read::<4>(0).unwrap(), 42_u32.to_le_bytes());
    let run = execute_run(
        &code,
        &mut window,
        0,
        0,
        3,
        RunBudget {
            limit: 10,
            headroom: 1,
        },
        |_, _| unreachable!(),
    );
    assert_eq!((run.instruction, run.attempts), (1, 1));
    assert!(matches!(
        run.end,
        RunEnd::Failure(InstructionFailure::Fault(VmFault::AccountingOverflow))
    ));
}

#[test]
fn heap_runs_publish_attempts_and_fault_pc_and_keep_prior_effects_at_each_limit() {
    let code = simple_code(&[
        Operation {
            opcode: IMMEDIATE32,
            dst: 0,
            lhs: 42,
            rhs: 0,
        },
        Operation {
            opcode: FIELD_SET + 1,
            dst: 0,
            lhs: 0,
            rhs: 0,
        },
        Operation {
            opcode: ARRAY_LOAD + 1,
            dst: 0,
            lhs: 0,
            rhs: 0,
        },
        Operation {
            opcode: IMMEDIATE32,
            dst: 0,
            lhs: 99,
            rhs: 0,
        },
    ]);
    for limit in 0..=4 {
        for headroom in 0..=4 {
            let mut arena = backed_arena(8);
            let mut frame = arena
                .prepared_frame(FrameReservation {
                    base: 0,
                    byte_len: 4,
                })
                .unwrap();
            let mut stored = None;
            let run = execute_run(
                &code,
                &mut frame,
                0,
                0,
                4,
                RunBudget { limit, headroom },
                |op, frame| {
                    if op.opcode == FIELD_SET + 1 {
                        stored = Some(u32::from_le_bytes(frame.read(0).unwrap()));
                        Ok(())
                    } else {
                        Err(InstructionFailure::Trap(
                            crate::execution::error::GuestTrap::NullReference,
                        ))
                    }
                },
            );
            let attempts = limit.min(headroom).min(3);
            assert_eq!(run.attempts, attempts, "limit={limit}, headroom={headroom}");
            assert_eq!(run.instruction, attempts.min(2) as usize);
            assert_eq!(stored, (attempts >= 2).then_some(42));
            if limit <= headroom && limit <= 2 {
                assert!(matches!(run.end, RunEnd::Boundary));
            } else if headroom < limit && headroom <= 2 {
                assert!(matches!(
                    run.end,
                    RunEnd::Failure(InstructionFailure::Fault(VmFault::AccountingOverflow))
                ));
            } else {
                assert!(matches!(
                    run.end,
                    RunEnd::Failure(InstructionFailure::Trap(
                        crate::execution::error::GuestTrap::NullReference
                    ))
                ));
            }
            if attempts != 0 {
                assert_eq!(frame.read::<4>(0).unwrap(), 42u32.to_le_bytes());
            }
        }
    }
}
