/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */

use super::*;

fn heap_bytes(heap: &crate::execution::heap::Heap) -> Vec<u8> {
    use crate::execution::checkpoint::Checkpoint;
    let mut writer = Writer::new(1024 * 1024);
    heap.write(&mut writer).unwrap();
    writer.finish()
}

#[test]
fn native_mixed_heap_regions_preserve_checks_fault_order_and_prior_effects() {
    use crate::execution::{
        checkpoint::Checkpoint,
        heap::{AllocationRequest, Heap},
        layout::RuntimeTypeLayout,
        machine::prepared_execution::execute_heap,
        value::Ref32,
    };
    let mut artifacts = fixtures::primitive_field_roundtrip_cases();
    artifacts.extend(
        fixtures::primitive_array_roundtrip_cases()
            .into_iter()
            .map(|x| x.0),
    );
    artifacts.extend([
        fixtures::reference_field_roundtrip_artifact(),
        fixtures::reference_array_roundtrip_artifact(),
    ]);
    for storage in 1..=4 {
        artifacts.push(fixtures::packed_array_roundtrip_artifact(storage, -1, -1));
    }
    for artifact in artifacts {
        // Distinct compact packing widths plus the legacy layout, sharing code.
        for quota in [512, 1024, 1 << 31] {
            let mut profile = fixtures::profile();
            profile.heap_bytes = quota;
            let image = ExecutionImage::admit(artifact.clone(), profile).unwrap();
            let mut heap = Heap::new(
                &image
                    .storage_plan()
                    .with_heap_arena_bytes(u64::from(quota.min(4096))),
            )
            .unwrap();
            let field = image.code().fields.first();
            let (type_id, block_bytes, kind, expected_reference) = if let Some(field) = field {
                let type_id = (0..image.type_count())
                    .find(|&id| {
                        let key = image.type_key(id).unwrap();
                        image.is_assignable(key, field.owner)
                            && matches!(image.type_layout(key), Some(RuntimeTypeLayout::Object(_)))
                    })
                    .unwrap();
                let Some(RuntimeTypeLayout::Object(layout)) =
                    image.type_layout(image.type_key(type_id).unwrap())
                else {
                    unreachable!()
                };
                (
                    type_id,
                    layout.block_bytes,
                    field.value_type.kind,
                    field.value_type.nominal,
                )
            } else {
                let type_id = (0..image.type_count())
                    .find(|&id| {
                        matches!(
                            image.type_layout(image.type_key(id).unwrap()),
                            Some(RuntimeTypeLayout::Array { .. })
                        )
                    })
                    .unwrap();
                let ty = image
                    .array_element_type(image.type_key(type_id).unwrap())
                    .unwrap();
                (type_id, 64, ty.kind, ty.nominal)
            };
            let reservation = heap
                .reserve(AllocationRequest {
                    block_bytes,
                    type_id: type_id as u32,
                })
                .unwrap()
                .unwrap();
            let receiver = heap.commit(reservation).unwrap();
            if field.is_none() {
                heap.write_payload(receiver, 0, &2_i32.to_le_bytes())
                    .unwrap();
            }
            let value = if let Some(expected) = expected_reference {
                let type_id = image.type_id(expected).unwrap();
                let reservation = heap
                    .reserve(AllocationRequest {
                        block_bytes: 64,
                        type_id,
                    })
                    .unwrap()
                    .unwrap();
                heap.commit(reservation).unwrap().to_bits() as u64
            } else {
                match kind {
                    5 => 1,
                    6 => 0xd800,
                    _ => 0x7ff8_1234_ffff_ffff,
                }
            };
            let (set, get) = if field.is_some() {
                (FIELD_SET, FIELD_GET)
            } else {
                (ARRAY_STORE, ARRAY_LOAD)
            };
            let code = simple_code(&[
                Operation {
                    opcode: IMMEDIATE32,
                    dst: 32,
                    lhs: 123,
                    rhs: 0,
                },
                Operation {
                    opcode: set + kind as u32,
                    dst: 8,
                    lhs: 0,
                    rhs: if field.is_some() { 0 } else { 4 },
                },
                Operation {
                    opcode: get + kind as u32,
                    dst: 16,
                    lhs: 0,
                    rhs: if field.is_some() { 0 } else { 4 },
                },
                Operation {
                    opcode: if field.is_some() {
                        COPY32
                    } else {
                        ARRAY_LENGTH
                    },
                    dst: 24,
                    lhs: if field.is_some() { 16 } else { 0 },
                    rhs: 0,
                },
                // Failure after a successful heap mutation must retain that write.
                Operation {
                    opcode: COPY_BOOL,
                    dst: 40,
                    lhs: 44,
                    rhs: 0,
                },
            ]);
            // Short storage accessors can end at a call or return before four operations.
            let store = *code.operation(1).unwrap();
            let load = *code.operation(2).unwrap();
            let mut variants = vec![code, simple_code(&[load]), simple_code(&[store, load])];
            // Test real reuse and invalidation by partial receiver/index aliases.
            let mut repeated = simple_code(&[store, load, Operation { dst: 24, ..load }]);
            if let Some(field) = field {
                repeated.fields = vec![*field].into_boxed_slice();
            }
            variants.push(repeated);
            if field.is_none() {
                for dst in [1, 5] {
                    variants.push(simple_code(&[store, Operation { dst, ..load }, load]));
                }
            }
            if kind == 7 {
                // Reads of zero-initialized non-null references must trap even
                // without a preceding store. This also exercises NON_NULL flags.
                variants.push(simple_code(&[
                    Operation {
                        opcode: IMMEDIATE32,
                        dst: 32,
                        lhs: 123,
                        rhs: 0,
                    },
                    Operation {
                        opcode: (get + 7) | if field.is_none() { NON_NULL } else { 0 },
                        dst: 16,
                        lhs: 0,
                        rhs: if field.is_some() { 0 } else { 4 },
                    },
                    Operation {
                        opcode: COPY32,
                        dst: 24,
                        lhs: 16,
                        rhs: 0,
                    },
                    Operation {
                        opcode: COPY_BOOL,
                        dst: 40,
                        lhs: 44,
                        rhs: 0,
                    },
                ]));
            }
            let wrong = heap
                .reserve(AllocationRequest {
                    block_bytes: 32,
                    type_id: 0,
                })
                .unwrap()
                .unwrap();
            let wrong = heap.commit(wrong).unwrap();
            let small = heap
                .reserve(AllocationRequest {
                    block_bytes: 16,
                    type_id: type_id as u32,
                })
                .unwrap()
                .unwrap();
            let small = heap.commit(small).unwrap();
            if field.is_none() {
                heap.write_payload(small, 0, &2_i32.to_le_bytes()).unwrap();
            }
            let initial = heap_bytes(&heap);
            for code in variants {
                let length = (0..5).take_while(|i| code.operation(*i).is_some()).count();
                let compiled = native(&code, length);
                assert!(compiled.has_heap);
                for scenario in 0..19 {
                    let mut input = [0; 64];
                    let mut receiver_bits = receiver.to_bits();
                    let mut stored = value;
                    let mut index = 0_i32;
                    match scenario {
                        1 => receiver_bits = 0,
                        2 => receiver_bits = Ref32::image(0).unwrap().to_bits(),
                        3 => receiver_bits = Ref32::external(1).unwrap().to_bits(),
                        4 => receiver_bits = Ref32::reserved(1).unwrap().to_bits(),
                        5 => receiver_bits = Ref32::managed(9).unwrap().to_bits(),
                        6 => receiver_bits = Ref32::managed(4008).unwrap().to_bits(),
                        7 => index = -1,
                        8 => index = 2,
                        9 => index = i32::MAX,
                        10 => stored = 2,
                        11 => stored = 65536,
                        12 => stored = 0,
                        17 => receiver_bits = wrong.to_bits(),
                        18 => receiver_bits = small.to_bits(),
                        13 => stored = Ref32::external(1).unwrap().to_bits() as u64,
                        _ => {}
                    }
                    input[..4].copy_from_slice(&receiver_bits.to_le_bytes());
                    input[4..8].copy_from_slice(&index.to_le_bytes());
                    input[8..16].copy_from_slice(&stored.to_le_bytes());
                    input[44..48]
                        .copy_from_slice(&(if scenario == 14 { 2_u32 } else { 1 }).to_le_bytes());
                    // Exercise every partial prefix and both limiting counters.
                    for cut in 0..=length as u64 {
                        for (limit, headroom) in [(cut, u64::MAX), (u64::MAX, cut)] {
                            let clone_heap = || {
                                let mut reader =
                                    Reader::new(&initial, 1024 * 1024, 1024 * 1024).unwrap();
                                let mut heap = Heap::read(&mut reader).unwrap();
                                reader.finish().unwrap();
                                if scenario == 15 {
                                    assert!(heap.free(receiver).unwrap());
                                }
                                if scenario == 16 && field.is_none() {
                                    heap.write_payload(receiver, 0, &(-1_i32).to_le_bytes())
                                        .unwrap();
                                }
                                heap
                            };
                            let mut a = clone_heap();
                            let mut b = clone_heap();
                            let mut arena_a = backed_arena(64);
                            let mut arena_b = backed_arena(64);
                            let reservation = FrameReservation {
                                base: 0,
                                byte_len: 64,
                            };
                            let mut fa = arena_a.prepared_frame(reservation).unwrap();
                            let mut fb = arena_b.prepared_frame(reservation).unwrap();
                            fa.jit_bytes().copy_from_slice(&input);
                            fb.jit_bytes().copy_from_slice(&input);
                            let expected = execute_run(
                                &code,
                                &mut fa,
                                0,
                                0,
                                length,
                                RunBudget { limit, headroom },
                                |op, frame| execute_heap(op, frame, &image, &mut a),
                            );
                            let actual = if limit.min(headroom) >= length as u64 {
                                compiled.execute(
                                    &mut fb,
                                    0,
                                    Some(HeapAccess {
                                        image: &image,
                                        heap: &mut b,
                                    }),
                                )
                            } else {
                                execute_run(
                                    &code,
                                    &mut fb,
                                    0,
                                    0,
                                    length,
                                    RunBudget { limit, headroom },
                                    |op, frame| execute_heap(op, frame, &image, &mut b),
                                )
                            };
                            assert_eq!(
                                signature(&expected),
                                signature(&actual),
                                "kind={kind} scenario={scenario} quota={quota}"
                            );
                            assert_eq!(fa.jit_bytes(), fb.jit_bytes());
                            assert_eq!(heap_bytes(&a), heap_bytes(&b));
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn array_windows_follow_aliases_eviction_and_receiver_reuse() {
    use crate::execution::{
        heap::{AllocationRequest, Heap},
        layout::RuntimeTypeLayout,
        machine::prepared_execution::execute_heap,
    };
    let (artifact, _) = fixtures::primitive_array_roundtrip_cases().remove(0);
    let image = ExecutionImage::admit(artifact, fixtures::profile()).unwrap();
    let type_id = (0..image.type_count())
        .find(|&id| {
            matches!(
                image.type_layout(image.type_key(id).unwrap()),
                Some(RuntimeTypeLayout::Array { .. })
            )
        })
        .unwrap() as u32;
    let load = |lhs, dst| Operation {
        opcode: ARRAY_LOAD + 1,
        dst,
        lhs,
        rhs: 16,
    };
    let ops = [
        load(0, 24),
        load(4, 28),
        Operation {
            opcode: ARRAY_STORE + 1,
            dst: 20,
            lhs: 12,
            rhs: 16,
        },
        load(0, 32),
        load(8, 36),
        load(0, 40),
        load(4, 44),
        Operation {
            opcode: ARRAY_LENGTH,
            dst: 48,
            lhs: 0,
            rhs: 0,
        },
        Operation {
            rhs: 52,
            ..load(0, 56)
        },
    ];
    let code = simple_code(&ops);
    let compiled = native(&code, ops.len());
    // Each invocation has identical receiver bits but different bounds.
    for length in [2_i32, 1, 3] {
        let run = |native: bool| {
            let mut heap = Heap::new(&image.storage_plan()).unwrap();
            let mut arena = backed_arena(64);
            let mut frame = arena
                .prepared_frame(FrameReservation {
                    base: 0,
                    byte_len: 64,
                })
                .unwrap();
            frame.jit_bytes().fill(0);
            for slot in [0_u32, 4, 8] {
                let reservation = heap
                    .reserve(AllocationRequest {
                        block_bytes: 64,
                        type_id,
                    })
                    .unwrap()
                    .unwrap();
                let array = heap.commit(reservation).unwrap();
                heap.write_payload(array, 0, &length.to_le_bytes()).unwrap();
                heap.write_payload(array, 8, &(slot + 7).to_le_bytes())
                    .unwrap();
                frame.write(slot, array.to_bits().to_le_bytes()).unwrap();
            }
            frame.write(12, frame.read::<4>(0).unwrap()).unwrap();
            frame.write(20, 77_u32.to_le_bytes()).unwrap();
            frame.write(52, 1_u32.to_le_bytes()).unwrap();
            let result = if native {
                compiled.execute(
                    &mut frame,
                    0,
                    Some(HeapAccess {
                        image: &image,
                        heap: &mut heap,
                    }),
                )
            } else {
                execute_run(
                    &code,
                    &mut frame,
                    0,
                    0,
                    ops.len(),
                    RunBudget {
                        limit: u64::MAX,
                        headroom: u64::MAX,
                    },
                    |op, frame| execute_heap(op, frame, &image, &mut heap),
                )
            };
            assert_eq!(frame.read::<4>(32).unwrap(), 77_u32.to_le_bytes());
            assert_eq!(frame.read::<4>(48).unwrap(), length.to_le_bytes());
            assert_eq!(matches!(result.end, RunEnd::Failure(_)), length == 1);
            (
                signature(&result),
                frame.jit_bytes().to_vec(),
                heap_bytes(&heap),
            )
        };
        assert_eq!(run(false), run(true));
    }
}

#[test]
fn type_tests_and_casts_match_reference_at_every_cut() {
    for wrong in [false, true] {
        for test in [false, true] {
            for nullable in [false, true] {
                let image = ExecutionImage::admit(
                    fixtures::array_root_cast_artifact(wrong, test, nullable),
                    fixtures::profile(),
                )
                .unwrap();
                let owner = image
                    .code()
                    .jit
                    .get_or_init(|| Arc::new(JitState::default()));
                let block = image.block(2).unwrap();
                let key = block.code_start;
                assert_eq!(
                    image.code().operation(key).unwrap().opcode,
                    if nullable { CAST } else { CAST_NONNULL }
                );
                assert_eq!(
                    image.code().operation(key + 1).unwrap().opcode,
                    if test { IS_TYPE } else { CAST_NONNULL }
                );
                let plan = lower::Plan::read(image.code(), key, block.instruction_count).unwrap();
                let compiled = lower::compile(plan, Reservation::acquire().unwrap()).unwrap();
                owner.slots[owner.claim(key).unwrap()]
                    .native
                    .set(Arc::new(compiled))
                    .unwrap();
                for limit in 0..=12 {
                    let mut a = Machine::new_untraced(image.clone()).unwrap();
                    let mut b = Machine::new_untraced(image.clone()).unwrap();
                    a.use_reference_execution();
                    b.jit_enabled = true;
                    a.start(&[]).unwrap();
                    b.start(&[]).unwrap();
                    for cut in [limit, 1, 128, 128, 128] {
                        let x = a.run_slice_with_retirement_limit(1024, 8, cut).unwrap();
                        let y = b.run_slice_with_retirement_limit(1024, 8, cut).unwrap();
                        assert_eq!(x, y);
                        assert!(
                            checkpoint(&a) == checkpoint(&b),
                            "limit={limit} wrong={wrong} test={test} nullable={nullable}"
                        );
                        if x.is_terminal() {
                            break;
                        }
                    }
                }
                assert!(statistics(image.code()).hits > 0);
            }
        }
    }
}
