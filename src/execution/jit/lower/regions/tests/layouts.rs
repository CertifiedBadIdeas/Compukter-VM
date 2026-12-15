/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
use super::super::super::HEAP_CALLS;
use super::*;
use crate::execution::{heap::AllocationRequest, prepared::tests::simple_code, value::Ref32};

fn op(opcode: u32, dst: u32, lhs: u32, rhs: u32) -> Operation {
    Operation {
        opcode,
        dst,
        lhs,
        rhs,
    }
}

fn allocate(heap: &mut Heap, type_id: u32) -> Ref32 {
    let reserved = heap
        .reserve(AllocationRequest {
            type_id,
            block_bytes: 64,
        })
        .unwrap()
        .unwrap();
    heap.commit(reserved).unwrap()
}

fn fields(image: &ExecutionImage, ops: &[Operation]) -> CompiledRun {
    let mut plan = Plan::prefix(&simple_code(ops), 0, ops.len()).unwrap();
    plan.region.push(RegionBlock {
        id: 0,
        first_instruction: 0,
        start: 0,
        end: ops.len(),
        cost: 1,
    });
    plan.note_layouts(image);
    assert_eq!(plan.layouts.len(), 2);
    compile(plan, Reservation::acquire().unwrap()).unwrap()
}

#[test]
fn shared_layout_reloads_aliases_and_checks_each_receiver() {
    let image =
        ExecutionImage::admit(fixtures::two_fields_artifact(false), fixtures::profile()).unwrap();
    let ty = image.type_id(image.code().fields[0].owner).unwrap();
    let ops = [
        op(FIELD_SET + 1, 16, 0, 1),
        op(FIELD_GET + 1, 20, 4, 0),
        op(FIELD_SET + 1, 24, 4, 0),
        op(FIELD_GET + 1, 28, 0, 0),
        op(FIELD_GET + 1, 32, 8, 1),
        op(FIELD_GET + 1, 36, 12, 0),
        op(JUMP, 1, 0, 0),
    ];
    let compiled = fields(&image, &ops);
    let mut heap = Heap::new(&image.storage_plan()).unwrap();
    let a = allocate(&mut heap, ty + 1);
    let b = allocate(&mut heap, ty);
    heap.write_payload(a, 0, &7u32.to_le_bytes()).unwrap();
    heap.write_payload(b, 4, &99u32.to_le_bytes()).unwrap();
    let mut arena = backed_arena(40);
    let mut frame = arena
        .prepared_frame(FrameReservation {
            base: 0,
            byte_len: 40,
        })
        .unwrap();
    frame.jit_bytes().fill(0);
    for (offset, bits) in [
        (0, a.to_bits()),
        (4, a.to_bits()),
        (8, b.to_bits()),
        (16, 123),
        (24, 456),
    ] {
        frame.write(offset, bits.to_le_bytes()).unwrap();
    }
    HEAP_CALLS.set(0);
    let run = compiled
        .execute_region(
            &mut frame,
            HeapAccess {
                image: &image,
                heap: &mut heap,
            },
            RunState::new(20, 20, 100, 0, 0),
        )
        .run;
    assert_eq!(run.state.instruction, 5);
    assert!(matches!(
        run.failure,
        Some(InstructionFailure::Trap(GuestTrap::NullReference))
    ));
    for (offset, bits) in [(20, 7u32), (28, 456), (32, 99)] {
        assert_eq!(frame.read::<4>(offset).unwrap(), bits.to_le_bytes());
    }
    assert_eq!(
        &heap.read_payload(a, 4, 4).unwrap()[..4],
        &123u32.to_le_bytes()
    );
    if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
        assert_eq!(HEAP_CALLS.get(), 3);
    }
}

#[test]
fn shared_reference_layout_checks_nullability_per_field() {
    let image =
        ExecutionImage::admit(fixtures::two_fields_artifact(true), fixtures::profile()).unwrap();
    let ty = image.type_id(image.code().fields[0].owner).unwrap();
    for (access, field) in [(FIELD_GET + 7, 1), (FIELD_GET + 7, 0), (FIELD_SET + 7, 0)] {
        let compiled = fields(
            &image,
            &[
                op(FIELD_SET + 7, 4, 0, 1 - field),
                op(access, 8, 0, field),
                op(FIELD_GET + 7, 4, 12, 0),
                op(JUMP, 1, 0, 0),
            ],
        );
        let mut heap = Heap::new(&image.storage_plan()).unwrap();
        let receiver = allocate(&mut heap, ty);
        heap.write_payload(receiver, field * 4, &[0; 4]).unwrap();
        let mut arena = backed_arena(16);
        let mut frame = arena
            .prepared_frame(FrameReservation {
                base: 0,
                byte_len: 16,
            })
            .unwrap();
        frame.jit_bytes().fill(0);
        for off in [0, 4] {
            frame.write(off, receiver.to_bits().to_le_bytes()).unwrap();
        }
        if access == FIELD_GET + 7 {
            frame.write(8, receiver.to_bits().to_le_bytes()).unwrap();
        }
        HEAP_CALLS.set(0);
        let run = compiled
            .execute_region(
                &mut frame,
                HeapAccess {
                    image: &image,
                    heap: &mut heap,
                },
                RunState::new(20, 20, 100, 0, 0),
            )
            .run;
        // The nullable load reaches the final null receiver. Both invalid
        // accesses to the required field must fail at the original PC.
        if field == 1 {
            assert_eq!(frame.read::<4>(8).unwrap(), [0; 4]);
            assert_eq!(run.state.instruction, 2);
        } else {
            assert_eq!(run.state.instruction, 1);
        }
        if access == FIELD_GET + 7 {
            assert!(matches!(
                run.failure,
                Some(InstructionFailure::Trap(GuestTrap::NullReference))
            ));
        } else {
            assert!(matches!(
                run.failure,
                Some(InstructionFailure::Fault(VmFault::InvalidReference))
            ));
        }
        if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
            assert_eq!(HEAP_CALLS.get(), 2);
        }
        assert_eq!(
            &heap.read_payload(receiver, (1 - field) * 4, 4).unwrap()[..4],
            &receiver.to_bits().to_le_bytes()
        );
    }
}

fn optimized_fields(ops: &[Operation]) -> Plan {
    let image =
        ExecutionImage::admit(fixtures::two_fields_artifact(false), fixtures::profile()).unwrap();
    let mut plan = Plan::prefix(&simple_code(ops), 0, ops.len()).unwrap();
    plan.region.push(RegionBlock {
        id: 0,
        first_instruction: 0,
        start: 0,
        end: ops.len(),
        cost: 1,
    });
    plan.note_layouts(&image);
    flow::reuse_reads(&mut plan);
    plan
}

#[test]
fn values_survive_only_disjoint_field_writes() {
    for (field, reuse) in [(0, false), (1, true)] {
        let plan = optimized_fields(&[
            op(FIELD_GET + 1, 8, 0, 0),
            op(COPY32, 12, 0, 0),
            op(FIELD_SET + 1, 16, 4, field),
            op(FIELD_GET + 1, 20, 12, 0),
            // Include both descriptors even when the store overlaps.
            op(FIELD_GET + 1, 24, 0, 1),
        ]);
        assert_eq!(plan.ops[3].opcode == COPY32, reuse);
        if reuse {
            assert_eq!(plan.ops[3].lhs, 8);
        }
    }
}

#[test]
fn layout_proof_survives_copies_but_not_overlapping_writes_or_calls() {
    for (effect, reuse) in [
        (op(COPY32, 4, 0, 0), true),
        (op(COPY32, 4, 8, 0), false),
        (op(IMMEDIATE64, 0, 0, 0), false),
        (op(IMMEDIATE32, 6, 0, 0), false),
        (op(NOP, 0, 0, 0), false),
        (op(FIELD_SET + 1, 16, 8, 0), true),
    ] {
        let plan = optimized_fields(&[
            op(FIELD_GET + 1, 12, 0, 0),
            op(COPY32, 4, 0, 0),
            effect,
            op(FIELD_GET + 1, 16, 4, 1),
        ]);
        assert_eq!(plan.field_sources.get(&3) == Some(&0), reuse);
    }
    let plan = optimized_fields(&[
        op(CAST, 4, 0, 1),
        op(FIELD_GET + 1, 8, 4, 0),
        op(FIELD_GET + 1, 12, 0, 1),
    ]);
    assert!(!plan.non_null_receivers.contains(&1));
    assert!(plan.non_null_receivers.contains(&2));
}

#[test]
fn a_join_requires_the_same_receiver_on_both_paths() {
    let image =
        ExecutionImage::admit(fixtures::two_fields_artifact(false), fixtures::profile()).unwrap();
    let ty = image.type_id(image.code().fields[0].owner).unwrap();
    let mut heap = Heap::new(&image.storage_plan()).unwrap();
    let a = allocate(&mut heap, ty);
    let b = allocate(&mut heap, ty);
    for (obj, value) in [(a, 123u32), (b, 456)] {
        heap.write_payload(obj, 4, &value.to_le_bytes()).unwrap();
    }
    for replace in [false, true] {
        let ops = [
            op(FIELD_GET + 1, 12, 0, 0),
            op(BRANCH, 8, 1, 2),
            op(COPY32, 16, 0, 0),
            op(JUMP, 3, 0, 0),
            op(COPY32, 16, if replace { 4 } else { 0 }, 0),
            op(JUMP, 3, 0, 0),
            op(FIELD_GET + 1, 20, 16, 1),
            op(JUMP, 4, 0, 0),
        ];
        let build = || {
            let mut plan = Plan {
                ops: ops.to_vec(),
                has_heap: true,
                required_bytes: 24,
                writes: vec![vec![]; ops.len()],
                ..Plan::default()
            };
            for id in 0..4 {
                plan.region.push(RegionBlock {
                    id,
                    first_instruction: 0,
                    start: id * 2,
                    end: id * 2 + 2,
                    cost: 1,
                });
            }
            plan.note_layouts(&image);
            plan
        };
        let mut plan = build();
        flow::reuse_reads(&mut plan);
        assert_eq!(plan.field_sources.get(&6) == Some(&0), !replace);
        let compiled = compile(build(), Reservation::acquire().unwrap()).unwrap();
        for condition in [0u32, 1] {
            let mut arena = backed_arena(24);
            let mut frame = arena
                .prepared_frame(FrameReservation {
                    base: 0,
                    byte_len: 24,
                })
                .unwrap();
            for (off, value) in [(0, a.to_bits()), (4, b.to_bits()), (8, condition)] {
                frame.write(off, value.to_le_bytes()).unwrap();
            }
            let run = compiled
                .execute_region(
                    &mut frame,
                    HeapAccess {
                        image: &image,
                        heap: &mut heap,
                    },
                    RunState::new(20, 20, 100, 0, 0),
                )
                .run;
            assert!(run.failure.is_none());
            assert_eq!(run.state.attempts, 6);
            let expected = if replace && condition == 0 {
                456u32
            } else {
                123
            };
            assert_eq!(frame.read::<4>(20).unwrap(), expected.to_le_bytes());
        }
    }
}

fn warm_cast(image: &ExecutionImage, ty: u32) {
    let jit = image.code().jit.get_or_init(Default::default);
    for id in 1..=64 {
        jit.observe_cast(ty, id * 24);
    }
    assert!(jit.diverse_cast(ty));
}

#[test]
fn cast_supplies_checked_fields_without_crossing_receiver_or_null_boundaries() {
    let image =
        ExecutionImage::admit(fixtures::two_fields_artifact(false), fixtures::profile()).unwrap();
    let ty = image.type_id(image.code().fields[0].owner).unwrap();
    warm_cast(&image, ty);
    let ops = [
        op(CAST_NONNULL, 16, 0, ty),
        op(FIELD_GET + 1, 20, 16, 0),
        op(CAST_NONNULL, 16, 4, ty),
        op(FIELD_GET + 1, 24, 16, 1),
        op(CAST_NONNULL, 16, 8, ty),
        op(FIELD_SET + 1, 24, 16, 0),
        op(CAST, 16, 12, ty),
        op(FIELD_GET + 1, 28, 16, 0),
        op(JUMP, 0, 0, 0),
    ];
    let compiled = fields(&image, &ops);
    use crate::execution::layout::HeaderFormat;
    let storage = image.storage_plan();
    for format in [storage.header_format, HeaderFormat::Legacy] {
        let mut heap = Heap::new(&storage.with_header_format(format)).unwrap();
        // Same page index, different bits. The third cast must still hit
        // the first receiver after the second validation.
        let reservation = heap
            .reserve(AllocationRequest {
                type_id: ty,
                block_bytes: 256,
            })
            .unwrap()
            .unwrap();
        let a = heap.commit(reservation).unwrap();
        let b = allocate(&mut heap, ty);
        heap.write_payload(a, 0, &7u32.to_le_bytes()).unwrap();
        heap.write_payload(b, 4, &19u32.to_le_bytes()).unwrap();
        let mut arena = backed_arena(32);
        let mut frame = arena
            .prepared_frame(FrameReservation {
                base: 0,
                byte_len: 32,
            })
            .unwrap();
        frame.jit_bytes().fill(0);
        for (off, value) in [
            (0, a.to_bits()),
            (4, b.to_bits()),
            (8, a.to_bits()),
            (28, 66),
        ] {
            frame.write(off, value.to_le_bytes()).unwrap();
        }
        HEAP_CALLS.set(0);
        let run = compiled
            .execute_region(
                &mut frame,
                HeapAccess {
                    image: &image,
                    heap: &mut heap,
                },
                RunState::new(12, 12, 100, 0, 0),
            )
            .run;
        assert_eq!(frame.read::<4>(28).unwrap(), 66u32.to_le_bytes());
        assert_eq!(run.state.instruction, 7);
        assert!(matches!(
            run.failure,
            Some(InstructionFailure::Trap(GuestTrap::NullReference))
        ));
        assert_eq!(frame.read::<4>(16).unwrap(), [0; 4]);
        assert_eq!(frame.read::<4>(20).unwrap(), 7u32.to_le_bytes());
        assert_eq!(frame.read::<4>(24).unwrap(), 19u32.to_le_bytes());
        assert_eq!(
            &heap.read_payload(a, 0, 4).unwrap()[..4],
            &19u32.to_le_bytes()
        );
        if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
            // Two object validations, nullable cast, then the original failing read.
            assert_eq!(HEAP_CALLS.get(), 4);
        }
    }
}

#[test]
fn replacing_a_cast_page_never_validates_a_different_object() {
    let image =
        ExecutionImage::admit(fixtures::two_fields_artifact(false), fixtures::profile()).unwrap();
    let owner = image.code().fields[0].owner;
    let ty = image.type_id(owner).unwrap();
    assert!(!image.is_assignable(image.type_key(0).unwrap(), owner));
    warm_cast(&image, ty);
    let compiled = fields(
        &image,
        &[
            op(CAST_NONNULL, 12, 0, ty),
            op(FIELD_GET + 1, 16, 12, 0),
            op(CAST_NONNULL, 12, 4, ty),
            op(FIELD_GET + 1, 20, 12, 1),
            op(CAST_NONNULL, 12, 8, ty),
            op(FIELD_GET + 1, 24, 12, 0),
            op(JUMP, 0, 0, 0),
        ],
    );
    // The first and wrong-type objects share a page index and bit.
    // The second valid receiver uses the wrong-type object's page, but
    // a different bit. Neither a stale tag nor a stale bitmap may hit.
    for unaligned in [false, true] {
        let mut heap = Heap::new(&image.storage_plan()).unwrap();
        let large = heap
            .reserve(AllocationRequest {
                type_id: ty,
                block_bytes: 16384,
            })
            .unwrap()
            .unwrap();
        let first = heap.commit(large).unwrap();
        let reservation = heap
            .reserve(AllocationRequest {
                type_id: 0,
                block_bytes: 256,
            })
            .unwrap()
            .unwrap();
        let wrong = heap.commit(reservation).unwrap();
        let second = allocate(&mut heap, ty);
        assert_eq!(wrong.to_bits() - first.to_bits(), 16384);
        heap.write_payload(first, 0, &31u32.to_le_bytes()).unwrap();
        heap.write_payload(second, 4, &83u32.to_le_bytes()).unwrap();
        let mut arena = backed_arena(32);
        let mut frame = arena
            .prepared_frame(FrameReservation {
                base: 0,
                byte_len: 32,
            })
            .unwrap();
        frame.jit_bytes().fill(0);
        let invalid = if unaligned {
            second.to_bits() + 1
        } else {
            wrong.to_bits()
        };
        for (off, bits) in [
            (0, first.to_bits()),
            (4, second.to_bits()),
            (8, invalid),
            (24, 77),
        ] {
            frame.write(off, bits.to_le_bytes()).unwrap();
        }
        let run = compiled
            .execute_region(
                &mut frame,
                HeapAccess {
                    image: &image,
                    heap: &mut heap,
                },
                RunState::new(12, 12, 100, 0, 0),
            )
            .run;
        assert_eq!(run.state.instruction, 4);
        if unaligned {
            assert!(matches!(
                run.failure,
                Some(InstructionFailure::Fault(VmFault::InvalidReference))
            ));
        } else {
            assert!(matches!(
                run.failure,
                Some(InstructionFailure::Trap(GuestTrap::ClassCast))
            ));
        }
        for (off, bits) in [(12, second.to_bits()), (16, 31), (20, 83), (24, 77)] {
            assert_eq!(frame.read::<4>(off).unwrap(), bits.to_le_bytes());
        }
    }
}
