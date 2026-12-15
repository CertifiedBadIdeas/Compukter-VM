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

#[test]
fn reference_store_reuses_only_accepted_values_and_preserves_prior_writes() {
    for array in [false, true] {
        let artifact = if array {
            fixtures::reference_array_roundtrip_artifact()
        } else {
            fixtures::reference_field_roundtrip_artifact()
        };
        let image = ExecutionImage::admit(artifact, fixtures::profile()).unwrap();
        let store = if array {
            op(ARRAY_STORE + 7, 4, 0, 20)
        } else {
            op(FIELD_SET + 7, 4, 0, 0)
        };
        // Write A, B, A, B. The fifth assignment of null must fail.
        let ops = [
            store,
            op(COPY32, 4, 8, 0),
            op(COPY32, 8, 12, 0),
            op(COPY32, 12, 16, 0),
            op(COPY32, 16, 24, 0),
            op(JUMP, 0, 0, 0),
        ];
        let compiled = linear(&simple_code(&ops), ops.len());
        let mut heap = Heap::new(&image.storage_plan()).unwrap();
        let target = allocate(&mut heap, if array { 3 } else { 1 });
        let offset = if array {
            heap.write_payload(target, 0, &1i32.to_le_bytes()).unwrap();
            8
        } else {
            image.code().fields[0].offset.unwrap()
        };
        let a = allocate(&mut heap, 1);
        let b = allocate(&mut heap, if array { 2 } else { 1 });
        let mut arena = backed_arena(32);
        let mut frame = arena
            .prepared_frame(FrameReservation {
                base: 0,
                byte_len: 32,
            })
            .unwrap();
        frame.jit_bytes().fill(0);
        for (off, value) in [(0, target), (4, a), (8, b), (12, a), (16, b)] {
            frame.write(off, value.to_bits().to_le_bytes()).unwrap();
        }
        HEAP_CALLS.set(0);
        let run = compiled
            .execute_region(
                &mut frame,
                HeapAccess {
                    image: &image,
                    heap: &mut heap,
                },
                RunState::new(40, 40, 100, 0, 0),
            )
            .run;
        assert!(matches!(
            run.failure,
            Some(InstructionFailure::Fault(VmFault::InvalidReference))
        ));
        assert_eq!(run.state.instruction, 0);
        assert_eq!(run.state.attempts, 25);
        assert_eq!(
            &heap.read_payload(target, offset, 4).unwrap()[..4],
            &b.to_bits().to_le_bytes()
        );
        if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
            assert_eq!(HEAP_CALLS.get(), 3, "array={array}");
        }
    }
}

#[test]
fn reference_store_rechecks_the_index_and_defers_failures_to_the_checked_path() {
    let image = ExecutionImage::admit(
        fixtures::reference_array_roundtrip_artifact(),
        fixtures::profile(),
    )
    .unwrap();
    let ops = [
        op(ARRAY_STORE + 7, 4, 0, 8),
        op(1, 8, 8, 12),
        op(COPY32, 4, 16, 0),
        op(JUMP, 0, 0, 0),
    ];
    let compiled = linear(&simple_code(&ops), ops.len());
    for (step, invalid) in [(1i32, false), (-1, false), (1, true)] {
        let mut heap = Heap::new(&image.storage_plan()).unwrap();
        let target = allocate(&mut heap, 3);
        heap.write_payload(target, 0, &2i32.to_le_bytes()).unwrap();
        let value = allocate(&mut heap, 2);
        let mut arena = backed_arena(32);
        let mut frame = arena
            .prepared_frame(FrameReservation {
                base: 0,
                byte_len: 32,
            })
            .unwrap();
        frame.jit_bytes().fill(0);
        let start = if step < 0 || invalid { 1i32 } else { 0 };
        frame.write(0, target.to_bits().to_le_bytes()).unwrap();
        frame.write(4, value.to_bits().to_le_bytes()).unwrap();
        frame.write(8, start.to_le_bytes()).unwrap();
        frame.write(12, step.to_le_bytes()).unwrap();
        frame
            .write(
                16,
                if invalid { target } else { value }.to_bits().to_le_bytes(),
            )
            .unwrap();
        HEAP_CALLS.set(0);
        let run = compiled
            .execute_region(
                &mut frame,
                HeapAccess {
                    image: &image,
                    heap: &mut heap,
                },
                RunState::new(40, 40, 100, 0, 0),
            )
            .run;
        assert_eq!(run.state.instruction, 0);
        if invalid {
            assert!(matches!(
                run.failure,
                Some(InstructionFailure::Fault(VmFault::InvalidReference))
            ));
        } else {
            assert!(matches!(
                run.failure,
                Some(InstructionFailure::Trap(GuestTrap::IndexOutOfBounds))
            ));
            for offset in [8, 12] {
                assert_eq!(
                    &heap.read_payload(target, offset, 4).unwrap()[..4],
                    &value.to_bits().to_le_bytes()
                );
            }
        }
        if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
            assert_eq!(HEAP_CALLS.get(), 2);
        }
    }
}

#[test]
fn reference_store_replaces_the_assignment_proof_when_array_type_changes() {
    let image = ExecutionImage::admit(
        fixtures::reference_array_artifact(true),
        fixtures::profile(),
    )
    .unwrap();
    // Wide[0] = old, Narrow[0] = subclass, Narrow[0] = old.
    // The last write must fail even though this PC previously accepted old.
    let ops = [
        op(ARRAY_STORE + 7, 4, 0, 8),
        op(COPY32, 0, 12, 0),
        op(COPY32, 4, 16, 0),
        op(COPY32, 16, 20, 0),
        op(JUMP, 0, 0, 0),
    ];
    let compiled = linear(&simple_code(&ops), ops.len());
    for null in [false, true] {
        let mut heap = Heap::new(&image.storage_plan()).unwrap();
        let wide = allocate(&mut heap, 4);
        let narrow = allocate(&mut heap, 5);
        for target in [wide, narrow] {
            heap.write_payload(target, 0, &1i32.to_le_bytes()).unwrap();
        }
        let old = if null {
            0
        } else {
            allocate(&mut heap, 1).to_bits()
        };
        let child = allocate(&mut heap, 2).to_bits();
        let mut arena = backed_arena(32);
        let mut frame = arena
            .prepared_frame(FrameReservation {
                base: 0,
                byte_len: 32,
            })
            .unwrap();
        frame.jit_bytes().fill(0);
        for (off, bits) in [
            (0, wide.to_bits()),
            (4, old),
            (12, narrow.to_bits()),
            (16, child),
            (20, old),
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
                RunState::new(30, 30, 100, 0, 0),
            )
            .run;
        assert!(matches!(
            run.failure,
            Some(InstructionFailure::Fault(VmFault::InvalidReference))
        ));
        assert_eq!(run.state.attempts, 11);
        assert_eq!(run.state.instruction, 0);
        for (target, expected) in [(wide, old), (narrow, child)] {
            assert_eq!(
                &heap.read_payload(target, 8, 4).unwrap()[..4],
                &expected.to_le_bytes()
            );
        }
    }
}

#[test]
fn reference_store_requires_a_full_tag_even_with_a_warm_field_location() {
    let image = ExecutionImage::admit(
        fixtures::reference_field_roundtrip_artifact(),
        fixtures::profile(),
    )
    .unwrap();
    let ops = [
        op(FIELD_GET + 7, 8, 0, 0),
        op(FIELD_SET + 7, 4, 0, 0),
        op(COPY32, 4, 12, 0),
        op(JUMP, 0, 0, 0),
    ];
    let compiled = linear(&simple_code(&ops), ops.len());
    for null in [false, true] {
        let mut heap = Heap::new(&image.storage_plan()).unwrap();
        let receiver = allocate(&mut heap, 1);
        let value = allocate(&mut heap, 1);
        let offset = image.code().fields[0].offset.unwrap();
        heap.write_payload(receiver, offset, &receiver.to_bits().to_le_bytes())
            .unwrap();
        let mut arena = backed_arena(32);
        let mut frame = arena
            .prepared_frame(FrameReservation {
                base: 0,
                byte_len: 32,
            })
            .unwrap();
        frame.jit_bytes().fill(0);
        frame.write(0, receiver.to_bits().to_le_bytes()).unwrap();
        if !null {
            // Different domain with the same payload and table index.
            let bad = Ref32::reserved(value.payload()).unwrap();
            frame.write(4, value.to_bits().to_le_bytes()).unwrap();
            frame.write(12, bad.to_bits().to_le_bytes()).unwrap();
        }
        let run = compiled
            .execute_region(
                &mut frame,
                HeapAccess {
                    image: &image,
                    heap: &mut heap,
                },
                RunState::new(30, 30, 100, 0, 0),
            )
            .run;
        assert!(matches!(
            run.failure,
            Some(InstructionFailure::Fault(VmFault::InvalidReference))
        ));
        assert_eq!(run.state.instruction, 1);
        assert_eq!(run.state.attempts, if null { 2 } else { 6 });
        let expected = if null { receiver } else { value };
        assert_eq!(
            &heap.read_payload(receiver, offset, 4).unwrap()[..4],
            &expected.to_bits().to_le_bytes()
        );
    }
}
