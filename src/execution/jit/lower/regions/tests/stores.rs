/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
use super::super::super::HEAP_CALLS;
use super::*;
use crate::execution::{
    heap::AllocationRequest, layout::RuntimeTypeLayout, prepared::tests::simple_code,
};

fn op(opcode: u32, dst: u32, lhs: u32, rhs: u32) -> Operation {
    Operation {
        opcode,
        dst,
        lhs,
        rhs,
    }
}

#[test]
fn negative_type_test_is_reusable_but_cannot_authorize_a_cast() {
    let image = ExecutionImage::admit(
        fixtures::primitive_field_roundtrip_cases().remove(0),
        fixtures::profile(),
    )
    .unwrap();
    let owner = image.code().fields[0].owner;
    let ty = image.type_id(owner).unwrap();
    let child = ty + 1;
    assert!(!image.is_assignable(owner, image.type_key(child as usize).unwrap()));
    let ops = [
        op(IS_TYPE, 4, 0, child),
        // Break local value numbering so the second test probes the memo.
        op(NOP, 0, 0, 0),
        op(IS_TYPE, 8, 0, child),
        op(CAST_NONNULL, 12, 0, child),
        op(JUMP, 0, 0, 0),
    ];
    let compiled = linear(&simple_code(&ops), ops.len());
    let mut heap = Heap::new(&image.storage_plan()).unwrap();
    let reservation = heap
        .reserve(AllocationRequest {
            block_bytes: 64,
            type_id: ty,
        })
        .unwrap()
        .unwrap();
    let object = heap.commit(reservation).unwrap();
    let mut arena = backed_arena(32);
    let mut frame = arena
        .prepared_frame(FrameReservation {
            base: 0,
            byte_len: 32,
        })
        .unwrap();
    frame.jit_bytes().fill(1);
    frame.write(0, object.to_bits().to_le_bytes()).unwrap();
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
    assert_eq!(frame.read::<4>(4).unwrap(), [0; 4]);
    assert_eq!(frame.read::<4>(8).unwrap(), [0; 4]);
    assert_eq!(run.state.instruction, 3);
    assert!(matches!(
        run.failure,
        Some(InstructionFailure::Trap(GuestTrap::ClassCast))
    ));
    if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
        assert_eq!(HEAP_CALLS.get(), 2);
    }
}

#[test]
fn repeated_array_updates_check_bounds_and_reload_aliased_bytes() {
    // Exercise both an identical checked receiver and a separate alias.
    for receiver in [0, 4] {
        check_array_updates(receiver);
    }
}

fn check_array_updates(receiver: u32) {
    let primitives = fixtures::primitive_array_roundtrip_cases()
        .into_iter()
        .enumerate()
        .map(|(n, (artifact, _))| (artifact, n as u32 + 1, n < 4));
    let packed = (1..=4).map(|storage| {
        (
            fixtures::packed_array_roundtrip_artifact(storage, -1, -1),
            1,
            false,
        )
    });
    for (artifact, kind, direct) in primitives.chain(packed) {
        let width = if matches!(kind, 2 | 4) { 8 } else { 4 };
        let image = ExecutionImage::admit(artifact, fixtures::profile()).unwrap();
        let ty = (0..image.type_count())
            .find(|&id| {
                matches!(
                    image.type_layout(image.type_key(id).unwrap()),
                    Some(RuntimeTypeLayout::Array { .. })
                )
            })
            .unwrap();
        let ops = [
            op(ARRAY_STORE + kind, 16, 0, 8),
            op(ARRAY_LOAD + kind, 24, receiver, 8),
            op(if width == 4 { COPY32 } else { COPY64 }, 16, 32, 0),
            op(1, 8, 8, 12),
            op(JUMP, 0, 0, 0),
        ];
        let native = linear(&simple_code(&ops), ops.len());
        for step in [1i32, -1] {
            let mut heap = Heap::new(&image.storage_plan()).unwrap();
            let reservation = heap
                .reserve(AllocationRequest {
                    block_bytes: 64,
                    type_id: ty as u32,
                })
                .unwrap()
                .unwrap();
            let array = heap.commit(reservation).unwrap();
            heap.write_payload(array, 0, &2_i32.to_le_bytes()).unwrap();
            let mut arena = backed_arena(48);
            let mut frame = arena
                .prepared_frame(FrameReservation {
                    base: 0,
                    byte_len: 48,
                })
                .unwrap();
            frame.jit_bytes().fill(0);
            for dst in [0, 4] {
                frame.write(dst, array.to_bits().to_le_bytes()).unwrap();
            }
            let start = if step == 1 { 0i32 } else { 1 };
            frame.write(8, start.to_le_bytes()).unwrap();
            frame.write(12, step.to_le_bytes()).unwrap();
            frame.write(16, 1_u64.to_le_bytes()).unwrap();
            let next = if !direct { 0u64 } else { 0x1122_3344_5500_0012 };
            frame.write(32, next.to_le_bytes()).unwrap();
            HEAP_CALLS.set(0);
            let run = native
                .execute_region(
                    &mut frame,
                    HeapAccess {
                        image: &image,
                        heap: &mut heap,
                    },
                    RunState::new(100, 100, 100, 0, 0),
                )
                .run;
            assert!(run.failure.is_some());
            assert_eq!(run.state.instruction, 0);
            assert_eq!(
                frame.read::<4>(8).unwrap(),
                (start + 2 * step).to_le_bytes()
            );
            assert_eq!(
                frame.read::<8>(24).unwrap()[..width],
                next.to_le_bytes()[..width]
            );
            if direct {
                for (i, bits) in [(start, 1), (start + step, next)] {
                    let actual = heap
                        .read_payload(array, 8 + i as u32 * width as u32, width as u32)
                        .unwrap();
                    assert_eq!(actual[..width], bits.to_le_bytes()[..width]);
                }
            }
            if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
                // Cold read and write, two hits, then a checked fault. Packed
                // arrays, Bool and Char always use the general checked helpers.
                assert_eq!(HEAP_CALLS.get(), if direct { 3 } else { 5 });
            }
        }
    }
}

#[test]
fn field_store_site_follows_receiver_and_does_not_authorize_null() {
    let image = ExecutionImage::admit(
        fixtures::primitive_field_roundtrip_cases().remove(0),
        fixtures::profile(),
    )
    .unwrap();
    let field = &image.code().fields[0];
    let ops = [
        op(FIELD_SET + 1, 12, 0, 0),
        op(FIELD_GET + 1, 20, 0, 0),
        op(COPY32, 0, 4, 0),
        op(COPY32, 4, 8, 0),
        op(COPY32, 8, 24, 0),
        op(1, 12, 12, 16),
        op(JUMP, 0, 0, 0),
    ];
    let native = linear(&simple_code(&ops), ops.len());
    let mut heap = Heap::new(&image.storage_plan()).unwrap();
    let mut allocate = || {
        let r = heap
            .reserve(AllocationRequest {
                block_bytes: 64,
                type_id: image.type_id(field.owner).unwrap(),
            })
            .unwrap()
            .unwrap();
        heap.commit(r).unwrap()
    };
    let (a, b) = (allocate(), allocate());
    let mut arena = backed_arena(32);
    let mut frame = arena
        .prepared_frame(FrameReservation {
            base: 0,
            byte_len: 32,
        })
        .unwrap();
    frame.jit_bytes().fill(0);
    for (offset, value) in [
        (0, a.to_bits()),
        (4, b.to_bits()),
        (8, b.to_bits()),
        (12, 10),
        (16, 1),
    ] {
        frame.write(offset, value.to_le_bytes()).unwrap();
    }
    HEAP_CALLS.set(0);
    let run = native
        .execute_region(
            &mut frame,
            HeapAccess {
                image: &image,
                heap: &mut heap,
            },
            RunState::new(100, 100, 100, 0, 0),
        )
        .run;
    assert!(run.failure.is_some());
    assert_eq!(run.state.instruction, 0);
    assert_eq!(frame.read::<4>(20).unwrap(), 12_i32.to_le_bytes());
    for (object, expected) in [(a, 10_i32), (b, 12)] {
        assert_eq!(
            heap.read_payload(object, field.offset.unwrap(), 4).unwrap()[..4],
            expected.to_le_bytes()
        );
    }
    if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
        // A and B each miss once, then the null store traps. Reads
        // take their value from the preceding successful store.
        assert_eq!(HEAP_CALLS.get(), 3);
    }
}

#[test]
fn adjacent_call_sites_can_end_at_an_interpreter_boundary() {
    let image = ExecutionImage::admit(
        fixtures::jit_store_then_allocate_artifact(),
        fixtures::profile(),
    )
    .unwrap();
    let plan = Plan::region(&image, 2).unwrap();
    assert_eq!(plan.calls.len(), 2);
    assert_eq!(plan.calls[0].pc, 1);
    assert_eq!(plan.calls[1].pc, 2);
    assert!(plan.calls[1].returns.is_empty());
}

#[test]
#[cfg(all(target_endian = "little", target_pointer_width = "64"))]
fn memory_groups_keep_store_order_through_aliases_and_fall_back_before_a_fault() {
    let image = ExecutionImage::admit(
        fixtures::primitive_array_roundtrip_cases().remove(0).0,
        fixtures::profile(),
    )
    .unwrap();
    let ty = (0..image.type_count())
        .find(|&id| {
            matches!(
                image.type_layout(image.type_key(id).unwrap()),
                Some(RuntimeTypeLayout::Array { .. })
            )
        })
        .unwrap();
    for (mask, length, step, start, groups) in [
        (None, 19i32, 1i32, 0i32, 16),
        (None, 19, -1, 18, 16),
        (Some(15), 16, 1, i32::MAX - 3, 24),
        (Some(31), 19, 1, 0, 0),
    ] {
        let ops = [
            op(IMMEDIATE32, 24, mask.unwrap_or(-1) as u32, 0),
            op(121, 28, 8, 24),
            op(ARRAY_STORE + 1, 16, 0, 28),
            op(ARRAY_LOAD + 1, 20, 4, 28),
            op(IMMEDIATE32, 24, 1, 0),
            op(1, 16, 20, 24),
            op(IMMEDIATE32, 24, step as u32, 0),
            op(1, 8, 8, 24),
            op(JUMP, 0, 0, 0),
        ];
        let native = linear(&simple_code(&ops), ops.len());
        let mut heap = Heap::new(&image.storage_plan()).unwrap();
        let reservation = heap
            .reserve(AllocationRequest {
                block_bytes: 128,
                type_id: ty as u32,
            })
            .unwrap()
            .unwrap();
        let array = heap.commit(reservation).unwrap();
        heap.write_payload(array, 0, &length.to_le_bytes()).unwrap();
        let mut arena = backed_arena(32);
        let mut frame = arena
            .prepared_frame(FrameReservation {
                base: 0,
                byte_len: 32,
            })
            .unwrap();
        frame.jit_bytes().fill(0);
        for dst in [0, 4] {
            frame.write(dst, array.to_bits().to_le_bytes()).unwrap();
        }
        frame.write(8, start.to_le_bytes()).unwrap();
        let run = native
            .execute_region(
                &mut frame,
                HeapAccess {
                    image: &image,
                    heap: &mut heap,
                },
                RunState::new(225, 225, 225, 0, 0),
            )
            .run;
        let count = if mask == Some(15) { 25_i32 } else { 19 };
        assert_eq!(run.failure.is_some(), count == 19);
        if count == 19 {
            assert_eq!(run.state.instruction, 2);
        }
        assert_eq!(frame.read::<4>(16).unwrap(), count.to_le_bytes());
        assert_eq!(
            frame.read::<4>(8).unwrap(),
            start.wrapping_add(count * step).to_le_bytes()
        );
        assert_eq!(run.state.batched, groups);
    }
}

#[test]
#[cfg(all(target_endian = "little", target_pointer_width = "64"))]
fn conditional_updates_charge_the_taken_path_and_keep_the_final_branch() {
    let image = ExecutionImage::admit(
        fixtures::jit_conditional_update_artifact(None),
        fixtures::profile(),
    )
    .unwrap();
    let mut heap = Heap::new(&image.storage_plan()).unwrap();
    let reservation = heap
        .reserve(AllocationRequest {
            block_bytes: 128,
            type_id: 1,
        })
        .unwrap()
        .unwrap();
    let array = heap.commit(reservation).unwrap();
    heap.write_payload(array, 0, &19_i32.to_le_bytes()).unwrap();
    let plan = Plan::region(&image, 2).unwrap();
    let receiver = plan.ops[1].lhs;
    let index = plan.ops[0].lhs;
    let mut arena = backed_arena(128);
    let mut frame = arena
        .prepared_frame(FrameReservation {
            base: 0,
            byte_len: 128,
        })
        .unwrap();
    frame.jit_bytes().fill(0);
    frame
        .write(receiver, array.to_bits().to_le_bytes())
        .unwrap();
    let compiled = compile(plan, Reservation::acquire().unwrap()).unwrap();
    let result = compiled.execute_region(
        &mut frame,
        HeapAccess {
            image: &image,
            heap: &mut heap,
        },
        RunState::new(4096, 4096, 4096, 0, 0),
    );
    assert!(result.run.failure.is_none());
    assert_eq!(frame.read::<4>(index).unwrap(), 19_i32.to_le_bytes());
    assert_eq!(result.run.state.block, 4);
    let mut attempts = 0;
    let mut fixed = 0;
    for (id, visits) in [(2, 20), (3, 19), (5, 9), (6, 19)] {
        let block = image.block(id).unwrap();
        attempts += block.instruction_count as u64 * visits;
        fixed += u64::from(block.fixed_cost) * (visits - u64::from(id == 2));
    }
    assert_eq!(result.run.state.attempts, attempts);
    assert_eq!(result.run.state.fixed, fixed);
    assert_eq!(result.run.state.blocks, 66);
    assert!(result.run.state.batched >= 8);
}

#[test]
fn mutable_field_cache_follows_aliases_and_expires_at_native_return() {
    for kind in 1..=4 {
        let width = if kind % 2 == 0 { 8 } else { 4 };
        let image = ExecutionImage::admit(
            fixtures::primitive_field_roundtrip_cases().remove(kind as usize - 1),
            fixtures::profile(),
        )
        .unwrap();
        let field = &image.code().fields[0];
        let ty = image.type_id(field.owner).unwrap();
        // Alternate receivers. Write to the next receiver through a second reference.
        // The following iteration must observe those bytes, not a cached value.
        let ops = [
            op(CAST_NONNULL, 8, 0, ty),
            op(FIELD_GET + kind, 32, 8, 0),
            op(FIELD_SET + kind, 16, 4, 0),
            op(1, 16, 16, 28),
            op(COPY32, 24, 0, 0),
            op(COPY32, 0, 4, 0),
            op(COPY32, 4, 24, 0),
            op(JUMP, 0, 0, 0),
        ];
        let compiled = linear(&simple_code(&ops), ops.len());
        for first in [0x7ff8_1234_0000_000bi64, -17] {
            let mut heap = Heap::new(&image.storage_plan()).unwrap();
            let mut arena = backed_arena(48);
            let mut frame = arena
                .prepared_frame(FrameReservation {
                    base: 0,
                    byte_len: 48,
                })
                .unwrap();
            frame.jit_bytes().fill(0);
            for dst in [0, 4] {
                let allocation = heap
                    .reserve(AllocationRequest {
                        block_bytes: 64,
                        type_id: ty,
                    })
                    .unwrap()
                    .unwrap();
                let object = heap.commit(allocation).unwrap();
                frame.write(dst, object.to_bits().to_le_bytes()).unwrap();
                heap.write_payload(object, field.offset.unwrap(), &first.to_le_bytes()[..width])
                    .unwrap();
            }
            frame.write(16, first.to_le_bytes()).unwrap();
            frame.write(28, 1i32.to_le_bytes()).unwrap();
            HEAP_CALLS.set(0);
            let run = compiled
                .execute_region(
                    &mut frame,
                    HeapAccess {
                        image: &image,
                        heap: &mut heap,
                    },
                    RunState::new(8 * 8, 8 * 8, 1000, 0, 0),
                )
                .run;
            assert!(run.failure.is_none());
            assert_eq!(
                frame.read::<8>(32).unwrap()[..width],
                (first + 6).to_le_bytes()[..width]
            );
            assert_eq!(frame.read::<8>(16).unwrap(), (first + 8).to_le_bytes());
            if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
                // Two cast checks and two layout checks, shared by reads and writes.
                assert_eq!(HEAP_CALLS.get(), 4);
            }
        }
    }
}

#[test]
fn mutable_reference_loads_observe_alias_stores_and_reject_invalid_values() {
    let image = ExecutionImage::admit(
        fixtures::reference_field_roundtrip_artifact(),
        fixtures::profile(),
    )
    .unwrap();
    let field = &image.code().fields[0];
    assert!(!field.value_type.nullable);
    let ty = image.type_id(field.owner).unwrap();
    let ops = [
        op(CAST_NONNULL, 8, 0, ty),
        op(FIELD_GET + 7, 12, 8, 0),
        op(FIELD_SET + 7, 16, 4, 0),
        op(COPY32, 16, 20, 0),
        op(JUMP, 0, 0, 0),
    ];
    let compiled = linear(&simple_code(&ops), ops.len());
    let mut heap = Heap::new(&image.storage_plan()).unwrap();
    let mut allocate = || {
        let reservation = heap
            .reserve(AllocationRequest {
                block_bytes: 64,
                type_id: ty,
            })
            .unwrap()
            .unwrap();
        heap.commit(reservation).unwrap()
    };
    let (a, b) = (allocate(), allocate());
    let mut arena = backed_arena(32);
    let mut frame = arena
        .prepared_frame(FrameReservation {
            base: 0,
            byte_len: 32,
        })
        .unwrap();
    frame.jit_bytes().fill(0);
    for dst in [0, 4] {
        frame.write(dst, a.to_bits().to_le_bytes()).unwrap();
    }
    frame.write(16, b.to_bits().to_le_bytes()).unwrap();
    heap.write_payload(a, field.offset.unwrap(), &a.to_bits().to_le_bytes())
        .unwrap();
    let result = compiled
        .execute_region(
            &mut frame,
            HeapAccess {
                image: &image,
                heap: &mut heap,
            },
            RunState::new(20, 20, 1000, 0, 0),
        )
        .run;
    assert!(matches!(
        result.failure,
        Some(InstructionFailure::Fault(VmFault::InvalidReference))
    ));
    assert_eq!(result.state.instruction, 2);
    assert_eq!(frame.read::<4>(12).unwrap(), b.to_bits().to_le_bytes());
    assert_eq!(
        &heap.read_payload(a, field.offset.unwrap(), 4).unwrap()[..4],
        &b.to_bits().to_le_bytes()
    );
}

#[test]
#[cfg(all(target_endian = "little", target_pointer_width = "64"))]
fn mutable_field_proofs_leave_loop_preheader_slots_warm() {
    let image = ExecutionImage::admit(
        fixtures::primitive_field_roundtrip_cases().remove(0),
        fixtures::profile(),
    )
    .unwrap();
    let field = &image.code().fields[0];
    let ty = image.type_id(field.owner).unwrap();
    let ops = [
        op(CAST_NONNULL, 4, 0, ty),
        op(NOP, 0, 0, 0),
        op(FIELD_GET + 1, 8, 4, 0),
        op(1, 8, 8, 12),
        op(FIELD_SET + 1, 8, 4, 0),
        op(JUMP, 1, 0, 0),
    ];
    let mut plan = Plan::prefix(&simple_code(&ops), 0, ops.len()).unwrap();
    plan.ops[1] = op(JUMP, 1, 0, 0);
    for (id, start, end) in [(0, 0, 2), (1, 2, 6)] {
        plan.region.push(RegionBlock {
            id,
            first_instruction: 0,
            start,
            end,
            cost: 1,
        });
    }
    let compiled = compile(plan, Reservation::acquire().unwrap()).unwrap();
    let mut heap = Heap::new(&image.storage_plan()).unwrap();
    let reservation = heap
        .reserve(AllocationRequest {
            block_bytes: 64,
            type_id: ty,
        })
        .unwrap()
        .unwrap();
    let object = heap.commit(reservation).unwrap();
    heap.write_payload(object, field.offset.unwrap(), &0_i32.to_le_bytes())
        .unwrap();
    let mut arena = backed_arena(32);
    let mut frame = arena
        .prepared_frame(FrameReservation {
            base: 0,
            byte_len: 32,
        })
        .unwrap();
    frame.jit_bytes().fill(0);
    frame.write(0, object.to_bits().to_le_bytes()).unwrap();
    frame.write(12, 1i32.to_le_bytes()).unwrap();
    let result = compiled
        .execute_region(
            &mut frame,
            HeapAccess {
                image: &image,
                heap: &mut heap,
            },
            RunState::new(130, 130, 1000, 0, 0),
        )
        .run;
    assert!(result.failure.is_none());
    assert_eq!(frame.read::<4>(8).unwrap(), 32i32.to_le_bytes());
    assert_eq!(
        &heap.read_payload(object, field.offset.unwrap(), 4).unwrap()[..4],
        &32i32.to_le_bytes()
    );
    assert!(result.state.batched >= 8);
}

#[test]
fn heap_result_aliasing_its_index_preserves_the_frame_at_quota_and_trap_exits() {
    let (artifact, _) = fixtures::primitive_array_roundtrip_cases().remove(0);
    let image = ExecutionImage::admit(artifact, fixtures::profile()).unwrap();
    let ty = (0..image.type_count())
        .find(|&id| {
            matches!(
                image.type_layout(image.type_key(id).unwrap()),
                Some(RuntimeTypeLayout::Array { .. })
            )
        })
        .unwrap() as u32;
    let ops = [
        op(CAST_NONNULL, 4, 0, ty),
        op(1, 12, 8, 16),
        // The helper must see the current index. Only a successful load
        // replaces it with the element, on both cold and direct paths.
        op(ARRAY_LOAD + 1, 12, 4, 12),
        op(1, 20, 20, 12),
        op(1, 8, 8, 24),
        op(JUMP, 0, 0, 0),
    ];
    let compiled = linear(&simple_code(&ops), ops.len());
    let mut heap = Heap::new(&image.storage_plan()).unwrap();
    let reserved = heap
        .reserve(AllocationRequest {
            block_bytes: 64,
            type_id: ty,
        })
        .unwrap()
        .unwrap();
    let array = heap.commit(reserved).unwrap();
    for (offset, value) in [(0, 2i32), (8, 23), (12, 7)] {
        heap.write_payload(array, offset, &value.to_le_bytes())
            .unwrap();
    }
    for (limit, index, result, sum) in [(6, 1i32, 23i32, 23i32), (12, 2, 7, 30), (60, 2, 2, 30)] {
        let mut arena = backed_arena(32);
        let mut frame = arena
            .prepared_frame(FrameReservation {
                base: 0,
                byte_len: 32,
            })
            .unwrap();
        frame.jit_bytes().fill(0);
        frame.write(0, array.to_bits().to_le_bytes()).unwrap();
        frame.write(24, 1i32.to_le_bytes()).unwrap();
        HEAP_CALLS.set(0);
        let run = compiled
            .execute_region(
                &mut frame,
                HeapAccess {
                    image: &image,
                    heap: &mut heap,
                },
                RunState::new(limit, limit, 100, 0, 0),
            )
            .run;
        assert_eq!(frame.read::<4>(4).unwrap(), array.to_bits().to_le_bytes());
        assert_eq!(frame.read::<4>(8).unwrap(), index.to_le_bytes());
        assert_eq!(frame.read::<4>(12).unwrap(), result.to_le_bytes());
        assert_eq!(frame.read::<4>(20).unwrap(), sum.to_le_bytes());
        if limit == 60 {
            assert_eq!(run.state.attempts, 15);
            assert_eq!(run.state.instruction, 2);
            assert!(matches!(
                run.failure,
                Some(InstructionFailure::Trap(GuestTrap::IndexOutOfBounds))
            ));
        } else {
            assert_eq!(run.state.attempts, limit);
            assert!(run.failure.is_none());
        }
        if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
            assert_eq!(HEAP_CALLS.get(), if limit == 60 { 3 } else { 2 });
        }
    }
}
