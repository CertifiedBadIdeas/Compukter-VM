use std::sync::Arc;

use crate::{
    artifact::{
        Block, BlockId, ByteRange, Capability, Constant, DecodedCode, Export, Field, Function,
        FunctionId, Import, Instruction, ModuleId, NominalType, SwitchCase, TypeId, Utf16LiteralId,
        ValueType,
    },
    verify_artifact, ArtifactLimits, VerifiedArtifact,
};

use super::{
    error::Outcome,
    image::{AdmittedReference, ExecutionImage, ExecutionProfile},
    machine::Machine,
    value::{EntryArgument, Ref32, RuntimeValue},
    TypeKey,
};

pub(super) fn started(artifact: VerifiedArtifact, args: &[EntryArgument]) -> Machine {
    started_with_arguments_and_profile(artifact, profile(), args)
}

pub(super) fn started_with_profile(
    artifact: VerifiedArtifact,
    profile: ExecutionProfile,
) -> Machine {
    started_with_arguments_and_profile(artifact, profile, &[])
}

fn started_with_arguments_and_profile(
    artifact: VerifiedArtifact,
    profile: ExecutionProfile,
    args: &[EntryArgument],
) -> Machine {
    let image = ExecutionImage::admit(artifact, profile).unwrap();
    let mut machine = Machine::new(image).unwrap();
    machine.start(args).unwrap();
    machine
}

pub(super) fn started_zero_arg(artifact: VerifiedArtifact) -> Machine {
    started(artifact, &[])
}

pub(super) fn started_zero_arg_untraced(artifact: VerifiedArtifact) -> Machine {
    started_untraced(artifact, &[])
}

pub(super) fn started_untraced(artifact: VerifiedArtifact, args: &[EntryArgument]) -> Machine {
    let image = ExecutionImage::admit(artifact, profile()).unwrap();
    let mut machine = Machine::new_untraced(image).unwrap();
    machine.start(args).unwrap();
    machine
}

pub(crate) fn nested_call_artifact() -> VerifiedArtifact {
    nested_call_program(false)
}

pub(crate) fn nested_fault_artifact() -> VerifiedArtifact {
    nested_call_program(true)
}

fn nested_call_program(fault: bool) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let i32_type = primitive(1);
        artifact.modules[0].types = vec![
            function_type(i32_type, Vec::new()),
            function_type(i32_type, vec![i32_type]),
            function_type(i32_type, vec![i32_type, i32_type]),
        ];
        artifact.modules[0].declared_types = 3;
        artifact.modules[0].constants = vec![Constant::I32(20), Constant::I32(22)];
        artifact.modules[0].functions = vec![
            function(0, 0, vec![i32_type], 0),
            function(1, 1, vec![i32_type, i32_type], 1),
            function(2, 2, vec![i32_type, i32_type], 2),
        ];
        artifact.modules[0].declared_functions = 3;
        let programs = vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::CallDirect {
                    dst: 0,
                    function_ref: 1,
                    args: Box::new([0]),
                },
                Instruction::Return { value: 0 },
            ],
            vec![
                Instruction::Const {
                    dst: 1,
                    constant: 1,
                },
                Instruction::CallDirect {
                    dst: 0,
                    function_ref: 2,
                    args: Box::new([0, 1]),
                },
                Instruction::Return { value: 0 },
            ],
            if fault {
                vec![Instruction::Unreachable]
            } else {
                vec![
                    Instruction::Add {
                        form: 1,
                        dst: 0,
                        lhs: 0,
                        rhs: 1,
                    },
                    Instruction::Return { value: 0 },
                ]
            },
        ];
        install_function_blocks(artifact, programs);
        configure_stack(artifact, 2, 3);
    })
}

pub(super) fn dynamic_dispatch_artifact() -> VerifiedArtifact {
    dispatch_fixture(DispatchProbe::Original)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum DispatchProbe {
    Original,
    Interface,
    Virtual,
    Override,
    #[cfg(feature = "baseline-jit")]
    Third,
}

pub(super) fn dispatch_fixture(probe: DispatchProbe) -> VerifiedArtifact {
    dispatch_chain(probe, 0, false)
}

pub(super) fn dispatch_chain(probe: DispatchProbe, wrappers: u32, split: bool) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let i32_type = primitive(1);
        let reference = |ty| ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(ty),
        };
        artifact.modules[0].types = vec![
            function_type(i32_type, Vec::new()),
            function_type(i32_type, vec![reference(5)]),
            function_type(i32_type, vec![reference(6)]),
            function_type(i32_type, vec![reference(7)]),
            function_type(i32_type, vec![reference(8)]),
            NominalType::Class {
                flags: 0,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(u32::MAX),
                interfaces: Vec::new(),
                field_start: 0,
                field_count: 0,
                method_start: 1,
                method_count: 1,
                initializer: None,
            },
            NominalType::Class {
                flags: 2,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(5),
                interfaces: Vec::new(),
                field_start: 0,
                field_count: 0,
                method_start: 2,
                method_count: 1,
                initializer: None,
            },
            NominalType::Interface {
                flags: 0,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(u32::MAX),
                interfaces: Vec::new(),
                method_start: 3,
                method_count: 1,
            },
            NominalType::Class {
                flags: 2,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(u32::MAX),
                interfaces: vec![TypeId(7)],
                field_start: 0,
                field_count: 0,
                method_start: 4,
                method_count: 1,
                initializer: None,
            },
        ];
        artifact.modules[0].declared_types = 9;
        artifact.modules[0].constants =
            vec![Constant::I32(10), Constant::I32(20), Constant::I32(22)];
        let first = match probe {
            #[cfg(feature = "baseline-jit")]
            DispatchProbe::Third => reference(5),
            DispatchProbe::Override => reference(5),
            _ => reference(6),
        };
        artifact.modules[0].functions = vec![
            Function {
                block_count: 3,
                ..function(
                    0,
                    0,
                    vec![first, reference(8), i32_type, i32_type, i32_type],
                    0,
                )
            },
            Function {
                owner: TypeId(5),
                flags: 1 << 2,
                ..function(1, 1, vec![reference(5), i32_type], 3)
            },
            Function {
                owner: TypeId(6),
                flags: 1 << 2,
                ..function(2, 1, vec![reference(6), i32_type], 4)
            },
            Function {
                owner: TypeId(7),
                flags: 1 << 3,
                block_count: 0,
                first_block: BlockId(0),
                ..function(3, 1, vec![reference(7)], 0)
            },
            Function {
                owner: TypeId(8),
                flags: 1 << 2,
                ..function(4, 1, vec![reference(8), i32_type], 5)
            },
        ];
        artifact.modules[0].declared_functions = 5;
        let mut programs = vec![
            (
                0,
                vec![
                    Instruction::NewObject {
                        dst: 0,
                        type_ref: 6,
                    },
                    Instruction::Jump { target: 1 },
                ],
            ),
            (
                0,
                vec![
                    Instruction::NewObject {
                        dst: 1,
                        type_ref: 8,
                    },
                    Instruction::Jump { target: 2 },
                ],
            ),
            (
                0,
                vec![
                    Instruction::CallVirtual {
                        dst: 2,
                        function_ref: 1,
                        args: Box::new([0]),
                    },
                    Instruction::CallInterface {
                        dst: 3,
                        function_ref: 3,
                        args: Box::new([1]),
                    },
                    Instruction::Add {
                        form: 1,
                        dst: 4,
                        lhs: 2,
                        rhs: 3,
                    },
                    Instruction::Return { value: 4 },
                ],
            ),
            (
                1,
                vec![
                    Instruction::Const {
                        dst: 1,
                        constant: 0,
                    },
                    Instruction::Return { value: 1 },
                ],
            ),
            (
                2,
                vec![
                    Instruction::Const {
                        dst: 1,
                        constant: 1,
                    },
                    Instruction::Return { value: 1 },
                ],
            ),
            (
                4,
                vec![
                    Instruction::Const {
                        dst: 1,
                        constant: 2,
                    },
                    Instruction::Return { value: 1 },
                ],
            ),
        ];
        if probe != DispatchProbe::Original {
            // The first call establishes stack depth. The second has a
            // supported prefix and suffix so execution can enter a region.
            if probe != DispatchProbe::Interface {
                programs[2].1.swap(0, 1);
            }
            programs[2].1.insert(1, Instruction::Nop);
        }
        if wrappers != 0 {
            // Call twice so the first invocation establishes the stack high-water mark.
            let (src, signature, receiver) = match probe {
                DispatchProbe::Interface => (1, 4, reference(8)),
                DispatchProbe::Virtual => (0, 2, reference(6)),
                #[cfg(feature = "baseline-jit")]
                DispatchProbe::Third => (0, 1, reference(5)),
                DispatchProbe::Override => (0, 1, reference(5)),
                _ => unreachable!(),
            };
            let mut target = std::mem::replace(&mut programs[2].1[2], Instruction::Nop);
            if let Instruction::CallInterface { dst, args, .. }
            | Instruction::CallVirtual { dst, args, .. } = &mut target
            {
                *dst = 1;
                args[0] = 0;
            } else {
                unreachable!()
            }
            for n in 0..wrappers {
                let mut registers = vec![receiver, i32_type];
                let mut body = vec![target];
                if wrappers == 2 && n == 1 {
                    // A wide value forces the ordinary materialized-frame
                    // path, including a dispatch miss in the child block.
                    registers.push(primitive(2));
                    artifact.modules[0].constants.push(Constant::I64(19));
                    body.push(Instruction::Const {
                        dst: 2,
                        constant: 3,
                    });
                }
                body.push(Instruction::Return { value: 1 });
                artifact.modules[0]
                    .functions
                    .push(function(signature, 1, registers, 6 + n));
                programs.push((5 + n, body));
                target = Instruction::CallDirect {
                    dst: 1,
                    function_ref: 5 + n,
                    args: Box::new([0]),
                };
            }
            artifact.modules[0].declared_functions += wrappers;
            for (pc, dst) in [(0, 2), (2, 3)] {
                programs[2].1[pc] = Instruction::CallDirect {
                    dst,
                    function_ref: 4 + wrappers,
                    args: Box::new([src]),
                };
            }
        }
        #[cfg(feature = "baseline-jit")]
        if probe == DispatchProbe::Third {
            // Different result layout and instruction count from both
            // earlier implementations of the same declaration.
            let module = &mut artifact.modules[0];
            let method = module.declared_functions;
            module.types.push(NominalType::Class {
                flags: 2,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(5),
                interfaces: Vec::new(),
                field_start: 0,
                field_count: 0,
                method_start: method,
                method_count: 1,
                initializer: None,
            });
            module
                .types
                .push(function_type(i32_type, vec![reference(9)]));
            module.declared_types += 2;
            module.functions.push(Function {
                owner: TypeId(9),
                flags: 1 << 2,
                ..function(10, 1, vec![reference(9), i32_type, i32_type], 6 + wrappers)
            });
            module.declared_functions += 1;
            programs[0].1[0] = Instruction::NewObject {
                dst: 0,
                type_ref: 9,
            };
            programs.push((
                method,
                vec![
                    Instruction::Const {
                        dst: 1,
                        constant: 1,
                    },
                    Instruction::Add {
                        form: 1,
                        dst: 2,
                        lhs: 1,
                        rhs: 1,
                    },
                    Instruction::Return { value: 2 },
                ],
            ));
        }
        if split {
            // The second call now starts an unpaid successor. When it wraps
            // another dispatch, a miss must also publish the active child.
            let tail = programs[2].1.split_off(2);
            programs[2].1.push(Instruction::Jump { target: 3 });
            programs.insert(3, (0, tail));
            artifact.modules[0].functions[0].block_count += 1;
            for function in &mut artifact.modules[0].functions[1..] {
                if function.block_count != 0 {
                    function.first_block.0 += 1;
                }
            }
        }
        install_owned_blocks(
            artifact,
            programs
                .into_iter()
                .map(|(owner, code)| (FunctionId(owner), code))
                .collect(),
        );
        configure_stack(artifact, 5, 2 + wrappers);
    })
}

pub(super) fn suspend_value_call_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let i32_type = primitive(1);
        artifact.header.semantic_features = 0b10;
        artifact.modules[0].types = vec![
            NominalType::Function {
                name: 1,
                flags: 1,
                result: i32_type,
                parameters: Vec::new(),
            },
            NominalType::Function {
                name: 1,
                flags: 1,
                result: i32_type,
                parameters: Vec::new(),
            },
        ];
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].constants = vec![Constant::I32(42)];
        let mut entry = function(0, 0, vec![i32_type], 0);
        entry.flags = 1;
        entry.block_count = 2;
        let mut child = function(1, 0, vec![i32_type], 2);
        child.flags = 1;
        artifact.modules[0].functions = vec![entry, child];
        artifact.modules[0].declared_functions = 2;
        let programs = [
            (
                FunctionId(0),
                vec![Instruction::CallSuspend {
                    dst: 0,
                    function_ref: 1,
                    args: Box::new([]),
                    resume_block: 1,
                }],
            ),
            (FunctionId(0), vec![Instruction::Return { value: 0 }]),
            (
                FunctionId(1),
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: 0,
                    },
                    Instruction::Return { value: 0 },
                ],
            ),
        ];
        let mut maximum_block_cost = 0;
        artifact.modules[0].blocks.clear();
        artifact.modules[0].code.clear();
        for (block_id, (owner, instructions)) in programs.into_iter().enumerate() {
            let fixed_cost = instructions
                .iter()
                .map(|instruction| instruction.fixed_cost().unwrap())
                .sum();
            maximum_block_cost = maximum_block_cost.max(fixed_cost);
            artifact.modules[0].blocks.push(Block {
                owner_function: owner,
                code_record: BlockId(block_id as u32),
                instruction_count: instructions.len() as u32,
                declared_fixed_cost: fixed_cost,
                flags: 1,
            });
            artifact.modules[0].code.push(DecodedCode {
                bytes: ByteRange { start: 0, end: 0 },
                instructions: instructions.into_boxed_slice(),
                fixed_cost,
            });
        }
        artifact.manifest.maximum_block_cost = maximum_block_cost;
        artifact.manifest.minimum_slice_cost = maximum_block_cost;
        configure_stack(artifact, 1, 2);
    })
}

pub(super) fn task_spawn_join_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let unit_type = primitive(0);
        let i32_type = primitive(1);
        artifact.header.runtime_major = 1;
        artifact.header.runtime_minor = 1;
        artifact.header.semantic_features = 0b10;
        artifact.manifest.maximum_coroutines = 2;
        artifact.modules[0].types = vec![
            NominalType::Function {
                name: 1,
                flags: 1,
                result: i32_type,
                parameters: Vec::new(),
            },
            NominalType::Function {
                name: 1,
                flags: 1,
                result: unit_type,
                parameters: Vec::new(),
            },
        ];
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].constants = vec![Constant::I32(42)];
        let mut entry = function(0, 0, vec![i32_type, i32_type], 0);
        entry.flags = 1;
        entry.block_count = 2;
        let mut child = function(1, 0, Vec::new(), 2);
        child.flags = 1;
        artifact.modules[0].functions = vec![entry, child];
        artifact.modules[0].declared_functions = 2;
        let programs = vec![
            vec![
                Instruction::CoroutineSpawn {
                    dst: 0,
                    function_ref: 1,
                    args: Box::new([]),
                },
                Instruction::CoroutineJoin {
                    dst: u16::MAX,
                    coroutine: 0,
                    resume_block: 1,
                },
            ],
            vec![
                Instruction::Const {
                    dst: 1,
                    constant: 0,
                },
                Instruction::Return { value: 1 },
            ],
            vec![Instruction::Return { value: u16::MAX }],
        ];
        let owners = [FunctionId(0), FunctionId(0), FunctionId(1)];
        let mut maximum_block_cost = 0;
        artifact.modules[0].blocks.clear();
        artifact.modules[0].code.clear();
        for (block_id, (owner, instructions)) in owners.into_iter().zip(programs).enumerate() {
            let fixed_cost = instructions
                .iter()
                .map(|instruction| instruction.fixed_cost().unwrap())
                .sum();
            maximum_block_cost = maximum_block_cost.max(fixed_cost);
            artifact.modules[0].blocks.push(Block {
                owner_function: owner,
                code_record: BlockId(block_id as u32),
                instruction_count: instructions.len() as u32,
                declared_fixed_cost: fixed_cost,
                flags: 0,
            });
            artifact.modules[0].code.push(DecodedCode {
                bytes: ByteRange { start: 0, end: 0 },
                instructions: instructions.into_boxed_slice(),
                fixed_cost,
            });
        }
        artifact.manifest.maximum_block_cost = maximum_block_cost;
        artifact.manifest.minimum_slice_cost = maximum_block_cost;
        configure_stack(artifact, 2, 2);
    })
}

pub(super) fn channel_handoff_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let unit_type = primitive(0);
        let i32_type = primitive(1);
        artifact.header.runtime_major = 1;
        artifact.header.runtime_minor = 2;
        artifact.header.semantic_features = 0b1_0010;
        artifact.manifest.maximum_coroutines = 2;
        artifact.manifest.maximum_channels = 1;
        artifact.manifest.maximum_channel_values = 1;
        artifact.modules[0].types = vec![
            NominalType::Function {
                name: 1,
                flags: 1,
                result: i32_type,
                parameters: Vec::new(),
            },
            NominalType::Function {
                name: 1,
                flags: 1,
                result: unit_type,
                parameters: vec![i32_type],
            },
        ];
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].constants = vec![Constant::I32(1), Constant::I32(42)];
        let mut entry = function(0, 0, vec![i32_type, i32_type, i32_type, i32_type], 0);
        entry.flags = 1;
        entry.block_count = 2;
        let mut sender = function(1, 1, vec![i32_type, i32_type], 2);
        sender.flags = 1;
        sender.block_count = 2;
        artifact.modules[0].functions = vec![entry, sender];
        artifact.modules[0].declared_functions = 2;
        let programs = vec![
            (
                FunctionId(0),
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: 0,
                    },
                    Instruction::ChannelCreate {
                        dst: 1,
                        capacity: 0,
                    },
                    Instruction::CoroutineSpawn {
                        dst: 2,
                        function_ref: 1,
                        args: Box::new([1]),
                    },
                    Instruction::ChannelReceive {
                        dst: 3,
                        channel: 1,
                        resume_block: 1,
                    },
                ],
            ),
            (FunctionId(0), vec![Instruction::Return { value: 3 }]),
            (
                FunctionId(1),
                vec![
                    Instruction::Const {
                        dst: 1,
                        constant: 1,
                    },
                    Instruction::ChannelSend {
                        channel: 0,
                        value: 1,
                        resume_block: 3,
                    },
                ],
            ),
            (FunctionId(1), vec![Instruction::Return { value: u16::MAX }]),
        ];
        let mut maximum_block_cost = 0;
        artifact.modules[0].blocks.clear();
        artifact.modules[0].code.clear();
        for (block_id, (owner, instructions)) in programs.into_iter().enumerate() {
            let fixed_cost = instructions
                .iter()
                .map(|instruction| instruction.fixed_cost().unwrap())
                .sum();
            maximum_block_cost = maximum_block_cost.max(fixed_cost);
            artifact.modules[0].blocks.push(Block {
                owner_function: owner,
                code_record: BlockId(block_id as u32),
                instruction_count: instructions.len() as u32,
                declared_fixed_cost: fixed_cost,
                flags: 0,
            });
            artifact.modules[0].code.push(DecodedCode {
                bytes: ByteRange { start: 0, end: 0 },
                instructions: instructions.into_boxed_slice(),
                fixed_cost,
            });
        }
        artifact.manifest.maximum_block_cost = maximum_block_cost;
        artifact.manifest.minimum_slice_cost = maximum_block_cost;
        configure_stack(artifact, 2, 2);
    })
}

pub(crate) fn two_task_host_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let unit_type = primitive(0);
        let i32_type = primitive(1);
        artifact.header.runtime_major = 1;
        artifact.header.runtime_minor = 1;
        artifact.header.semantic_features = 0b110;
        artifact.manifest.maximum_coroutines = 3;
        artifact.manifest.maximum_host_requests = 2;
        artifact.manifest.required_capabilities = 1;
        artifact.capabilities.push(Capability {
            namespace: 0,
            name: 1,
            abi_major: 1,
            minimum_abi_minor: 0,
            flags: 1,
            operation_count: 2,
        });
        artifact.modules[0].types = (0..3)
            .map(|_| NominalType::Function {
                name: 1,
                flags: 1,
                result: unit_type,
                parameters: Vec::new(),
            })
            .collect();
        artifact.modules[0].declared_types = 3;
        let mut root = function(0, 0, vec![i32_type, i32_type], 0);
        root.flags = 1;
        root.block_count = 3;
        let mut reader = function(1, 0, vec![i32_type], 3);
        reader.flags = 1;
        reader.block_count = 2;
        let mut writer = function(2, 0, Vec::new(), 5);
        writer.flags = 1;
        writer.block_count = 2;
        artifact.modules[0].functions = vec![root, reader, writer];
        artifact.modules[0].declared_functions = 3;
        let programs = vec![
            (
                FunctionId(0),
                vec![
                    Instruction::CoroutineSpawn {
                        dst: 0,
                        function_ref: 1,
                        args: Box::new([]),
                    },
                    Instruction::CoroutineSpawn {
                        dst: 1,
                        function_ref: 2,
                        args: Box::new([]),
                    },
                    Instruction::CoroutineJoin {
                        dst: u16::MAX,
                        coroutine: 0,
                        resume_block: 1,
                    },
                ],
            ),
            (
                FunctionId(0),
                vec![Instruction::CoroutineJoin {
                    dst: u16::MAX,
                    coroutine: 1,
                    resume_block: 2,
                }],
            ),
            (FunctionId(0), vec![Instruction::Return { value: u16::MAX }]),
            (
                FunctionId(1),
                vec![Instruction::CapabilityCallAsync {
                    dst: 0,
                    capability: 0,
                    operation: 0,
                    args: Box::new([]),
                    resume_block: 4,
                }],
            ),
            (FunctionId(1), vec![Instruction::Return { value: u16::MAX }]),
            (
                FunctionId(2),
                vec![Instruction::CapabilityCallAsync {
                    dst: u16::MAX,
                    capability: 0,
                    operation: 1,
                    args: Box::new([]),
                    resume_block: 6,
                }],
            ),
            (FunctionId(2), vec![Instruction::Return { value: u16::MAX }]),
        ];
        let mut maximum_block_cost = 0;
        artifact.modules[0].blocks.clear();
        artifact.modules[0].code.clear();
        for (block_id, (owner, instructions)) in programs.into_iter().enumerate() {
            let fixed_cost = instructions
                .iter()
                .map(|instruction| instruction.fixed_cost().unwrap())
                .sum();
            maximum_block_cost = maximum_block_cost.max(fixed_cost);
            artifact.modules[0].blocks.push(Block {
                owner_function: owner,
                code_record: BlockId(block_id as u32),
                instruction_count: instructions.len() as u32,
                declared_fixed_cost: fixed_cost,
                flags: 0,
            });
            artifact.modules[0].code.push(DecodedCode {
                bytes: ByteRange { start: 0, end: 0 },
                instructions: instructions.into_boxed_slice(),
                fixed_cost,
            });
        }
        artifact.manifest.maximum_block_cost = maximum_block_cost;
        artifact.manifest.minimum_slice_cost = maximum_block_cost;
        artifact.manifest.maximum_call_depth = 1;
        artifact.manifest.required_stack_bytes = 16;
    })
}

pub(crate) fn redstone_wait_and_external_request_artifact() -> VerifiedArtifact {
    internal_wait_and_external_request_artifact(b"redstone", 1, 8, 1, Some(0), true, false)
}

pub(crate) fn external_request_then_redstone_wait_artifact() -> VerifiedArtifact {
    internal_wait_and_external_request_artifact(b"redstone", 1, 8, 1, Some(0), false, false)
}

pub(crate) fn external_request_then_terminal_wait_artifact() -> VerifiedArtifact {
    internal_wait_and_external_request_artifact(b"terminal", 2, 14, 3, None, false, false)
}

pub(crate) fn external_prefix_internal_and_fresh_request_artifact() -> VerifiedArtifact {
    let base = external_request_then_terminal_wait_artifact();
    let mut artifact = crate::decode::records::decode_artifact(
        base.decoded().bytes.clone(),
        &ArtifactLimits::default(),
    )
    .unwrap();
    let module = &mut artifact.modules[0];
    *module.code[0].instructions.last_mut().unwrap() = Instruction::CapabilityCallAsync {
        dst: u16::MAX,
        capability: 0,
        operation: 0,
        args: Box::new([]),
        resume_block: 1,
    };
    let cost = module.code[0]
        .instructions
        .iter()
        .map(|instruction| instruction.fixed_cost().unwrap())
        .sum();
    module.code[0].fixed_cost = cost;
    module.blocks[0].declared_fixed_cost = cost;
    artifact.manifest.maximum_host_requests = 3;
    artifact.manifest.maximum_block_cost = artifact.manifest.maximum_block_cost.max(cost);
    artifact.manifest.minimum_slice_cost = artifact.manifest.maximum_block_cost;
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(crate) fn raw_terminal_wait_and_external_request_artifact() -> VerifiedArtifact {
    internal_wait_and_external_request_artifact(b"terminal", 2, 14, 3, None, true, false)
}

pub(crate) fn raw_terminal_wait_and_delayed_external_request_artifact() -> VerifiedArtifact {
    internal_wait_and_external_request_artifact(b"terminal", 2, 14, 3, None, true, true)
}

fn internal_wait_and_external_request_artifact(
    internal_name: &[u8],
    internal_abi_major: u16,
    internal_operation_count: u32,
    internal_operation: u32,
    argument: Option<i32>,
    waiter_first: bool,
    delay_caller: bool,
) -> VerifiedArtifact {
    let mut decoded = crate::decode::records::decode_artifact(
        Arc::from(crate::test_support::minimal_vector()),
        &ArtifactLimits::default(),
    )
    .unwrap();
    let mut bytes = decoded.bytes.to_vec();
    decoded.modules[0].strings = [b"app".as_slice(), b"compukter", b"entry", internal_name]
        .into_iter()
        .map(|value| {
            let start = bytes.len();
            bytes.extend_from_slice(value);
            ByteRange {
                start,
                end: bytes.len(),
            }
        })
        .collect();
    decoded.bytes = Arc::from(bytes);
    let unit_type = primitive(0);
    let i32_type = primitive(1);
    decoded.header.runtime_major = 1;
    decoded.header.runtime_minor = 1;
    decoded.header.semantic_features = 0b110;
    decoded.manifest.maximum_coroutines = 3;
    decoded.manifest.maximum_host_requests = 2;
    decoded.manifest.required_capabilities = 2;
    decoded.capabilities = vec![
        Capability {
            namespace: 0,
            name: 2,
            abi_major: 1,
            minimum_abi_minor: 0,
            flags: 1,
            operation_count: 1,
        },
        Capability {
            namespace: 1,
            name: 3,
            abi_major: internal_abi_major,
            minimum_abi_minor: 0,
            flags: 1,
            operation_count: internal_operation_count,
        },
    ];
    decoded.modules[0].types = (0..3)
        .map(|_| NominalType::Function {
            name: 1,
            flags: 1,
            result: unit_type,
            parameters: Vec::new(),
        })
        .collect();
    decoded.modules[0].declared_types = 3;
    decoded.modules[0].constants = argument.into_iter().map(Constant::I32).collect();
    let mut root = function(0, 0, vec![i32_type, i32_type], 0);
    root.flags = 1;
    root.block_count = 3;
    let waiter_registers = if argument.is_some() {
        vec![i32_type, i32_type]
    } else {
        vec![i32_type]
    };
    let mut waiter = function(1, 0, waiter_registers, 3);
    waiter.flags = 1;
    waiter.block_count = 2;
    let mut caller = function(2, 0, Vec::new(), 5);
    caller.flags = 1;
    caller.block_count = 2;
    decoded.modules[0].functions = vec![root, waiter, caller];
    decoded.modules[0].declared_functions = 3;
    let waiter_spawn = Instruction::CoroutineSpawn {
        dst: 0,
        function_ref: 1,
        args: Box::new([]),
    };
    let caller_spawn = Instruction::CoroutineSpawn {
        dst: 1,
        function_ref: 2,
        args: Box::new([]),
    };
    let spawns = if waiter_first {
        [waiter_spawn, caller_spawn]
    } else {
        [caller_spawn, waiter_spawn]
    };
    let [first_spawn, second_spawn] = spawns;
    let programs = vec![
        (
            FunctionId(0),
            vec![
                first_spawn,
                second_spawn,
                Instruction::CoroutineJoin {
                    dst: u16::MAX,
                    coroutine: 0,
                    resume_block: 1,
                },
            ],
        ),
        (
            FunctionId(0),
            vec![Instruction::CoroutineJoin {
                dst: u16::MAX,
                coroutine: 1,
                resume_block: 2,
            }],
        ),
        (FunctionId(0), vec![Instruction::Return { value: u16::MAX }]),
        (FunctionId(1), {
            let mut instructions = Vec::new();
            let (destination, arguments) = if argument.is_some() {
                instructions.push(Instruction::Const {
                    dst: 0,
                    constant: 0,
                });
                (1, vec![0].into_boxed_slice())
            } else {
                (0, Vec::<u16>::new().into_boxed_slice())
            };
            instructions.push(Instruction::CapabilityCallAsync {
                dst: destination,
                capability: 1,
                operation: internal_operation,
                args: arguments,
                resume_block: 4,
            });
            instructions
        }),
        (FunctionId(1), vec![Instruction::Return { value: u16::MAX }]),
        (FunctionId(2), {
            let mut work = Vec::new();
            if delay_caller {
                work.extend((0..32).map(|_| Instruction::Nop));
            }
            work.push(Instruction::CapabilityCallAsync {
                dst: u16::MAX,
                capability: 0,
                operation: 0,
                args: Box::new([]),
                resume_block: 6,
            });
            work
        }),
        (FunctionId(2), vec![Instruction::Return { value: u16::MAX }]),
    ];
    let mut maximum_block_cost = 0;
    decoded.modules[0].blocks.clear();
    decoded.modules[0].code.clear();
    for (block_id, (owner, instructions)) in programs.into_iter().enumerate() {
        let fixed_cost = instructions
            .iter()
            .map(|instruction| instruction.fixed_cost().unwrap())
            .sum();
        maximum_block_cost = maximum_block_cost.max(fixed_cost);
        decoded.modules[0].blocks.push(Block {
            owner_function: owner,
            code_record: BlockId(block_id as u32),
            instruction_count: instructions.len() as u32,
            declared_fixed_cost: fixed_cost,
            flags: 0,
        });
        decoded.modules[0].code.push(DecodedCode {
            bytes: ByteRange { start: 0, end: 0 },
            instructions: instructions.into_boxed_slice(),
            fixed_cost,
        });
    }
    decoded.manifest.maximum_block_cost = maximum_block_cost;
    decoded.manifest.minimum_slice_cost = maximum_block_cost;
    decoded.manifest.maximum_call_depth = 1;
    decoded.manifest.required_stack_bytes = 16;
    install_runtime_exception_dependencies(&mut decoded);
    let bytes = crate::test_encode::encode_artifact_rehashed(decoded).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(super) fn recursive_suspend_artifact(maximum_call_depth: u32) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let i32_type = primitive(1);
        artifact.header.semantic_features = 0b10;
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 1,
            result: primitive(0),
            parameters: Vec::new(),
        };
        artifact.modules[0].constants = vec![Constant::I32(7)];
        let function = &mut artifact.modules[0].functions[0];
        function.flags = 1;
        function.register_count = 1;
        function.values = crate::artifact::scalar_values(vec![i32_type]);
        function.block_count = 2;
        let programs = [
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::CallSuspend {
                    dst: u16::MAX,
                    function_ref: 0,
                    args: Box::new([]),
                    resume_block: 1,
                },
            ],
            vec![Instruction::Return { value: u16::MAX }],
        ];
        let mut maximum_block_cost = 0;
        artifact.modules[0].blocks.clear();
        artifact.modules[0].code.clear();
        for (block_id, instructions) in programs.into_iter().enumerate() {
            let fixed_cost = instructions
                .iter()
                .map(|instruction| instruction.fixed_cost().unwrap())
                .sum();
            maximum_block_cost = maximum_block_cost.max(fixed_cost);
            artifact.modules[0].blocks.push(Block {
                owner_function: FunctionId(0),
                code_record: BlockId(block_id as u32),
                instruction_count: instructions.len() as u32,
                declared_fixed_cost: fixed_cost,
                flags: 0,
            });
            artifact.modules[0].code.push(DecodedCode {
                bytes: ByteRange { start: 0, end: 0 },
                instructions: instructions.into_boxed_slice(),
                fixed_cost,
            });
        }
        artifact.manifest.maximum_block_cost = maximum_block_cost;
        artifact.manifest.minimum_slice_cost = maximum_block_cost;
        configure_stack(artifact, 1, maximum_call_depth);
    })
}

pub(super) fn recursive_artifact(maximum_call_depth: u32) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let i32_type = primitive(1);
        artifact.modules[0].types[0] = function_type(primitive(0), Vec::new());
        artifact.modules[0].constants = vec![Constant::I32(7)];
        artifact.modules[0].functions[0] = function(0, 0, vec![i32_type], 0);
        install_function_blocks(
            artifact,
            vec![vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::CallDirect {
                    dst: u16::MAX,
                    function_ref: 0,
                    args: Box::new([]),
                },
                Instruction::Return { value: u16::MAX },
            ]],
        );
        configure_stack(artifact, 1, maximum_call_depth);
    })
}

pub(super) fn recursive_pre_call_state() -> Box<[Option<RuntimeValue>]> {
    Box::new([Some(RuntimeValue::I32(7))])
}

pub(crate) fn two_block_artifact(first_cost: u32, second_cost: u32) -> VerifiedArtifact {
    let mut first = (0..first_cost - 1)
        .map(|_| Instruction::Nop)
        .collect::<Vec<_>>();
    first.push(Instruction::Jump { target: 1 });
    let mut second = (0..second_cost - 1)
        .map(|_| Instruction::Nop)
        .collect::<Vec<_>>();
    second.push(Instruction::Return { value: u16::MAX });
    verified_blocks(
        primitive(0),
        0,
        Vec::new(),
        Vec::new(),
        vec![(0, first), (0, second)],
        1,
    )
}

pub(crate) fn empty_loop_artifact(cost: u32) -> VerifiedArtifact {
    let mut instructions = (0..cost - 1).map(|_| Instruction::Nop).collect::<Vec<_>>();
    instructions.push(Instruction::Jump { target: 0 });
    verified_blocks(
        primitive(0),
        0,
        Vec::new(),
        Vec::new(),
        vec![(1, instructions)],
        1,
    )
}

pub(crate) fn capability_artifact(
    asynchronous: bool,
    required: bool,
    operation_count: u32,
    operation: u32,
) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        artifact.capabilities.push(crate::artifact::Capability {
            namespace: 0,
            name: 1,
            abi_major: 1,
            minimum_abi_minor: 2,
            flags: if required { 1 } else { 2 },
            operation_count,
        });
        artifact.header.semantic_features = if asynchronous { 0b110 } else { 0b100 };
        artifact.manifest.required_capabilities = u32::from(required);
        artifact.manifest.optional_capabilities = u32::from(!required);
        artifact.manifest.maximum_host_requests = 1;
        artifact.manifest.required_stack_bytes = 32;
        artifact.modules[0].functions[0].flags = u32::from(asynchronous);
        let NominalType::Function { flags, .. } = &mut artifact.modules[0].types[0] else {
            unreachable!();
        };
        *flags = u16::from(asynchronous);
        let function = &mut artifact.modules[0].functions[0];
        function.first_block = BlockId(0);
        function.block_count = if asynchronous { 2 } else { 1 };
        let call = if asynchronous {
            Instruction::CapabilityCallAsync {
                dst: u16::MAX,
                capability: 0,
                operation,
                args: Box::new([]),
                resume_block: 1,
            }
        } else {
            Instruction::CapabilityCallSync {
                dst: u16::MAX,
                capability: 0,
                operation,
                args: Box::new([]),
            }
        };
        let mut first = vec![call];
        if !asynchronous {
            first.push(Instruction::Return { value: u16::MAX });
        }
        let first_cost = first
            .iter()
            .map(|instruction| instruction.fixed_cost().unwrap())
            .sum();
        artifact.modules[0].blocks[0].instruction_count = first.len() as u32;
        artifact.modules[0].blocks[0].declared_fixed_cost = first_cost;
        artifact.modules[0].code[0].instructions = first.into_boxed_slice();
        artifact.modules[0].code[0].fixed_cost = first_cost;
        if asynchronous {
            artifact.modules[0].blocks.push(Block {
                owner_function: FunctionId(0),
                code_record: BlockId(1),
                instruction_count: 1,
                declared_fixed_cost: 1,
                flags: 0,
            });
            artifact.modules[0].code.push(DecodedCode {
                bytes: ByteRange { start: 0, end: 0 },
                instructions: vec![Instruction::Return { value: u16::MAX }].into_boxed_slice(),
                fixed_cost: 1,
            });
        }
        artifact.manifest.maximum_block_cost = first_cost;
        artifact.manifest.minimum_slice_cost = artifact.manifest.maximum_block_cost;
    })
}

pub(crate) fn redstone_i32_artifact(
    operation: u32,
    asynchronous: bool,
    arguments: &[i32],
) -> VerifiedArtifact {
    i32_calls_artifact(b"redstone", 1, 8, operation, asynchronous, arguments, 1)
}

#[cfg(feature = "fleet-scheduler")]
pub(crate) fn pid_queries_artifact(count: usize) -> VerifiedArtifact {
    i32_calls_artifact(b"process", 4, 19, 6, false, &[], count)
}

fn i32_calls_artifact(
    name: &[u8],
    abi_major: u16,
    operation_count: u32,
    operation: u32,
    asynchronous: bool,
    arguments: &[i32],
    count: usize,
) -> VerifiedArtifact {
    let mut decoded = crate::decode::records::decode_artifact(
        Arc::from(crate::test_support::minimal_vector_with_string_records(&[
            b"compukter",
            name,
        ])),
        &ArtifactLimits::default(),
    )
    .unwrap();
    let i32_type = primitive(1);
    decoded.header.semantic_features = if asynchronous { 0b110 } else { 0b100 };
    decoded.capabilities.push(crate::artifact::Capability {
        namespace: 0,
        name: 1,
        abi_major,
        minimum_abi_minor: 0,
        flags: 1,
        operation_count,
    });
    decoded.manifest.required_capabilities = 1;
    decoded.manifest.maximum_host_requests = 1;
    decoded.manifest.required_stack_bytes = 128;
    decoded.modules[0].types[0] = NominalType::Function {
        name: 1,
        flags: u16::from(asynchronous),
        result: i32_type,
        parameters: Vec::new(),
    };
    let mut constants = arguments.to_vec();
    constants.sort_unstable();
    constants.dedup();
    decoded.modules[0].constants = constants.iter().copied().map(Constant::I32).collect();
    let function = &mut decoded.modules[0].functions[0];
    function.name = 1;
    function.flags = u32::from(asynchronous);
    function.register_count = (arguments.len() + 1) as u16;
    function.parameter_count = 0;
    function.values = crate::artifact::scalar_values(vec![i32_type; arguments.len() + 1]);
    let mut first = arguments
        .iter()
        .enumerate()
        .map(|(index, value)| Instruction::Const {
            dst: index as u16,
            constant: constants.binary_search(value).unwrap() as u32,
        })
        .collect::<Vec<_>>();
    let destination = arguments.len() as u16;
    let argument_registers = (0..arguments.len() as u16)
        .collect::<Vec<_>>()
        .into_boxed_slice();
    if asynchronous {
        first.push(Instruction::CapabilityCallAsync {
            dst: destination,
            capability: 0,
            operation,
            args: argument_registers,
            resume_block: 1,
        });
        install_entry_blocks(
            &mut decoded,
            vec![first, vec![Instruction::Return { value: destination }]],
        );
    } else {
        for _ in 0..count {
            first.push(Instruction::CapabilityCallSync {
                dst: destination,
                capability: 0,
                operation,
                args: argument_registers.clone(),
            });
        }
        first.push(Instruction::Return { value: destination });
        install_entry_blocks(&mut decoded, vec![first]);
    }
    install_runtime_exception_dependencies(&mut decoded);
    let bytes = crate::test_encode::encode_artifact_rehashed(decoded).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(crate) fn redstone_unit_artifact(operation: u32, arguments: &[i32]) -> VerifiedArtifact {
    let mut decoded = crate::decode::records::decode_artifact(
        Arc::from(crate::test_support::minimal_vector_with_string_records(&[
            b"compukter",
            b"redstone",
        ])),
        &ArtifactLimits::default(),
    )
    .unwrap();
    let unit_type = primitive(0);
    let i32_type = primitive(1);
    decoded.header.semantic_features = 0b110;
    decoded.capabilities.push(crate::artifact::Capability {
        namespace: 0,
        name: 1,
        abi_major: 1,
        minimum_abi_minor: 0,
        flags: 1,
        operation_count: 8,
    });
    decoded.manifest.required_capabilities = 1;
    decoded.manifest.maximum_host_requests = 1;
    decoded.manifest.required_stack_bytes = 128;
    decoded.modules[0].types[0] = NominalType::Function {
        name: 1,
        flags: 1,
        result: unit_type,
        parameters: Vec::new(),
    };
    let mut constants = arguments.to_vec();
    constants.sort_unstable();
    constants.dedup();
    decoded.modules[0].constants = constants.iter().copied().map(Constant::I32).collect();
    let function = &mut decoded.modules[0].functions[0];
    function.name = 1;
    function.flags = 1;
    function.register_count = arguments.len() as u16;
    function.parameter_count = 0;
    function.values = crate::artifact::scalar_values(vec![i32_type; arguments.len()]);
    let mut first = arguments
        .iter()
        .enumerate()
        .map(|(index, value)| Instruction::Const {
            dst: index as u16,
            constant: constants.binary_search(value).unwrap() as u32,
        })
        .collect::<Vec<_>>();
    first.push(Instruction::CapabilityCallAsync {
        dst: u16::MAX,
        capability: 0,
        operation,
        args: (0..arguments.len() as u16)
            .collect::<Vec<_>>()
            .into_boxed_slice(),
        resume_block: 1,
    });
    install_entry_blocks(
        &mut decoded,
        vec![first, vec![Instruction::Return { value: u16::MAX }]],
    );
    install_runtime_exception_dependencies(&mut decoded);
    let bytes = crate::test_encode::encode_artifact_rehashed(decoded).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(crate) fn sound_bool_artifact(arguments: &[i32]) -> VerifiedArtifact {
    let mut decoded = crate::decode::records::decode_artifact(
        Arc::from(crate::test_support::minimal_vector_with_string_records(&[
            b"compukter",
            b"sound",
        ])),
        &ArtifactLimits::default(),
    )
    .unwrap();
    let bool_type = primitive(5);
    let i32_type = primitive(1);
    decoded.header.semantic_features = 0b110;
    decoded.capabilities.push(crate::artifact::Capability {
        namespace: 0,
        name: 1,
        abi_major: 1,
        minimum_abi_minor: 0,
        flags: 1,
        operation_count: 1,
    });
    decoded.manifest.required_capabilities = 1;
    decoded.manifest.maximum_host_requests = 1;
    decoded.manifest.required_stack_bytes = 128;
    decoded.modules[0].types[0] = NominalType::Function {
        name: 1,
        flags: 1,
        result: bool_type,
        parameters: Vec::new(),
    };
    let mut constants = arguments.to_vec();
    constants.sort_unstable_by_key(|value| *value as u32);
    constants.dedup();
    decoded.modules[0].constants = constants.iter().copied().map(Constant::I32).collect();
    let function = &mut decoded.modules[0].functions[0];
    function.name = 1;
    function.flags = 1;
    function.register_count = (arguments.len() + 1) as u16;
    function.parameter_count = 0;
    function.values = crate::artifact::scalar_values(
        vec![i32_type; arguments.len()]
            .into_iter()
            .chain(std::iter::once(bool_type))
            .collect(),
    );
    let mut first = arguments
        .iter()
        .enumerate()
        .map(|(index, value)| Instruction::Const {
            dst: index as u16,
            constant: constants
                .iter()
                .position(|candidate| candidate == value)
                .unwrap() as u32,
        })
        .collect::<Vec<_>>();
    let destination = arguments.len() as u16;
    first.push(Instruction::CapabilityCallAsync {
        dst: destination,
        capability: 0,
        operation: 0,
        args: (0..arguments.len() as u16)
            .collect::<Vec<_>>()
            .into_boxed_slice(),
        resume_block: 1,
    });
    install_entry_blocks(
        &mut decoded,
        vec![first, vec![Instruction::Return { value: destination }]],
    );
    install_runtime_exception_dependencies(&mut decoded);
    let bytes = crate::test_encode::encode_artifact_rehashed(decoded).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(crate) fn timer_unit_artifact(duration: i32) -> VerifiedArtifact {
    let mut decoded = crate::decode::records::decode_artifact(
        Arc::from(crate::test_support::minimal_vector_with_string_records(&[
            b"compukter",
            b"timer",
        ])),
        &ArtifactLimits::default(),
    )
    .unwrap();
    let i32_type = primitive(1);
    decoded.header.semantic_features = 0b110;
    decoded.capabilities.push(crate::artifact::Capability {
        namespace: 0,
        name: 1,
        abi_major: 1,
        minimum_abi_minor: 0,
        flags: 1,
        operation_count: 1,
    });
    decoded.manifest.required_capabilities = 1;
    decoded.manifest.maximum_host_requests = 1;
    decoded.manifest.required_stack_bytes = 128;
    decoded.modules[0].types[0] = NominalType::Function {
        name: 1,
        flags: 1,
        result: primitive(0),
        parameters: Vec::new(),
    };
    decoded.modules[0].constants = vec![Constant::I32(duration)];
    let function = &mut decoded.modules[0].functions[0];
    function.name = 1;
    function.flags = 1;
    function.register_count = 1;
    function.parameter_count = 0;
    function.values = crate::artifact::scalar_values(vec![i32_type]);
    install_entry_blocks(
        &mut decoded,
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::CapabilityCallAsync {
                    dst: u16::MAX,
                    capability: 0,
                    operation: 0,
                    args: vec![0].into_boxed_slice(),
                    resume_block: 1,
                },
            ],
            vec![Instruction::Return { value: u16::MAX }],
        ],
    );
    install_runtime_exception_dependencies(&mut decoded);
    let bytes = crate::test_encode::encode_artifact_rehashed(decoded).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(super) fn scalar_capability_artifact(
    value_type: ValueType,
    constant: Constant,
) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        artifact.header.semantic_features = 0b110;
        artifact.capabilities.push(crate::artifact::Capability {
            namespace: 0,
            name: 1,
            abi_major: 1,
            minimum_abi_minor: 0,
            flags: 1,
            operation_count: 1,
        });
        artifact.manifest.required_capabilities = 1;
        artifact.manifest.maximum_host_requests = 1;
        artifact.manifest.required_stack_bytes = 64;
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 1,
            result: value_type,
            parameters: Vec::new(),
        };
        artifact.modules[0].constants = vec![constant];
        let function = &mut artifact.modules[0].functions[0];
        function.flags = 1;
        function.register_count = 2;
        function.parameter_count = 0;
        function.values = crate::artifact::scalar_values(vec![value_type, value_type]);
        function.first_block = BlockId(0);
        function.block_count = 2;
        let first = vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::CapabilityCallAsync {
                dst: 1,
                capability: 0,
                operation: 0,
                args: vec![0].into_boxed_slice(),
                resume_block: 1,
            },
        ];
        let first_cost = first
            .iter()
            .map(|instruction| instruction.fixed_cost().unwrap())
            .sum();
        artifact.modules[0].blocks = vec![
            Block {
                owner_function: FunctionId(0),
                code_record: BlockId(0),
                instruction_count: first.len() as u32,
                declared_fixed_cost: first_cost,
                flags: 0,
            },
            Block {
                owner_function: FunctionId(0),
                code_record: BlockId(1),
                instruction_count: 1,
                declared_fixed_cost: 1,
                flags: 0,
            },
        ];
        artifact.modules[0].code = vec![
            DecodedCode {
                bytes: ByteRange { start: 0, end: 0 },
                instructions: first.into_boxed_slice(),
                fixed_cost: first_cost,
            },
            DecodedCode {
                bytes: ByteRange { start: 0, end: 0 },
                instructions: vec![Instruction::Return { value: 1 }].into_boxed_slice(),
                fixed_cost: 1,
            },
        ];
        artifact.manifest.maximum_block_cost = first_cost;
        artifact.manifest.minimum_slice_cost = first_cost;
    })
}

pub(crate) fn two_unit_capability_calls_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        artifact.header.semantic_features = 0b110;
        artifact.capabilities.push(crate::artifact::Capability {
            namespace: 0,
            name: 1,
            abi_major: 1,
            minimum_abi_minor: 0,
            flags: 1,
            operation_count: 1,
        });
        artifact.manifest.required_capabilities = 1;
        artifact.manifest.maximum_host_requests = 2;
        artifact.manifest.required_stack_bytes = 32;
        let NominalType::Function { flags, .. } = &mut artifact.modules[0].types[0] else {
            unreachable!();
        };
        *flags = 1;
        let function = &mut artifact.modules[0].functions[0];
        function.flags = 1;
        function.first_block = BlockId(0);
        function.block_count = 3;
        let call = |resume_block| Instruction::CapabilityCallAsync {
            dst: u16::MAX,
            capability: 0,
            operation: 0,
            args: Box::new([]),
            resume_block,
        };
        let programs = [
            vec![call(1)],
            vec![call(2)],
            vec![Instruction::Return { value: u16::MAX }],
        ];
        artifact.modules[0].blocks = programs
            .iter()
            .enumerate()
            .map(|(index, instructions)| Block {
                owner_function: FunctionId(0),
                code_record: BlockId(index as u32),
                instruction_count: instructions.len() as u32,
                declared_fixed_cost: instructions[0].fixed_cost().unwrap(),
                flags: 0,
            })
            .collect();
        artifact.modules[0].code = programs
            .into_iter()
            .map(|instructions| DecodedCode {
                bytes: ByteRange { start: 0, end: 0 },
                fixed_cost: instructions[0].fixed_cost().unwrap(),
                instructions: instructions.into_boxed_slice(),
            })
            .collect();
        artifact.manifest.maximum_block_cost = artifact.modules[0]
            .code
            .iter()
            .map(|code| code.fixed_cost)
            .max()
            .unwrap();
        artifact.manifest.minimum_slice_cost = artifact.manifest.maximum_block_cost;
    })
}

pub(super) fn unit_capability_loop_artifact(maximum_requests: u32) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        artifact.header.semantic_features = 0b110;
        artifact.capabilities.push(crate::artifact::Capability {
            namespace: 0,
            name: 1,
            abi_major: 1,
            minimum_abi_minor: 0,
            flags: 1,
            operation_count: 1,
        });
        artifact.manifest.required_capabilities = 1;
        artifact.manifest.maximum_host_requests = maximum_requests;
        artifact.manifest.required_stack_bytes = 32;
        let NominalType::Function { flags, .. } = &mut artifact.modules[0].types[0] else {
            unreachable!();
        };
        *flags = 1;
        let function = &mut artifact.modules[0].functions[0];
        function.flags = 1;
        function.first_block = BlockId(0);
        function.block_count = 1;
        let call = Instruction::CapabilityCallAsync {
            dst: u16::MAX,
            capability: 0,
            operation: 0,
            args: Box::new([]),
            resume_block: 0,
        };
        let cost = call.fixed_cost().unwrap();
        artifact.modules[0].blocks[0].flags = 1;
        artifact.modules[0].blocks[0].instruction_count = 1;
        artifact.modules[0].blocks[0].declared_fixed_cost = cost;
        artifact.modules[0].code[0].instructions = vec![call].into_boxed_slice();
        artifact.modules[0].code[0].fixed_cost = cost;
        artifact.manifest.maximum_block_cost = cost;
        artifact.manifest.minimum_slice_cost = cost;
    })
}

pub(super) fn suspend_scalar_capability_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let i32_type = primitive(1);
        artifact.header.semantic_features = 0b110;
        artifact.capabilities.push(crate::artifact::Capability {
            namespace: 0,
            name: 1,
            abi_major: 1,
            minimum_abi_minor: 0,
            flags: 1,
            operation_count: 1,
        });
        artifact.manifest.required_capabilities = 1;
        artifact.manifest.maximum_host_requests = 1;
        artifact.modules[0].types = vec![
            NominalType::Function {
                name: 1,
                flags: 1,
                result: i32_type,
                parameters: Vec::new(),
            },
            NominalType::Function {
                name: 1,
                flags: 1,
                result: i32_type,
                parameters: Vec::new(),
            },
        ];
        artifact.modules[0].declared_types = 2;
        let mut entry = function(0, 0, vec![i32_type], 0);
        entry.flags = 1;
        entry.block_count = 2;
        let mut child = function(1, 0, vec![i32_type], 2);
        child.flags = 1;
        child.block_count = 2;
        artifact.modules[0].functions = vec![entry, child];
        artifact.modules[0].declared_functions = 2;
        let programs = [
            (
                FunctionId(0),
                vec![Instruction::CallSuspend {
                    dst: 0,
                    function_ref: 1,
                    args: Box::new([]),
                    resume_block: 1,
                }],
            ),
            (FunctionId(0), vec![Instruction::Return { value: 0 }]),
            (
                FunctionId(1),
                vec![Instruction::CapabilityCallAsync {
                    dst: 0,
                    capability: 0,
                    operation: 0,
                    args: Box::new([]),
                    resume_block: 3,
                }],
            ),
            (FunctionId(1), vec![Instruction::Return { value: 0 }]),
        ];
        let mut maximum_block_cost = 0;
        artifact.modules[0].blocks.clear();
        artifact.modules[0].code.clear();
        for (block_id, (owner, instructions)) in programs.into_iter().enumerate() {
            let fixed_cost = instructions
                .iter()
                .map(|instruction| instruction.fixed_cost().unwrap())
                .sum();
            maximum_block_cost = maximum_block_cost.max(fixed_cost);
            artifact.modules[0].blocks.push(Block {
                owner_function: owner,
                code_record: BlockId(block_id as u32),
                instruction_count: instructions.len() as u32,
                declared_fixed_cost: fixed_cost,
                flags: 0,
            });
            artifact.modules[0].code.push(DecodedCode {
                bytes: ByteRange { start: 0, end: 0 },
                instructions: instructions.into_boxed_slice(),
                fixed_cost,
            });
        }
        artifact.manifest.maximum_block_cost = maximum_block_cost;
        artifact.manifest.minimum_slice_cost = maximum_block_cost;
        configure_stack(artifact, 1, 2);
    })
}

pub(super) fn allocation_workloads() -> Vec<VerifiedArtifact> {
    vec![empty_loop_artifact(3), arithmetic_loop_artifact()]
}

pub(super) struct PerformanceWorkload {
    pub name: &'static str,
    pub artifact: VerifiedArtifact,
}

pub(super) fn performance_workloads() -> Vec<PerformanceWorkload> {
    vec![
        PerformanceWorkload {
            name: "hot_integer",
            artifact: arithmetic_loop_artifact(),
        },
        PerformanceWorkload {
            name: "mixed_branch_switch",
            artifact: mixed_control_loop_artifact(),
        },
        PerformanceWorkload {
            name: "nested_direct_calls",
            artifact: nested_call_loop_artifact(),
        },
        PerformanceWorkload {
            name: "empty_quota_loop",
            artifact: empty_loop_artifact(3),
        },
    ]
}

fn arithmetic_loop_artifact() -> VerifiedArtifact {
    verified_blocks(
        primitive(0),
        0,
        vec![primitive(1)],
        vec![Constant::I32(1)],
        vec![(
            1,
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::Add {
                    form: 1,
                    dst: 0,
                    lhs: 0,
                    rhs: 0,
                },
                Instruction::Jump { target: 0 },
            ],
        )],
        1,
    )
}

fn mixed_control_loop_artifact() -> VerifiedArtifact {
    verified_blocks(
        primitive(0),
        0,
        vec![primitive(5), primitive(1)],
        vec![Constant::I32(1), Constant::Bool(false)],
        vec![
            (
                1,
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: 1,
                    },
                    Instruction::Const {
                        dst: 1,
                        constant: 0,
                    },
                    Instruction::Branch {
                        condition: 0,
                        true_block: 1,
                        false_block: 2,
                    },
                ],
            ),
            (0, vec![Instruction::Jump { target: 3 }]),
            (
                0,
                vec![Instruction::SwitchI32 {
                    key: 1,
                    default_block: 3,
                    cases: Box::new([SwitchCase {
                        value: 1,
                        target: 3,
                    }]),
                }],
            ),
            (0, vec![Instruction::Jump { target: 0 }]),
        ],
        1,
    )
}

fn nested_call_loop_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let i32_type = primitive(1);
        artifact.modules[0].types = vec![
            function_type(primitive(0), Vec::new()),
            function_type(i32_type, vec![i32_type]),
            function_type(i32_type, vec![i32_type, i32_type]),
        ];
        artifact.modules[0].declared_types = 3;
        artifact.modules[0].constants = vec![Constant::I32(20), Constant::I32(22)];
        artifact.modules[0].functions = vec![
            function(0, 0, vec![i32_type], 0),
            function(1, 1, vec![i32_type, i32_type], 1),
            function(2, 2, vec![i32_type, i32_type], 2),
        ];
        artifact.modules[0].declared_functions = 3;
        install_function_blocks(
            artifact,
            vec![
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: 0,
                    },
                    Instruction::CallDirect {
                        dst: 0,
                        function_ref: 1,
                        args: Box::new([0]),
                    },
                    Instruction::Jump { target: 0 },
                ],
                vec![
                    Instruction::Const {
                        dst: 1,
                        constant: 1,
                    },
                    Instruction::CallDirect {
                        dst: 0,
                        function_ref: 2,
                        args: Box::new([0, 1]),
                    },
                    Instruction::Return { value: 0 },
                ],
                vec![
                    Instruction::Add {
                        form: 1,
                        dst: 0,
                        lhs: 0,
                        rhs: 1,
                    },
                    Instruction::Return { value: 0 },
                ],
            ],
        );
        artifact.modules[0].blocks[0].flags = 1;
        configure_stack(artifact, 2, 3);
    })
}

pub(crate) fn trap_after_write_artifact(cost: u32) -> VerifiedArtifact {
    let instructions = vec![
        Instruction::Const {
            dst: 0,
            constant: 1,
        },
        Instruction::Const {
            dst: 1,
            constant: 0,
        },
        Instruction::Div {
            form: 1,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        Instruction::Return { value: u16::MAX },
    ];
    assert_eq!(
        cost,
        instructions
            .iter()
            .map(|instruction| instruction.fixed_cost().unwrap())
            .sum()
    );
    verified_blocks(
        primitive(0),
        0,
        vec![primitive(1), primitive(1), primitive(1)],
        vec![Constant::I32(0), Constant::I32(1)],
        vec![(0, instructions)],
        1,
    )
}

pub(super) fn pre_trap_registers() -> Box<[Option<RuntimeValue>]> {
    Box::new([Some(RuntimeValue::I32(1)), Some(RuntimeValue::I32(0)), None])
}

pub(super) fn branch_switch_artifact(key: i32) -> (VerifiedArtifact, Box<[EntryArgument]>) {
    let artifact = verified_blocks(
        primitive(1),
        2,
        vec![primitive(5), primitive(1), primitive(1)],
        vec![Constant::I32(10), Constant::I32(20), Constant::I32(30)],
        vec![
            (
                0,
                vec![Instruction::Branch {
                    condition: 0,
                    true_block: 1,
                    false_block: 2,
                }],
            ),
            (
                0,
                vec![
                    Instruction::Const {
                        dst: 2,
                        constant: 0,
                    },
                    Instruction::Return { value: 2 },
                ],
            ),
            (
                0,
                vec![Instruction::SwitchI32 {
                    key: 1,
                    default_block: 4,
                    cases: Box::new([SwitchCase {
                        value: 1,
                        target: 3,
                    }]),
                }],
            ),
            (
                0,
                vec![
                    Instruction::Const {
                        dst: 2,
                        constant: 1,
                    },
                    Instruction::Return { value: 2 },
                ],
            ),
            (
                0,
                vec![
                    Instruction::Const {
                        dst: 2,
                        constant: 2,
                    },
                    Instruction::Return { value: 2 },
                ],
            ),
        ],
        1,
    );
    (
        artifact,
        Box::new([
            EntryArgument::unowned(RuntimeValue::Bool(key == 0)),
            EntryArgument::unowned(RuntimeValue::I32(key)),
        ]),
    )
}

pub(super) struct ScalarCase {
    pub name: &'static str,
    pub artifact: VerifiedArtifact,
    pub args: Box<[EntryArgument]>,
    pub expected: Result<RuntimeValue, super::error::GuestTrap>,
    pub expected_fixed_cost: u64,
}

pub(super) struct TraceCase {
    pub name: &'static str,
    pub artifact: VerifiedArtifact,
    pub args: Box<[EntryArgument]>,
    pub budget: u32,
    pub outcome: super::error::Outcome,
    pub digest: [u8; 32],
    pub fixed_cost: u64,
}

pub(super) fn trace_cases() -> Vec<TraceCase> {
    let scalar = scalar_cases().remove(0);
    let (branch, branch_args) = branch_switch_artifact(0);
    let (switch, switch_args) = branch_switch_artifact(1);
    vec![
        TraceCase {
            name: "straight_line",
            artifact: scalar.artifact,
            args: scalar.args,
            budget: 2,
            outcome: super::error::Outcome::Halted(Some(RuntimeValue::I32(7))),
            digest: [
                125, 245, 183, 244, 187, 145, 237, 216, 12, 157, 49, 16, 51, 179, 3, 192, 113, 42,
                117, 19, 147, 27, 222, 24, 10, 206, 96, 251, 99, 173, 81, 9,
            ],
            fixed_cost: 2,
        },
        TraceCase {
            name: "branch",
            artifact: branch,
            args: branch_args,
            budget: 64,
            outcome: super::error::Outcome::Halted(Some(RuntimeValue::I32(10))),
            digest: [
                71, 198, 200, 100, 233, 105, 34, 203, 239, 38, 83, 17, 248, 224, 66, 44, 169, 29,
                55, 246, 74, 150, 239, 237, 86, 239, 200, 76, 251, 55, 13, 183,
            ],
            fixed_cost: 3,
        },
        TraceCase {
            name: "switch",
            artifact: switch,
            args: switch_args,
            budget: 64,
            outcome: super::error::Outcome::Halted(Some(RuntimeValue::I32(20))),
            digest: [
                0, 92, 85, 174, 150, 240, 15, 149, 112, 86, 216, 134, 119, 180, 110, 128, 116, 107,
                29, 222, 23, 126, 163, 171, 26, 96, 176, 207, 154, 33, 153, 92,
            ],
            fixed_cost: 5,
        },
        TraceCase {
            name: "nested_call",
            artifact: nested_call_artifact(),
            args: Box::new([]),
            budget: 128,
            outcome: super::error::Outcome::Halted(Some(RuntimeValue::I32(42))),
            digest: [
                189, 149, 168, 154, 78, 174, 59, 129, 50, 102, 54, 224, 18, 0, 154, 56, 156, 83,
                149, 33, 5, 114, 232, 188, 104, 37, 198, 220, 191, 218, 238, 213,
            ],
            fixed_cost: 17,
        },
        TraceCase {
            name: "trap",
            artifact: trap_after_write_artifact(7),
            args: Box::new([]),
            budget: 7,
            outcome: super::error::Outcome::SliceExhausted,
            digest: [
                135, 1, 26, 15, 191, 213, 180, 116, 133, 73, 44, 203, 193, 198, 124, 67, 161, 255,
                243, 176, 124, 87, 69, 58, 57, 70, 124, 138, 253, 53, 50, 170,
            ],
            fixed_cost: 7,
        },
        TraceCase {
            name: "exact_fit",
            artifact: two_block_artifact(3, 5),
            args: Box::new([]),
            budget: 8,
            outcome: super::error::Outcome::Halted(None),
            digest: [
                170, 193, 194, 167, 225, 0, 250, 156, 55, 223, 73, 105, 254, 245, 79, 135, 44, 84,
                103, 41, 123, 145, 62, 168, 182, 210, 216, 181, 242, 205, 233, 18,
            ],
            fixed_cost: 8,
        },
        TraceCase {
            name: "discarded_remainder",
            artifact: two_block_artifact(3, 5),
            args: Box::new([]),
            budget: 7,
            outcome: super::error::Outcome::SliceExhausted,
            digest: [
                11, 148, 19, 126, 127, 198, 33, 204, 88, 49, 173, 73, 158, 54, 195, 27, 48, 62,
                236, 164, 203, 113, 147, 143, 161, 135, 239, 90, 142, 68, 63, 96,
            ],
            fixed_cost: 3,
        },
        TraceCase {
            name: "infinite_loop",
            artifact: empty_loop_artifact(3),
            args: Box::new([]),
            budget: 10,
            outcome: super::error::Outcome::SliceExhausted,
            digest: [
                38, 133, 88, 147, 81, 123, 207, 187, 84, 68, 188, 78, 75, 128, 26, 21, 162, 243,
                119, 175, 218, 190, 193, 175, 208, 89, 32, 33, 82, 190, 114, 41,
            ],
            fixed_cost: 9,
        },
    ]
}

pub(crate) fn unsigned_operation_artifact(
    register_kinds: &[u8],
    parameters: usize,
    instruction: Instruction,
) -> VerifiedArtifact {
    verified_blocks(
        primitive(*register_kinds.last().unwrap()),
        parameters,
        register_kinds.iter().copied().map(primitive).collect(),
        Vec::new(),
        vec![(
            0,
            vec![
                instruction,
                Instruction::Return {
                    value: (register_kinds.len() - 1) as u16,
                },
            ],
        )],
        1,
    )
}

pub(super) fn scalar_cases() -> Vec<ScalarCase> {
    let case = |name, registers: Vec<ValueType>, args: Vec<RuntimeValue>, instruction, expected| {
        let instructions = vec![
            instruction,
            Instruction::Return {
                value: (registers.len() - 1) as u16,
            },
        ];
        let cost = instructions
            .iter()
            .map(|instruction| instruction.fixed_cost().unwrap() as u64)
            .sum();
        ScalarCase {
            name,
            artifact: verified_program(
                registers.last().copied().unwrap(),
                args.len(),
                registers,
                Vec::new(),
                instructions,
            ),
            args: args.into_iter().map(EntryArgument::unowned).collect(),
            expected,
            expected_fixed_cost: cost,
        }
    };
    vec![
        case(
            "move_alias",
            vec![primitive(1)],
            vec![RuntimeValue::I32(7)],
            Instruction::Move { dst: 0, src: 0 },
            Ok(RuntimeValue::I32(7)),
        ),
        case(
            "wrapping_add_i32",
            vec![primitive(1), primitive(1), primitive(1)],
            vec![RuntimeValue::I32(i32::MAX), RuntimeValue::I32(1)],
            Instruction::Add {
                form: 1,
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            Ok(RuntimeValue::I32(i32::MIN)),
        ),
        case(
            "division_by_zero",
            vec![primitive(2), primitive(2), primitive(2)],
            vec![RuntimeValue::I64(1), RuntimeValue::I64(0)],
            Instruction::Div {
                form: 2,
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            Err(super::error::GuestTrap::DivisionByZero),
        ),
        case(
            "canonical_float_remainder_nan",
            vec![primitive(4), primitive(4), primitive(4)],
            vec![
                RuntimeValue::F64(f64::INFINITY.to_bits()),
                RuntimeValue::F64(1.0_f64.to_bits()),
            ],
            Instruction::Rem {
                form: 4,
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            Ok(RuntimeValue::F64(super::numeric::CANONICAL_F64_NAN)),
        ),
        case(
            "surrogate_character",
            vec![primitive(1), primitive(6)],
            vec![RuntimeValue::I32(0xd800)],
            Instruction::Convert {
                form: 0,
                dst: 1,
                src: 0,
            },
            Ok(RuntimeValue::Char(0xd800)),
        ),
        case(
            "negative_i32_truncates_to_char",
            vec![primitive(1), primitive(6)],
            vec![RuntimeValue::I32(-1)],
            Instruction::Convert {
                form: 0,
                dst: 1,
                src: 0,
            },
            Ok(RuntimeValue::Char(0xffff)),
        ),
        case(
            "i32_low_sixteen_bits_wrap_to_char",
            vec![primitive(1), primitive(6)],
            vec![RuntimeValue::I32(65_536)],
            Instruction::Convert {
                form: 0,
                dst: 1,
                src: 0,
            },
            Ok(RuntimeValue::Char(0x0000)),
        ),
        case(
            "i64_to_f32_rounding",
            vec![primitive(2), primitive(3)],
            vec![RuntimeValue::I64(16_777_217)],
            Instruction::Convert {
                form: 0,
                dst: 1,
                src: 0,
            },
            Ok(RuntimeValue::F32(16_777_216.0_f32.to_bits())),
        ),
        case(
            "f64_to_i32_saturation",
            vec![primitive(4), primitive(1)],
            vec![RuntimeValue::F64(f64::INFINITY.to_bits())],
            Instruction::Convert {
                form: 0,
                dst: 1,
                src: 0,
            },
            Ok(RuntimeValue::I32(i32::MAX)),
        ),
        case(
            "char_to_i32",
            vec![primitive(6), primitive(1)],
            vec![RuntimeValue::Char(0xd800)],
            Instruction::Convert {
                form: 0,
                dst: 1,
                src: 0,
            },
            Ok(RuntimeValue::I32(0xd800)),
        ),
        case(
            "char_order_is_unsigned_u16",
            vec![primitive(6), primitive(6), primitive(5)],
            vec![RuntimeValue::Char(0xdfff), RuntimeValue::Char(0xe000)],
            Instruction::Less {
                form: 6,
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            Ok(RuntimeValue::Bool(true)),
        ),
        case(
            "nan_primitive_equality",
            vec![primitive(3), primitive(3), primitive(5)],
            vec![
                RuntimeValue::F32(f32::NAN.to_bits()),
                RuntimeValue::F32(f32::NAN.to_bits()),
            ],
            Instruction::Equal {
                form: 3,
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            Ok(RuntimeValue::Bool(false)),
        ),
        case(
            "math_sqrt_f64",
            vec![primitive(4), primitive(4)],
            vec![RuntimeValue::F64(2.0_f64.to_bits())],
            Instruction::MathUnary {
                form: 4,
                operation: crate::artifact::MathUnaryOperation::Sqrt,
                dst: 1,
                src: 0,
            },
            Ok(RuntimeValue::F64(std::f64::consts::SQRT_2.to_bits())),
        ),
        case(
            "math_round_signed_zero_f32",
            vec![primitive(3), primitive(3)],
            vec![RuntimeValue::F32((-0.5_f32).to_bits())],
            Instruction::MathUnary {
                form: 3,
                operation: crate::artifact::MathUnaryOperation::Round,
                dst: 1,
                src: 0,
            },
            Ok(RuntimeValue::F32((-0.0_f32).to_bits())),
        ),
        case(
            "math_min_nan_f32",
            vec![primitive(3), primitive(3), primitive(3)],
            vec![
                RuntimeValue::F32(f32::NAN.to_bits()),
                RuntimeValue::F32(1.0_f32.to_bits()),
            ],
            Instruction::MathBinary {
                form: 3,
                operation: crate::artifact::MathBinaryOperation::Min,
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            Ok(RuntimeValue::F32(0x7fc0_0000)),
        ),
        case(
            "math_pow_f64",
            vec![primitive(4), primitive(4), primitive(4)],
            vec![
                RuntimeValue::F64(2.0_f64.to_bits()),
                RuntimeValue::F64(3.0_f64.to_bits()),
            ],
            Instruction::MathBinary {
                form: 4,
                operation: crate::artifact::MathBinaryOperation::Pow,
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            Ok(RuntimeValue::F64(8.0_f64.to_bits())),
        ),
    ]
}

pub(super) fn scalar_artifact() -> VerifiedArtifact {
    verified_with_stack(crate::test_support::minimal_vector(), 32)
}

pub(crate) fn entry_string_array_length_artifact() -> VerifiedArtifact {
    entry_string_array_artifact(None)
}

pub(super) fn entry_string_array_code_unit_artifact(
    argument: i32,
    code_unit: i32,
) -> VerifiedArtifact {
    entry_string_array_artifact(Some((argument, code_unit)))
}

fn entry_string_array_artifact(code_unit: Option<(i32, i32)>) -> VerifiedArtifact {
    let mut artifact = crate::decode::records::decode_artifact(
        Arc::from(crate::test_support::two_module_vector()),
        &ArtifactLimits::default(),
    )
    .unwrap();
    {
        let mut bytes = artifact.bytes.to_vec();
        let library_name_start = bytes.len();
        bytes.extend_from_slice(b"aaa");
        let library_name_end = bytes.len();
        let function_name_start = bytes.len();
        bytes.extend_from_slice(b"bbb");
        let function_name_end = bytes.len();
        let name_start = bytes.len();
        bytes.extend_from_slice(b"kotlin.String");
        let name_end = bytes.len();
        artifact.bytes = Arc::from(bytes);

        let library = &mut artifact.modules[1];
        library.strings[0] = ByteRange {
            start: library_name_start,
            end: library_name_end,
        };
        library.strings[1] = ByteRange {
            start: function_name_start,
            end: function_name_end,
        };
        let string_name = library.strings.len() as u32;
        library.strings.push(ByteRange {
            start: name_start,
            end: name_end,
        });
        library.types.push(NominalType::Class {
            flags: 2,
            generic_arity: 0,
            name: string_name,
            super_type: TypeId(u32::MAX),
            interfaces: Vec::new(),
            field_start: 0,
            field_count: 0,
            method_start: 0,
            method_count: 0,
            initializer: None,
        });
        library.exports.insert(
            0,
            Export {
                kind: 0,
                visibility: 1,
                name: string_name,
                local_symbol: 1,
                signature: TypeId(1),
            },
        );
        library.declared_types = 2;
        library.declared_exports = 2;

        let module = &mut artifact.modules[0];
        module.strings[string_name as usize] = ByteRange {
            start: name_start,
            end: name_end,
        };
        module.imports.clear();
        module.imports.push(Import {
            kind: 0,
            target_module: ModuleId(1),
            target_name: string_name,
            expected_signature: TypeId(0x8000_0000),
            target_hash: [0; 32],
        });
        module.declared_imports = 1;
        let string = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(0x8000_0000),
        };
        let array = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        let (result, registers, constants, instructions) = match code_unit {
            None => (
                primitive(1),
                vec![array, primitive(1)],
                Vec::new(),
                vec![
                    Instruction::ArrayLength { dst: 1, array: 0 },
                    Instruction::Return { value: 1 },
                ],
            ),
            Some((argument, code_unit)) => (
                primitive(6),
                vec![array, primitive(1), primitive(1), string, primitive(6)],
                vec![Constant::I32(argument), Constant::I32(code_unit)],
                vec![
                    Instruction::Const {
                        dst: 1,
                        constant: 0,
                    },
                    Instruction::Const {
                        dst: 2,
                        constant: 1,
                    },
                    Instruction::ArrayLoad {
                        dst: 3,
                        array: 0,
                        index: 1,
                    },
                    Instruction::StringGet {
                        dst: 4,
                        string: 3,
                        index: 2,
                    },
                    Instruction::Return { value: 4 },
                ],
            ),
        };
        module.types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result,
            parameters: vec![array],
        };
        module.types.push(NominalType::Array {
            storage: 0,
            name: 0,
            super_type: None,
            element: string,
        });
        module.declared_types = 2;
        let function = &mut module.functions[0];
        function.register_count = registers.len() as u16;
        function.parameter_count = 1;
        function.values = crate::artifact::scalar_values(registers);
        module.constants = constants;
        artifact.header.entry_arguments = crate::artifact::EntryArguments::StringArray;
        install_entry_blocks(&mut artifact, vec![instructions]);
        let registers = artifact.modules[0].functions[0].register_count as u64;
        configure_stack(&mut artifact, registers, 1);
    }
    install_runtime_exception_dependencies(&mut artifact);
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    verify_artifact(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(super) fn literal_string_artifact() -> VerifiedArtifact {
    literal_string_program(
        ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(0x8000_0000),
        },
        vec![ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(0x8000_0000),
        }],
        Vec::new(),
        &[0x48, 0x69],
        vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::Return { value: 0 },
        ],
    )
}

pub(crate) fn throwable_root_artifact() -> VerifiedArtifact {
    let base = literal_string_artifact();
    let mut artifact = crate::decode::records::decode_artifact(
        base.decoded().bytes.clone(),
        &ArtifactLimits::default(),
    )
    .unwrap();
    artifact.header.runtime_minor = 8;
    let module = &mut artifact.modules[1];
    module.types.push(NominalType::Class {
        flags: 4,
        generic_arity: 0,
        name: 0,
        super_type: TypeId(u32::MAX),
        interfaces: Vec::new(),
        field_start: 0,
        field_count: 2,
        method_start: 0,
        method_count: 0,
        initializer: None,
    });
    module.fields = vec![
        Field {
            owner: TypeId(2),
            name: 0,
            value_type: ValueType {
                kind: 7,
                flags: 1,
                nominal_type: TypeId(1),
            },
            flags: 0,
        },
        Field {
            owner: TypeId(2),
            name: 1,
            value_type: ValueType {
                kind: 7,
                flags: 1,
                nominal_type: TypeId(2),
            },
            flags: 0,
        },
    ];
    module.declared_types = 3;
    install_runtime_exception_dependencies(&mut artifact);
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default())
        .expect("Throwable root fixture verifies")
}

pub(crate) fn exception_artifact(cross_call: bool, caught: bool, task: bool) -> VerifiedArtifact {
    let source = throwable_root_artifact();
    let mut artifact = crate::decode::records::decode_artifact(
        source.decoded().bytes.clone(),
        &ArtifactLimits::default(),
    )
    .unwrap();
    artifact.header.semantic_features = 1 | 8 | if task { 2 } else { 0 };
    artifact.modules[1].exports.insert(
        0,
        Export {
            kind: 0,
            visibility: 1,
            name: 0,
            local_symbol: 2,
            signature: TypeId(2),
        },
    );
    artifact.modules[1].declared_exports += 1;
    let root_name = artifact.modules[1].strings[0];
    let module = &mut artifact.modules[0];
    let root_name_id = module.strings.len() as u32;
    module.strings.push(root_name);
    module.imports.insert(
        0,
        Import {
            kind: 0,
            target_module: ModuleId(1),
            target_name: root_name_id,
            expected_signature: TypeId(0x8000_0000),
            target_hash: [0; 32],
        },
    );
    module.imports[1].expected_signature = TypeId(0x8000_0001);
    module.declared_imports += 1;
    let root = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    module.types[0] = NominalType::Function {
        name: 1,
        flags: 0,
        result: primitive(5),
        parameters: Vec::new(),
    };
    module.types.push(NominalType::Class {
        flags: 2,
        generic_arity: 0,
        name: 0,
        super_type: root.nominal_type,
        interfaces: Vec::new(),
        field_start: 0,
        field_count: 0,
        method_start: 0,
        method_count: 0,
        initializer: None,
    });
    let child = ValueType {
        nominal_type: TypeId(1),
        ..root
    };
    module.types.push(NominalType::Function {
        name: 1,
        flags: 0,
        result: primitive(0),
        parameters: vec![child],
    });
    module.declared_types = 3;
    module.functions[0].values =
        crate::artifact::scalar_values(vec![child, root, primitive(5), primitive(1), root]);
    module.functions[0].register_count = 5;
    module.constants = vec![Constant::Bool(false)];
    let new = Instruction::NewObject {
        dst: 0,
        type_ref: 1,
    };
    let call = Instruction::CallDirect {
        dst: u16::MAX,
        function_ref: 1,
        args: vec![0].into_boxed_slice(),
    };
    let compare = Instruction::RefEqual {
        dst: 2,
        lhs: 0,
        rhs: 1,
    };
    let programs = if task {
        vec![
            vec![
                new,
                Instruction::CoroutineSpawn {
                    dst: 3,
                    function_ref: 1,
                    args: vec![0].into_boxed_slice(),
                },
                Instruction::Jump { target: 1 },
            ],
            vec![Instruction::CoroutineJoin {
                dst: u16::MAX,
                coroutine: 3,
                resume_block: 2,
            }],
            vec![
                Instruction::Const {
                    dst: 2,
                    constant: 0,
                },
                Instruction::Return { value: 2 },
            ],
            vec![Instruction::CoroutineJoin {
                dst: u16::MAX,
                coroutine: 3,
                resume_block: 2,
            }],
            vec![
                Instruction::RefEqual {
                    dst: 2,
                    lhs: 1,
                    rhs: 4,
                },
                Instruction::Return { value: 2 },
            ],
        ]
    } else if cross_call {
        vec![
            vec![new, Instruction::Jump { target: 1 }],
            vec![call, Instruction::Jump { target: 2 }],
            vec![
                Instruction::Const {
                    dst: 2,
                    constant: 0,
                },
                Instruction::Return { value: 2 },
            ],
            vec![compare, Instruction::Return { value: 2 }],
        ]
    } else if caught {
        vec![
            vec![new, Instruction::Jump { target: 1 }],
            vec![Instruction::Throw { exception: 0 }],
            vec![compare, Instruction::Return { value: 2 }],
        ]
    } else {
        vec![vec![new, Instruction::Throw { exception: 0 }]]
    };
    install_entry_blocks(&mut artifact, programs);
    let module = &mut artifact.modules[0];
    if caught {
        if task {
            module.blocks[2].flags = 1;
        }
        module.exceptions.push(crate::artifact::ExceptionEntry {
            owner_function: FunctionId(0),
            first_protected_block: BlockId(1),
            protected_block_count: 1,
            catch_type: root.nominal_type,
            handler_block: BlockId(if cross_call || task { 3 } else { 2 }),
            exception_register: 1,
        });
        if task {
            module.exceptions.push(crate::artifact::ExceptionEntry {
                owner_function: FunctionId(0),
                first_protected_block: BlockId(3),
                protected_block_count: 1,
                catch_type: root.nominal_type,
                handler_block: BlockId(4),
                exception_register: 4,
            });
        }
        module.functions[0].exception_count = module.exceptions.len() as u32;
    }
    if cross_call || task {
        let instructions = if task {
            vec![
                Instruction::NewObject {
                    dst: 0,
                    type_ref: 1,
                },
                Instruction::Throw { exception: 0 },
            ]
        } else {
            vec![Instruction::Throw { exception: 0 }]
        };
        let cost = if task { 6 } else { 2 };
        let block = module.blocks.len() as u32;
        module.functions.push(crate::artifact::Function {
            owner: TypeId(u32::MAX),
            name: 1,
            signature: TypeId(2),
            flags: 2,
            register_count: 1,
            parameter_count: 1,
            first_block: BlockId(block),
            block_count: 1,
            first_exception: module.exceptions.len() as u32,
            exception_count: 0,
            values: crate::artifact::scalar_values(vec![child]),
        });
        module.blocks.push(Block {
            owner_function: FunctionId(1),
            code_record: BlockId(block),
            instruction_count: instructions.len() as u32,
            declared_fixed_cost: cost,
            flags: 0,
        });
        module.code.push(DecodedCode {
            bytes: ByteRange { start: 0, end: 0 },
            instructions: instructions.into_boxed_slice(),
            fixed_cost: cost,
        });
        module.declared_functions += 1;
    }
    artifact.manifest.maximum_coroutines = if task { 2 } else { 1 };
    configure_stack(&mut artifact, 5, 4);
    if task {
        artifact.manifest.required_stack_bytes *= 2;
    }
    canonicalize_module_strings(&mut artifact, 0);
    install_runtime_exception_dependencies(&mut artifact);
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(super) fn nested_exception_artifact(rethrow: bool) -> VerifiedArtifact {
    let source = exception_artifact(true, true, false);
    let mut artifact = crate::decode::records::decode_artifact(
        source.decoded().bytes.clone(),
        &ArtifactLimits::default(),
    )
    .unwrap();
    let module = &mut artifact.modules[0];
    let helper_block = module.blocks.pop().unwrap();
    let helper_code = module.code.pop().unwrap();
    if rethrow {
        module.code[3].instructions = vec![Instruction::Throw { exception: 1 }].into_boxed_slice();
        module.code[3].fixed_cost = 2;
        module.blocks[3].instruction_count = 1;
        module.blocks[3].declared_fixed_cost = 2;
    }
    for (id, instructions) in [
        (
            4,
            vec![
                Instruction::Const {
                    dst: 2,
                    constant: 0,
                },
                Instruction::Return { value: 2 },
            ],
        ),
        (
            5,
            vec![
                Instruction::RefEqual {
                    dst: 2,
                    lhs: 0,
                    rhs: 1,
                },
                Instruction::Return { value: 2 },
            ],
        ),
    ] {
        module.blocks.push(Block {
            owner_function: FunctionId(0),
            code_record: BlockId(id),
            instruction_count: instructions.len() as u32,
            declared_fixed_cost: 2,
            flags: 0,
        });
        module.code.push(DecodedCode {
            bytes: ByteRange { start: 0, end: 0 },
            instructions: instructions.into_boxed_slice(),
            fixed_cost: 2,
        });
    }
    module.blocks.push(Block {
        code_record: BlockId(6),
        ..helper_block
    });
    module.code.push(helper_code);
    module.functions[0].block_count = 6;
    module.functions[0].exception_count = 3;
    module.functions[1].first_block = BlockId(6);
    module.functions[1].first_exception = 3;
    let inner = module.exceptions.remove(0);
    module.exceptions = vec![
        crate::artifact::ExceptionEntry {
            first_protected_block: BlockId(1),
            protected_block_count: 3,
            handler_block: BlockId(5),
            ..inner
        },
        crate::artifact::ExceptionEntry {
            catch_type: TypeId(1),
            ..inner
        },
        crate::artifact::ExceptionEntry {
            handler_block: BlockId(4),
            ..inner
        },
    ];
    install_runtime_exception_dependencies(&mut artifact);
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(super) fn literal_string_length_artifact() -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program(
        primitive(1),
        vec![string, primitive(1)],
        Vec::new(),
        &[0x48, 0x69],
        vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::StringLength { dst: 1, string: 0 },
            Instruction::Return { value: 1 },
        ],
    )
}

pub(super) fn literal_string_get_artifact(index: i32) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program(
        primitive(6),
        vec![string, primitive(1), primitive(6)],
        vec![Constant::I32(index)],
        &[0x48, 0x69],
        vec![
            Instruction::Const {
                dst: 0,
                constant: 1,
            },
            Instruction::Const {
                dst: 1,
                constant: 0,
            },
            Instruction::StringGet {
                dst: 2,
                string: 0,
                index: 1,
            },
            Instruction::Return { value: 2 },
        ],
    )
}

pub(super) fn literal_string_equals_artifact() -> VerifiedArtifact {
    literal_string_binary_artifact(
        primitive(5),
        primitive(5),
        Instruction::StringEquals {
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
    )
}

pub(super) fn literal_string_compare_artifact() -> VerifiedArtifact {
    literal_string_binary_artifact(
        primitive(1),
        primitive(1),
        Instruction::StringCompare {
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
    )
}

fn literal_string_binary_artifact(
    result: ValueType,
    result_register: ValueType,
    operation: Instruction,
) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program(
        result,
        vec![string, string, result_register],
        Vec::new(),
        &[0x48, 0x69],
        vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::Const {
                dst: 1,
                constant: 0,
            },
            operation,
            Instruction::Return { value: 2 },
        ],
    )
}

pub(super) fn literal_string_hash_artifact() -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program(
        primitive(1),
        vec![string, primitive(1)],
        Vec::new(),
        &[0x48, 0x69],
        vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::StringHash { dst: 1, string: 0 },
            Instruction::Return { value: 1 },
        ],
    )
}

pub(super) fn long_literal_string_hash_artifact(code_units: &[u16]) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program(
        primitive(1),
        vec![string, primitive(1)],
        Vec::new(),
        code_units,
        vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::StringHash { dst: 1, string: 0 },
            Instruction::Return { value: 1 },
        ],
    )
}

pub(super) fn literal_string_concat_artifact() -> VerifiedArtifact {
    literal_string_concat_units_artifact(&[0x48, 0x69])
}

pub(super) fn reference_default_string_artifact(null: bool) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    let object = ValueType {
        kind: 7,
        flags: u8::from(null),
        nominal_type: TypeId(1),
    };
    let first = if null {
        Instruction::Const {
            dst: 0,
            constant: 1,
        }
    } else {
        Instruction::NewObject {
            dst: 0,
            type_ref: 1,
        }
    };
    literal_string_program_blocks_configured(
        string,
        vec![object, string],
        vec![Constant::Null],
        &[],
        vec![
            vec![first, Instruction::Jump { target: 1 }],
            vec![
                Instruction::StringValueOf {
                    form: 7,
                    dst: 1,
                    source: 0,
                },
                Instruction::Return { value: 1 },
            ],
        ],
        |artifact| {
            artifact.header.runtime_minor = 10;
            artifact.modules[0].constants.swap(0, 1);
            let mut bytes = artifact.bytes.to_vec();
            let start = bytes.len();
            bytes.extend_from_slice("demo.Класс".as_bytes());
            let end = bytes.len();
            artifact.bytes = Arc::from(bytes);
            let module = &mut artifact.modules[0];
            let name = module.strings.len() as u32;
            module.strings.push(ByteRange { start, end });
            module.types.push(NominalType::Class {
                flags: 2,
                generic_arity: 0,
                name,
                super_type: TypeId(u32::MAX),
                interfaces: vec![],
                field_start: 0,
                field_count: 0,
                method_start: 0,
                method_count: 0,
                initializer: None,
            });
            module.declared_types = module.types.len() as u32;
        },
    )
}

pub(super) fn scalar_string_value_artifact(form: u8, value: Constant) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program_blocks_configured(
        string,
        vec![
            primitive(match form {
                8 => 1,
                9 => 2,
                _ => form,
            }),
            string,
        ],
        vec![value],
        &[],
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::Jump { target: 1 },
            ],
            vec![
                Instruction::StringValueOf {
                    form,
                    dst: 1,
                    source: 0,
                },
                Instruction::Return { value: 1 },
            ],
        ],
        |artifact| match form {
            2 => artifact.header.runtime_minor = 3,
            3 => artifact.header.runtime_minor = 4,
            4 => artifact.header.runtime_minor = 12,
            8 | 9 => artifact.header.runtime_minor = 14,
            _ => {}
        },
    )
}

pub(super) fn literal_string_concat_units_artifact(code_units: &[u16]) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program_blocks(
        string,
        vec![string, string, string],
        Vec::new(),
        code_units,
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::Const {
                    dst: 1,
                    constant: 0,
                },
                Instruction::Jump { target: 1 },
            ],
            vec![
                Instruction::StringConcat {
                    dst: 2,
                    lhs: 0,
                    rhs: 1,
                },
                Instruction::Return { value: 2 },
            ],
        ],
    )
}

pub(super) fn literal_string_substring_artifact(start: i32, end: i32) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    let mut bounds = vec![start, end];
    bounds.sort_unstable_by_key(|value| value.to_le_bytes());
    bounds.dedup();
    let start_constant = bounds.iter().position(|value| *value == start).unwrap() as u32;
    let end_constant = bounds.iter().position(|value| *value == end).unwrap() as u32;
    let string_constant = bounds.len() as u32;
    literal_string_program_blocks(
        string,
        vec![string, primitive(1), primitive(1), string],
        bounds.into_iter().map(Constant::I32).collect(),
        &[0x48, 0x69],
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: string_constant,
                },
                Instruction::Const {
                    dst: 1,
                    constant: start_constant,
                },
                Instruction::Const {
                    dst: 2,
                    constant: end_constant,
                },
                Instruction::Jump { target: 1 },
            ],
            vec![
                Instruction::StringSubstring {
                    dst: 3,
                    string: 0,
                    start: 1,
                    end: 2,
                },
                Instruction::Return { value: 3 },
            ],
        ],
    )
}

pub(super) fn char_array_string_artifact(start: i32, end: i32) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    let character = primitive(6);
    let array = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(1),
    };
    let mut constants = vec![
        Constant::I32(5),
        Constant::I32(0),
        Constant::I32(1),
        Constant::I32(2),
        Constant::I32(3),
        Constant::I32(4),
        Constant::I32(start),
        Constant::I32(end),
        Constant::Char('A' as u16),
        Constant::Char(0xd83d),
        Constant::Char(0xde00),
        Constant::Char('Z' as u16),
        Constant::Char('!' as u16),
    ];
    constants.sort_by_key(crate::test_encode::encode_constant);
    constants.dedup_by(|left, right| left == right);
    let constant_id = |value: &Constant| {
        constants
            .iter()
            .position(|candidate| candidate == value)
            .unwrap() as u32
    };
    let length_id = constant_id(&Constant::I32(5));
    let index_ids = (0..5)
        .map(|value| constant_id(&Constant::I32(value)))
        .collect::<Vec<_>>();
    let start_id = constant_id(&Constant::I32(start));
    let end_id = constant_id(&Constant::I32(end));
    let character_ids = [
        constant_id(&Constant::Char('A' as u16)),
        constant_id(&Constant::Char(0xd83d)),
        constant_id(&Constant::Char(0xde00)),
        constant_id(&Constant::Char('Z' as u16)),
        constant_id(&Constant::Char('!' as u16)),
    ];
    literal_string_program_blocks_configured(
        string,
        vec![
            primitive(1),
            primitive(1),
            primitive(1),
            primitive(1),
            primitive(1),
            primitive(1),
            primitive(1),
            primitive(1),
            character,
            character,
            character,
            character,
            character,
            array,
            string,
            primitive(1),
            primitive(1),
        ],
        constants,
        &[],
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: length_id,
                },
                Instruction::Const {
                    dst: 1,
                    constant: index_ids[0],
                },
                Instruction::Const {
                    dst: 2,
                    constant: index_ids[1],
                },
                Instruction::Const {
                    dst: 3,
                    constant: index_ids[2],
                },
                Instruction::Const {
                    dst: 4,
                    constant: index_ids[3],
                },
                Instruction::Const {
                    dst: 5,
                    constant: index_ids[4],
                },
                Instruction::Const {
                    dst: 6,
                    constant: start_id,
                },
                Instruction::Const {
                    dst: 7,
                    constant: end_id,
                },
                Instruction::Const {
                    dst: 8,
                    constant: character_ids[0],
                },
                Instruction::Const {
                    dst: 9,
                    constant: character_ids[1],
                },
                Instruction::Const {
                    dst: 10,
                    constant: character_ids[2],
                },
                Instruction::Const {
                    dst: 11,
                    constant: character_ids[3],
                },
                Instruction::Const {
                    dst: 12,
                    constant: character_ids[4],
                },
                Instruction::Jump { target: 1 },
            ],
            vec![
                Instruction::NewArray {
                    dst: 13,
                    type_ref: 1,
                    length: 0,
                },
                Instruction::ArrayStore {
                    array: 13,
                    index: 1,
                    value: 8,
                },
                Instruction::ArrayStore {
                    array: 13,
                    index: 2,
                    value: 9,
                },
                Instruction::ArrayStore {
                    array: 13,
                    index: 3,
                    value: 10,
                },
                Instruction::ArrayStore {
                    array: 13,
                    index: 4,
                    value: 11,
                },
                Instruction::ArrayStore {
                    array: 13,
                    index: 5,
                    value: 12,
                },
                Instruction::ArrayLength { dst: 15, array: 13 },
                Instruction::Jump { target: 2 },
            ],
            vec![
                Instruction::StringFromCharArray {
                    dst: 14,
                    array: 13,
                    start: 6,
                    end: 7,
                },
                Instruction::Return { value: 14 },
            ],
        ],
        |artifact| {
            artifact.modules[0].types.push(NominalType::Array {
                storage: 0,
                name: 0,
                super_type: None,
                element: character,
            });
            artifact.modules[0].declared_types = 2;
        },
    )
}

pub(super) fn concat_and_waiting_host_artifact(byte_array: bool) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program_blocks_configured(
        primitive(0),
        vec![primitive(1)],
        Vec::new(),
        &[0x48, 0x69],
        vec![vec![Instruction::Return { value: u16::MAX }]],
        |artifact| {
            artifact.header.runtime_minor = 14;
            artifact.header.semantic_features = 0b1110;
            artifact.capabilities.push(Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 1,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
            artifact.manifest.maximum_coroutines = 3;
            artifact.manifest.maximum_call_depth = 1;
            artifact.manifest.required_stack_bytes = 256;
            let module = &mut artifact.modules[0];
            for _ in 0..2 {
                module.types.push(NominalType::Function {
                    name: 1,
                    flags: 1,
                    result: primitive(0),
                    parameters: Vec::new(),
                });
            }
            if let NominalType::Function { flags, .. } = &mut module.types[0] {
                *flags = 1;
            }
            module.declared_types = module.types.len() as u32;
            let mut root = function(0, 0, vec![primitive(1), primitive(1)], 0);
            root.flags = 1;
            root.block_count = 3;
            let host_value = if byte_array {
                let id = TypeId(module.types.len() as u32);
                module.types.push(NominalType::Array {
                    storage: 1,
                    name: 0,
                    element: primitive(1),
                    super_type: None,
                });
                module.declared_types = module.types.len() as u32;
                ValueType {
                    kind: 7,
                    flags: 0,
                    nominal_type: id,
                }
            } else {
                string
            };
            let mut host = function(1, 0, vec![host_value], 3);
            host.flags = 1;
            host.block_count = 2;
            let mut concat = function(2, 0, vec![string, string, string, string], 5);
            concat.flags = 1;
            concat.block_count = 4;
            module.functions = vec![root, host, concat];
            module.declared_functions = 3;
            install_owned_blocks(
                artifact,
                vec![
                    (
                        FunctionId(0),
                        vec![
                            Instruction::CoroutineSpawn {
                                dst: 0,
                                function_ref: 1,
                                args: Box::new([]),
                            },
                            Instruction::CoroutineSpawn {
                                dst: 1,
                                function_ref: 2,
                                args: Box::new([]),
                            },
                            Instruction::CoroutineJoin {
                                dst: u16::MAX,
                                coroutine: 0,
                                resume_block: 1,
                            },
                        ],
                    ),
                    (
                        FunctionId(0),
                        vec![Instruction::CoroutineJoin {
                            dst: u16::MAX,
                            coroutine: 1,
                            resume_block: 2,
                        }],
                    ),
                    (FunctionId(0), vec![Instruction::Return { value: u16::MAX }]),
                    (
                        FunctionId(1),
                        vec![Instruction::CapabilityCallAsync {
                            dst: 0,
                            capability: 0,
                            operation: 0,
                            args: Box::new([]),
                            resume_block: 4,
                        }],
                    ),
                    (FunctionId(1), vec![Instruction::Return { value: u16::MAX }]),
                    (
                        FunctionId(2),
                        vec![
                            Instruction::Const {
                                dst: 0,
                                constant: 0,
                            },
                            Instruction::Const {
                                dst: 1,
                                constant: 0,
                            },
                            Instruction::Jump { target: 6 },
                        ],
                    ),
                    (
                        FunctionId(2),
                        vec![
                            Instruction::StringConcat {
                                dst: 2,
                                lhs: 0,
                                rhs: 1,
                            },
                            Instruction::Jump { target: 7 },
                        ],
                    ),
                    (
                        FunctionId(2),
                        vec![
                            Instruction::StringConcat {
                                dst: 2,
                                lhs: 0,
                                rhs: 1,
                            },
                            Instruction::Jump { target: 8 },
                        ],
                    ),
                    (
                        FunctionId(2),
                        vec![
                            Instruction::StringConcat {
                                dst: 2,
                                lhs: 0,
                                rhs: 1,
                            },
                            Instruction::Return { value: u16::MAX },
                        ],
                    ),
                ],
            );
        },
    )
}

pub(super) fn repeated_concat_artifact(content_equality: bool) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    let comparison = if content_equality {
        Instruction::StringEquals {
            dst: 4,
            lhs: 2,
            rhs: 3,
        }
    } else {
        Instruction::RefNotEqual {
            dst: 4,
            lhs: 2,
            rhs: 3,
        }
    };
    literal_string_program_blocks(
        primitive(5),
        vec![string, string, string, string, primitive(5)],
        Vec::new(),
        &[0x48, 0x69],
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::Const {
                    dst: 1,
                    constant: 0,
                },
                Instruction::Jump { target: 1 },
            ],
            vec![
                Instruction::StringConcat {
                    dst: 2,
                    lhs: 0,
                    rhs: 1,
                },
                Instruction::Jump { target: 2 },
            ],
            vec![
                Instruction::StringConcat {
                    dst: 3,
                    lhs: 0,
                    rhs: 1,
                },
                Instruction::Jump { target: 3 },
            ],
            vec![comparison, Instruction::Return { value: 4 }],
        ],
    )
}

pub(super) fn unsigned_dynamic_string_compare_artifact() -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program_blocks(
        primitive(1),
        vec![
            string,
            primitive(1),
            primitive(1),
            string,
            string,
            primitive(1),
        ],
        vec![Constant::I32(0), Constant::I32(1), Constant::I32(2)],
        &[0xdfff, 0xe000],
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 3,
                },
                Instruction::Const {
                    dst: 1,
                    constant: 0,
                },
                Instruction::Const {
                    dst: 2,
                    constant: 1,
                },
                Instruction::Jump { target: 1 },
            ],
            vec![
                Instruction::StringSubstring {
                    dst: 3,
                    string: 0,
                    start: 1,
                    end: 2,
                },
                Instruction::Jump { target: 2 },
            ],
            vec![
                Instruction::Const {
                    dst: 1,
                    constant: 1,
                },
                Instruction::Const {
                    dst: 2,
                    constant: 2,
                },
                Instruction::Jump { target: 3 },
            ],
            vec![
                Instruction::StringSubstring {
                    dst: 4,
                    string: 0,
                    start: 1,
                    end: 2,
                },
                Instruction::Jump { target: 4 },
            ],
            vec![
                Instruction::StringCompare {
                    dst: 5,
                    lhs: 3,
                    rhs: 4,
                },
                Instruction::Return { value: 5 },
            ],
        ],
    )
}

fn literal_string_program(
    result: ValueType,
    registers: Vec<ValueType>,
    extra_constants: Vec<Constant>,
    literal_code_units: &[u16],
    instructions: Vec<Instruction>,
) -> VerifiedArtifact {
    literal_string_program_blocks(
        result,
        registers,
        extra_constants,
        literal_code_units,
        vec![instructions],
    )
}

fn literal_string_program_blocks(
    result: ValueType,
    registers: Vec<ValueType>,
    extra_constants: Vec<Constant>,
    literal_code_units: &[u16],
    programs: Vec<Vec<Instruction>>,
) -> VerifiedArtifact {
    literal_string_program_blocks_configured(
        result,
        registers,
        extra_constants,
        literal_code_units,
        programs,
        |_| {},
    )
}

fn literal_string_program_blocks_configured(
    result: ValueType,
    registers: Vec<ValueType>,
    extra_constants: Vec<Constant>,
    literal_code_units: &[u16],
    programs: Vec<Vec<Instruction>>,
    configure: impl FnOnce(&mut crate::artifact::DecodedArtifact),
) -> VerifiedArtifact {
    let mut decoded = crate::decode::records::decode_artifact(
        Arc::from(crate::test_support::two_module_vector()),
        &ArtifactLimits::default(),
    )
    .unwrap();
    let mut bytes = decoded.bytes.to_vec();
    let library_name_start = bytes.len();
    bytes.extend_from_slice(b"aaa");
    let library_name_end = bytes.len();
    let function_name_start = bytes.len();
    bytes.extend_from_slice(b"bbb");
    let function_name_end = bytes.len();
    let name_start = bytes.len();
    bytes.extend_from_slice(b"kotlin.String");
    let name_end = bytes.len();
    let literal_start = bytes.len();
    for code_unit in literal_code_units {
        bytes.extend_from_slice(&code_unit.to_le_bytes());
    }
    let literal_end = bytes.len();
    decoded.bytes = Arc::from(bytes);

    let library = &mut decoded.modules[1];
    library.strings[0] = ByteRange {
        start: library_name_start,
        end: library_name_end,
    };
    library.strings[1] = ByteRange {
        start: function_name_start,
        end: function_name_end,
    };
    let string_name = library.strings.len() as u32;
    library.strings.push(ByteRange {
        start: name_start,
        end: name_end,
    });
    library.types.push(NominalType::Class {
        flags: 2,
        generic_arity: 0,
        name: string_name,
        super_type: TypeId(u32::MAX),
        interfaces: Vec::new(),
        field_start: 0,
        field_count: 0,
        method_start: 0,
        method_count: 0,
        initializer: None,
    });
    library.exports.insert(
        0,
        Export {
            kind: 0,
            visibility: 1,
            name: string_name,
            local_symbol: 1,
            signature: TypeId(1),
        },
    );
    library.declared_types = 2;
    library.declared_exports = 2;

    let application = &mut decoded.modules[0];
    application.strings[string_name as usize] = ByteRange {
        start: name_start,
        end: name_end,
    };
    application.imports.clear();
    application.imports.push(Import {
        kind: 0,
        target_module: ModuleId(1),
        target_name: string_name,
        expected_signature: TypeId(0x8000_0000),
        target_hash: [0; 32],
    });
    application.declared_imports = 1;
    application.utf16_literals.push(ByteRange {
        start: literal_start,
        end: literal_end,
    });
    application.constants = extra_constants;
    application
        .constants
        .push(Constant::String(Utf16LiteralId(0)));
    let register_count = registers.len();
    application.types[0] = NominalType::Function {
        name: 1,
        flags: 0,
        result,
        parameters: Vec::new(),
    };
    let function = &mut application.functions[0];
    function.register_count = register_count as u16;
    function.parameter_count = 0;
    function.values = crate::artifact::scalar_values(registers);
    function.first_block = BlockId(0);
    function.block_count = programs.len() as u32;
    application.blocks.clear();
    application.code.clear();
    let mut maximum_block_cost = 0;
    for (block_id, instructions) in programs.into_iter().enumerate() {
        let fixed_cost = instructions
            .iter()
            .map(|instruction| instruction.fixed_cost().unwrap())
            .sum();
        maximum_block_cost = maximum_block_cost.max(fixed_cost);
        application.blocks.push(Block {
            owner_function: FunctionId(0),
            code_record: BlockId(block_id as u32),
            instruction_count: instructions.len() as u32,
            declared_fixed_cost: fixed_cost,
            flags: 1,
        });
        application.code.push(DecodedCode {
            bytes: ByteRange { start: 0, end: 0 },
            instructions: instructions.into_boxed_slice(),
            fixed_cost,
        });
    }
    decoded.manifest.maximum_block_cost = maximum_block_cost;
    decoded.manifest.minimum_slice_cost = maximum_block_cost;
    decoded.manifest.required_stack_bytes =
        super::image::frame_charge(&application.functions[0].values).unwrap() as u32;
    configure(&mut decoded);
    canonicalize_module_strings(&mut decoded, 0);

    install_runtime_exception_dependencies(&mut decoded);
    let bytes = crate::test_encode::encode_artifact_rehashed(decoded).unwrap();
    verify_artifact(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

fn canonicalize_module_strings(
    artifact: &mut crate::artifact::DecodedArtifact,
    module_index: usize,
) {
    let bytes = Arc::clone(&artifact.bytes);
    let module = &mut artifact.modules[module_index];
    let mut order: Vec<_> = (0..module.strings.len()).collect();
    order.sort_by(|left, right| {
        module.strings[*left]
            .slice(&bytes)
            .cmp(module.strings[*right].slice(&bytes))
    });
    let mut relocated = vec![0_u32; order.len()];
    for (new, old) in order.iter().copied().enumerate() {
        relocated[old] = new as u32;
    }
    module.strings = order.into_iter().map(|old| module.strings[old]).collect();
    let string = |old: u32| relocated[old as usize];
    module.name_string = string(module.name_string);
    for nominal in &mut module.types {
        match nominal {
            NominalType::Class { name, .. }
            | NominalType::Interface { name, .. }
            | NominalType::Array { name, .. }
            | NominalType::Function { name, .. }
            | NominalType::InlineValue { name, .. } => *name = string(*name),
        }
    }
    for import in &mut module.imports {
        import.target_name = string(import.target_name);
    }
    for export in &mut module.exports {
        export.name = string(export.name);
    }
    for field in &mut module.fields {
        field.name = string(field.name);
    }
    for function in &mut module.functions {
        function.name = string(function.name);
    }
    if module_index == 0 {
        for capability in &mut artifact.capabilities {
            capability.namespace = string(capability.namespace);
            capability.name = string(capability.name);
        }
    }
}

pub(super) fn string_capability_artifact(
    code_units: &[u16],
    dynamic: bool,
    duplicate_argument: bool,
) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    let (registers, programs, argument_register) = if dynamic {
        (
            vec![string, string, string],
            vec![
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: 0,
                    },
                    Instruction::Const {
                        dst: 1,
                        constant: 0,
                    },
                    Instruction::Jump { target: 1 },
                ],
                vec![
                    Instruction::StringConcat {
                        dst: 2,
                        lhs: 0,
                        rhs: 1,
                    },
                    Instruction::Jump { target: 2 },
                ],
                vec![Instruction::CapabilityCallAsync {
                    dst: u16::MAX,
                    capability: 0,
                    operation: 0,
                    args: if duplicate_argument {
                        vec![2, 2]
                    } else {
                        vec![2]
                    }
                    .into_boxed_slice(),
                    resume_block: 3,
                }],
                vec![Instruction::Return { value: u16::MAX }],
            ],
            2,
        )
    } else {
        (
            vec![string],
            vec![
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: 0,
                    },
                    Instruction::CapabilityCallAsync {
                        dst: u16::MAX,
                        capability: 0,
                        operation: 0,
                        args: if duplicate_argument {
                            vec![0, 0]
                        } else {
                            vec![0]
                        }
                        .into_boxed_slice(),
                        resume_block: 1,
                    },
                ],
                vec![Instruction::Return { value: u16::MAX }],
            ],
            0,
        )
    };
    let _ = argument_register;
    literal_string_program_blocks_configured(
        primitive(0),
        registers,
        Vec::new(),
        code_units,
        programs,
        |artifact| {
            artifact.header.semantic_features = 0b1110;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 1,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
            let NominalType::Function { flags, .. } = &mut artifact.modules[0].types[0] else {
                unreachable!();
            };
            *flags = 1;
            artifact.modules[0].functions[0].flags = 1;
        },
    )
}

pub(super) fn string_response_capability_artifact() -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program_blocks_configured(
        primitive(1),
        vec![string, primitive(1)],
        Vec::new(),
        &[],
        vec![
            vec![Instruction::CapabilityCallAsync {
                dst: 0,
                capability: 0,
                operation: 0,
                args: Box::new([]),
                resume_block: 1,
            }],
            vec![
                Instruction::StringHash { dst: 1, string: 0 },
                Instruction::Return { value: 1 },
            ],
        ],
        |artifact| {
            artifact.header.semantic_features = 0b1110;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 1,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
            let NominalType::Function { flags, .. } = &mut artifact.modules[0].types[0] else {
                unreachable!();
            };
            *flags = 1;
            artifact.modules[0].functions[0].flags = 1;
        },
    )
}

pub(super) fn string_response_loop_artifact(maximum_requests: u32) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program_blocks_configured(
        primitive(0),
        vec![string],
        Vec::new(),
        &[],
        vec![vec![Instruction::CapabilityCallAsync {
            dst: 0,
            capability: 0,
            operation: 0,
            args: Box::new([]),
            resume_block: 0,
        }]],
        |artifact| {
            artifact.header.semantic_features = 0b1110;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 1,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = maximum_requests;
            let NominalType::Function { flags, .. } = &mut artifact.modules[0].types[0] else {
                unreachable!();
            };
            *flags = 1;
            artifact.modules[0].functions[0].flags = 1;
            artifact.modules[0].blocks[0].flags = 1;
        },
    )
}

pub(super) fn terminal_conformance_artifact(output: &[u16]) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program_blocks_configured(
        primitive(1),
        vec![string, string, primitive(1)],
        Vec::new(),
        output,
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::CapabilityCallAsync {
                    dst: u16::MAX,
                    capability: 0,
                    operation: 0,
                    args: vec![0].into_boxed_slice(),
                    resume_block: 1,
                },
            ],
            vec![Instruction::CapabilityCallAsync {
                dst: u16::MAX,
                capability: 0,
                operation: 1,
                args: vec![0].into_boxed_slice(),
                resume_block: 2,
            }],
            vec![Instruction::CapabilityCallAsync {
                dst: 1,
                capability: 0,
                operation: 2,
                args: Box::new([]),
                resume_block: 3,
            }],
            vec![
                Instruction::StringHash { dst: 2, string: 1 },
                Instruction::Return { value: 2 },
            ],
        ],
        |artifact| {
            let mut bytes = artifact.bytes.to_vec();
            let namespace_start = bytes.len();
            bytes.extend_from_slice(b"compukter");
            let namespace_end = bytes.len();
            let name_start = bytes.len();
            bytes.extend_from_slice(b"terminal");
            let name_end = bytes.len();
            artifact.bytes = Arc::from(bytes);
            artifact.modules[0].strings[0] = ByteRange {
                start: namespace_start,
                end: namespace_end,
            };
            artifact.modules[0].strings[1] = ByteRange {
                start: name_start,
                end: name_end,
            };
            artifact.header.semantic_features = 0b1110;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 3,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 3;
            let NominalType::Function { flags, .. } = &mut artifact.modules[0].types[0] else {
                unreachable!();
            };
            *flags = 1;
            artifact.modules[0].functions[0].flags = 1;
        },
    )
}

pub(crate) fn raw_terminal_conformance_artifact(
    output: &[u16],
    maximum_host_requests: u32,
) -> VerifiedArtifact {
    raw_terminal_conformance_artifact_configured(output, maximum_host_requests, None)
}

pub(crate) fn submitted_line_terminal_artifact(limit: i32) -> VerifiedArtifact {
    raw_terminal_conformance_artifact_configured(&[], 1, Some(limit))
}

fn raw_terminal_conformance_artifact_configured(
    output: &[u16],
    maximum_host_requests: u32,
    submitted_line_limit: Option<i32>,
) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program_blocks_configured(
        primitive(1),
        vec![
            string,
            primitive(1),
            string,
            primitive(1),
            primitive(1),
            primitive(1),
        ],
        submitted_line_limit
            .into_iter()
            .map(Constant::I32)
            .collect(),
        output,
        if submitted_line_limit.is_some() {
            vec![
                vec![
                    Instruction::Const {
                        dst: 3,
                        constant: 0,
                    },
                    Instruction::CapabilityCallAsync {
                        dst: 1,
                        capability: 0,
                        operation: 18,
                        args: Box::new([3]),
                        resume_block: 1,
                    },
                ],
                vec![
                    Instruction::CapabilityCallSync {
                        dst: 2,
                        capability: 0,
                        operation: 4,
                        args: Box::new([]),
                    },
                    Instruction::CapabilityCallSync {
                        dst: u16::MAX,
                        capability: 0,
                        operation: 8,
                        args: Box::new([]),
                    },
                    Instruction::CapabilityCallSync {
                        dst: u16::MAX,
                        capability: 0,
                        operation: 0,
                        args: Box::new([2]),
                    },
                    Instruction::Return { value: 1 },
                ],
            ]
        } else {
            vec![
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: 0,
                    },
                    Instruction::CapabilityCallSync {
                        dst: u16::MAX,
                        capability: 0,
                        operation: 0,
                        args: vec![0].into_boxed_slice(),
                    },
                    Instruction::CapabilityCallAsync {
                        dst: 1,
                        capability: 0,
                        operation: 3,
                        args: Box::new([]),
                        resume_block: 1,
                    },
                ],
                vec![
                    Instruction::CapabilityCallSync {
                        dst: 2,
                        capability: 0,
                        operation: 4,
                        args: Box::new([]),
                    },
                    Instruction::CapabilityCallSync {
                        dst: u16::MAX,
                        capability: 0,
                        operation: 8,
                        args: Box::new([]),
                    },
                    Instruction::CapabilityCallAsync {
                        dst: 1,
                        capability: 0,
                        operation: 3,
                        args: Box::new([]),
                        resume_block: 2,
                    },
                ],
                vec![
                    Instruction::CapabilityCallSync {
                        dst: 3,
                        capability: 0,
                        operation: 5,
                        args: Box::new([]),
                    },
                    Instruction::CapabilityCallSync {
                        dst: 4,
                        capability: 0,
                        operation: 6,
                        args: Box::new([]),
                    },
                    Instruction::CapabilityCallSync {
                        dst: 5,
                        capability: 0,
                        operation: 7,
                        args: Box::new([]),
                    },
                    Instruction::CapabilityCallSync {
                        dst: u16::MAX,
                        capability: 0,
                        operation: 8,
                        args: Box::new([]),
                    },
                    Instruction::Return { value: 3 },
                ],
            ]
        },
        |artifact| {
            let mut bytes = artifact.bytes.to_vec();
            let namespace_start = bytes.len();
            bytes.extend_from_slice(b"compukter");
            let namespace_end = bytes.len();
            let name_start = bytes.len();
            bytes.extend_from_slice(b"terminal");
            let name_end = bytes.len();
            artifact.bytes = Arc::from(bytes);
            artifact.modules[0].strings[0] = ByteRange {
                start: namespace_start,
                end: namespace_end,
            };
            artifact.modules[0].strings[1] = ByteRange {
                start: name_start,
                end: name_end,
            };
            artifact.header.semantic_features = 0b1110;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 2,
                minimum_abi_minor: if submitted_line_limit.is_some() { 2 } else { 0 },
                flags: 1,
                operation_count: if submitted_line_limit.is_some() {
                    19
                } else {
                    9
                },
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = maximum_host_requests;
            let NominalType::Function { flags, .. } = &mut artifact.modules[0].types[0] else {
                unreachable!();
            };
            *flags = 1;
            artifact.modules[0].functions[0].flags = 1;
        },
    )
}

pub(crate) fn stdio_conformance_artifact(stderr: &[u16]) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program_blocks_configured(
        primitive(1),
        vec![string, string, primitive(1)],
        Vec::new(),
        stderr,
        vec![
            vec![Instruction::CapabilityCallAsync {
                dst: 0,
                capability: 0,
                operation: 0,
                args: Box::new([]),
                resume_block: 1,
            }],
            vec![
                Instruction::Const {
                    dst: 1,
                    constant: 0,
                },
                Instruction::CapabilityCallSync {
                    dst: u16::MAX,
                    capability: 0,
                    operation: 1,
                    args: Box::new([0]),
                },
                Instruction::CapabilityCallSync {
                    dst: u16::MAX,
                    capability: 0,
                    operation: 2,
                    args: Box::new([1]),
                },
                Instruction::StringHash { dst: 2, string: 0 },
                Instruction::Return { value: 2 },
            ],
        ],
        |artifact| {
            let mut bytes = artifact.bytes.to_vec();
            let namespace_start = bytes.len();
            bytes.extend_from_slice(b"compukter");
            let namespace_end = bytes.len();
            let name_start = bytes.len();
            bytes.extend_from_slice(b"stdio");
            let name_end = bytes.len();
            artifact.bytes = Arc::from(bytes);
            artifact.modules[0].strings[0] = ByteRange {
                start: namespace_start,
                end: namespace_end,
            };
            artifact.modules[0].strings[1] = ByteRange {
                start: name_start,
                end: name_end,
            };
            artifact.header.semantic_features = 0b1110;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 3,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 3;
            let NominalType::Function { flags, .. } = &mut artifact.modules[0].types[0] else {
                unreachable!();
            };
            *flags = 1;
            artifact.modules[0].functions[0].flags = 1;
        },
    )
}

pub(crate) fn positional_terminal_artifact() -> VerifiedArtifact {
    positional_terminal_with_observation(None)
}

pub(crate) fn positional_terminal_observation_artifact(operation: u32) -> VerifiedArtifact {
    positional_terminal_with_observation(Some(operation))
}

fn positional_terminal_with_observation(observation: Option<u32>) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    let mut constants = vec![
        Constant::I32(50),
        Constant::I32(6),
        Constant::I32(3),
        Constant::I32(4),
        Constant::I32(1),
        Constant::I32(2),
        Constant::Bool(false),
        Constant::Char('Q' as u16),
    ];
    constants.sort_by_key(crate::test_encode::encode_constant);
    let constant_id = |value: &Constant| {
        constants
            .iter()
            .position(|candidate| candidate == value)
            .unwrap() as u32
    };
    let x_id = constant_id(&Constant::I32(50));
    let y_id = constant_id(&Constant::I32(6));
    let foreground_id = constant_id(&Constant::I32(3));
    let background_id = constant_id(&Constant::I32(4));
    let one_id = constant_id(&Constant::I32(1));
    let two_id = constant_id(&Constant::I32(2));
    let hidden_id = constant_id(&Constant::Bool(false));
    let fill_id = constant_id(&Constant::Char('Q' as u16));
    let string_id = constants.len() as u32;
    literal_string_program_blocks_configured(
        if observation.is_some() {
            primitive(1)
        } else {
            primitive(0)
        },
        vec![
            string,
            primitive(1),
            primitive(1),
            primitive(5),
            primitive(1),
            primitive(1),
            primitive(1),
            primitive(1),
            primitive(6),
        ],
        constants,
        &[0xd83d, 0xde00, 'Z' as u16],
        vec![{
            let mut instructions = vec![
                Instruction::Const {
                    dst: 0,
                    constant: string_id,
                },
                Instruction::Const {
                    dst: 1,
                    constant: x_id,
                },
                Instruction::Const {
                    dst: 2,
                    constant: y_id,
                },
                Instruction::Const {
                    dst: 3,
                    constant: hidden_id,
                },
                Instruction::Const {
                    dst: 4,
                    constant: foreground_id,
                },
                Instruction::Const {
                    dst: 5,
                    constant: background_id,
                },
                Instruction::Const {
                    dst: 6,
                    constant: one_id,
                },
                Instruction::Const {
                    dst: 7,
                    constant: two_id,
                },
                Instruction::Const {
                    dst: 8,
                    constant: fill_id,
                },
                Instruction::CapabilityCallSync {
                    dst: u16::MAX,
                    capability: 0,
                    operation: 9,
                    args: Box::new([1, 2]),
                },
                Instruction::CapabilityCallSync {
                    dst: u16::MAX,
                    capability: 0,
                    operation: 10,
                    args: Box::new([3]),
                },
                Instruction::CapabilityCallSync {
                    dst: u16::MAX,
                    capability: 0,
                    operation: 11,
                    args: Box::new([4, 5]),
                },
                Instruction::CapabilityCallSync {
                    dst: u16::MAX,
                    capability: 0,
                    operation: 12,
                    args: Box::new([1, 2, 0]),
                },
                Instruction::CapabilityCallSync {
                    dst: u16::MAX,
                    capability: 0,
                    operation: 13,
                    args: Box::new([6, 7, 7, 7, 8]),
                },
            ];
            if let Some(operation) = observation {
                instructions.push(Instruction::CapabilityCallSync {
                    dst: 1,
                    capability: 0,
                    operation,
                    args: Box::new([]),
                });
            }
            instructions.push(Instruction::Return {
                value: if observation.is_some() { 1 } else { u16::MAX },
            });
            instructions
        }],
        |artifact| {
            let mut bytes = artifact.bytes.to_vec();
            let namespace_start = bytes.len();
            bytes.extend_from_slice(b"compukter");
            let namespace_end = bytes.len();
            let name_start = bytes.len();
            bytes.extend_from_slice(b"terminal");
            let name_end = bytes.len();
            artifact.bytes = Arc::from(bytes);
            artifact.modules[0].strings[0] = ByteRange {
                start: namespace_start,
                end: namespace_end,
            };
            artifact.modules[0].strings[1] = ByteRange {
                start: name_start,
                end: name_end,
            };
            artifact.header.semantic_features = 0b1100;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 2,
                minimum_abi_minor: if observation.is_some() { 1 } else { 0 },
                flags: 1,
                operation_count: if observation.is_some() { 18 } else { 14 },
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = if observation.is_some() { 6 } else { 5 };
        },
    )
}

pub(crate) fn process_terminal_child_artifact() -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    let marker = "nested child ran\n".encode_utf16().collect::<Vec<_>>();
    literal_string_program_blocks_configured(
        primitive(0),
        vec![string],
        Vec::new(),
        &marker,
        vec![vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::CapabilityCallSync {
                dst: u16::MAX,
                capability: 0,
                operation: 0,
                args: Box::new([0]),
            },
            Instruction::Return { value: u16::MAX },
        ]],
        |artifact| {
            let mut bytes = artifact.bytes.to_vec();
            let namespace_start = bytes.len();
            bytes.extend_from_slice(b"compukter");
            let namespace_end = bytes.len();
            let name_start = bytes.len();
            bytes.extend_from_slice(b"terminal");
            let name_end = bytes.len();
            artifact.bytes = Arc::from(bytes);
            artifact.modules[0].strings[0] = ByteRange {
                start: namespace_start,
                end: namespace_end,
            };
            artifact.modules[0].strings[1] = ByteRange {
                start: name_start,
                end: name_end,
            };
            artifact.header.semantic_features = 0b1100;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 2,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 9,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
        },
    )
}

pub(crate) fn process_copy_executable_artifact() -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    let destination = "/home/hello".encode_utf16().collect::<Vec<_>>();
    let source = "/bin/hello".encode_utf16().collect::<Vec<_>>();
    literal_string_program_blocks_configured(
        primitive(1),
        vec![string, string, primitive(1)],
        Vec::new(),
        &source,
        vec![vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::Const {
                dst: 1,
                constant: 1,
            },
            Instruction::CapabilityCallSync {
                dst: 2,
                capability: 0,
                operation: 7,
                args: Box::new([0, 1]),
            },
            Instruction::Return { value: 2 },
        ]],
        |artifact| {
            let mut bytes = artifact.bytes.to_vec();
            let namespace_start = bytes.len();
            bytes.extend_from_slice(b"compukter");
            let namespace_end = bytes.len();
            let name_start = bytes.len();
            bytes.extend_from_slice(b"filesystem");
            let name_end = bytes.len();
            let source_start = bytes.len();
            for unit in &destination {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            let source_end = bytes.len();
            artifact.bytes = Arc::from(bytes);

            let application = &mut artifact.modules[0];
            application.strings[0] = ByteRange {
                start: namespace_start,
                end: namespace_end,
            };
            application.strings[1] = ByteRange {
                start: name_start,
                end: name_end,
            };
            application.utf16_literals.push(ByteRange {
                start: source_start,
                end: source_end,
            });
            application
                .constants
                .push(Constant::String(Utf16LiteralId(1)));
            artifact.header.semantic_features = 0b1100;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 8,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
        },
    )
}

pub(crate) fn process_v2_run_artifact(path: &[u16], encoded_args: &[u16]) -> VerifiedArtifact {
    process_launch_artifact(path, encoded_args, 0)
}

pub(crate) fn process_v3_exec_artifact(path: &[u16], encoded_args: &[u16]) -> VerifiedArtifact {
    process_launch_artifact(path, encoded_args, 3)
}

pub(crate) fn process_v4_spawn_artifact(path: &[u16]) -> VerifiedArtifact {
    process_launch_artifact(path, &[0, 0], 4)
}
fn process_launch_artifact(path: &[u16], encoded_args: &[u16], operation: u32) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program_blocks_configured(
        primitive(1),
        vec![string, string, primitive(1)],
        Vec::new(),
        path,
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::Const {
                    dst: 1,
                    constant: 1,
                },
                Instruction::CapabilityCallAsync {
                    dst: 2,
                    capability: 0,
                    operation,
                    args: Box::new([0, 1]),
                    resume_block: 1,
                },
            ],
            vec![Instruction::Return { value: 2 }],
        ],
        |artifact| {
            let mut bytes = artifact.bytes.to_vec();
            let namespace_start = bytes.len();
            bytes.extend_from_slice(b"compukter");
            let namespace_end = bytes.len();
            let name_start = bytes.len();
            bytes.extend_from_slice(b"process");
            let name_end = bytes.len();
            let args_start = bytes.len();
            for unit in encoded_args {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            let args_end = bytes.len();
            artifact.bytes = Arc::from(bytes);
            let application = &mut artifact.modules[0];
            application.strings[0] = ByteRange {
                start: namespace_start,
                end: namespace_end,
            };
            application.strings[1] = ByteRange {
                start: name_start,
                end: name_end,
            };
            let path_range = application.utf16_literals[0];
            let args_range = ByteRange {
                start: args_start,
                end: args_end,
            };
            if encoded_args < path {
                application.utf16_literals = vec![args_range, path_range];
                application.constants = vec![
                    Constant::String(Utf16LiteralId(0)),
                    Constant::String(Utf16LiteralId(1)),
                ];
                let Instruction::Const { constant, .. } = &mut application.code[0].instructions[0]
                else {
                    unreachable!()
                };
                *constant = 1;
                let Instruction::Const { constant, .. } = &mut application.code[0].instructions[1]
                else {
                    unreachable!()
                };
                *constant = 0;
            } else {
                application.utf16_literals.push(args_range);
                application
                    .constants
                    .push(Constant::String(Utf16LiteralId(1)));
            }
            artifact.header.semantic_features = 0b1110;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: match operation {
                    0 => 2,
                    3 => 3,
                    _ => 4,
                },
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: match operation {
                    0 => 3,
                    3 => 4,
                    _ => 19,
                },
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
            let NominalType::Function { flags, .. } = &mut application.types[0] else {
                unreachable!()
            };
            *flags = 1;
            application.functions[0].flags = 1;
        },
    )
}

pub(crate) fn process_v2_exit_artifact(code: i32) -> VerifiedArtifact {
    literal_string_program_blocks_configured(
        primitive(0),
        vec![primitive(1)],
        vec![Constant::I32(code)],
        &[],
        vec![vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::CapabilityCallSync {
                dst: u16::MAX,
                capability: 0,
                operation: 2,
                args: Box::new([0]),
            },
            Instruction::Return { value: u16::MAX },
        ]],
        |artifact| {
            let mut bytes = artifact.bytes.to_vec();
            let namespace_start = bytes.len();
            bytes.extend_from_slice(b"compukter");
            let namespace_end = bytes.len();
            let name_start = bytes.len();
            bytes.extend_from_slice(b"process");
            let name_end = bytes.len();
            artifact.bytes = Arc::from(bytes);
            artifact.modules[0].strings[0] = ByteRange {
                start: namespace_start,
                end: namespace_end,
            };
            artifact.modules[0].strings[1] = ByteRange {
                start: name_start,
                end: name_end,
            };
            artifact.header.semantic_features = 0b1100;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 2,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 3,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
        },
    )
}

pub(crate) fn compiler_compile_artifact(source: &[u16], output: &[u16]) -> VerifiedArtifact {
    compiler_compile_artifact_with_abi(source, output, false)
}

pub(crate) fn compiler_compile_v2_artifact(source: &[u16], output: &[u16]) -> VerifiedArtifact {
    compiler_compile_artifact_with_abi(source, output, true)
}

fn compiler_compile_artifact_with_abi(
    source: &[u16],
    output: &[u16],
    paired: bool,
) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program_blocks_configured(
        primitive(1),
        vec![
            string,
            string,
            if paired { string } else { primitive(1) },
            primitive(1),
        ],
        Vec::new(),
        output,
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 1,
                },
                Instruction::Const {
                    dst: 1,
                    constant: 0,
                },
                Instruction::CapabilityCallAsync {
                    dst: 2,
                    capability: 0,
                    operation: 0,
                    args: Box::new([0, 1]),
                    resume_block: 1,
                },
            ],
            if paired {
                vec![
                    Instruction::StringHash { dst: 3, string: 2 },
                    Instruction::Return { value: 3 },
                ]
            } else {
                vec![Instruction::Return { value: 2 }]
            },
        ],
        |artifact| {
            let mut bytes = artifact.bytes.to_vec();
            let namespace_start = bytes.len();
            bytes.extend_from_slice(b"compukter");
            let namespace_end = bytes.len();
            let name_start = bytes.len();
            bytes.extend_from_slice(b"compiler");
            let name_end = bytes.len();
            let source_start = bytes.len();
            for unit in source {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            let source_end = bytes.len();
            artifact.bytes = Arc::from(bytes);
            let application = &mut artifact.modules[0];
            application.strings[0] = ByteRange {
                start: name_start,
                end: name_end,
            };
            application.strings[1] = ByteRange {
                start: namespace_start,
                end: namespace_end,
            };
            application.utf16_literals.push(ByteRange {
                start: source_start,
                end: source_end,
            });
            application
                .constants
                .push(Constant::String(Utf16LiteralId(1)));
            artifact.header.semantic_features = 0b1110;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 1,
                name: 0,
                abi_major: if paired { 2 } else { 1 },
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: if paired { 1 } else { 2 },
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
            let NominalType::Function { flags, .. } = &mut application.types[0] else {
                unreachable!();
            };
            *flags = 1;
            application.functions[0].flags = 1;
        },
    )
}

pub(crate) fn filesystem_conformance_artifact() -> VerifiedArtifact {
    filesystem_marker_artifact("fun main() = 42\n")
}

pub(crate) fn filesystem_alternate_marker_artifact() -> VerifiedArtifact {
    filesystem_marker_artifact("fun main() = 7\n")
}

pub(crate) fn filesystem_compilation_source_artifact() -> VerifiedArtifact {
    filesystem_marker_artifact("fun main() {}\n")
}

pub(crate) fn filesystem_write_text_artifact(path: &str, content: &str) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    let path = path.encode_utf16().collect::<Vec<_>>();
    let content = content.encode_utf16().collect::<Vec<_>>();
    literal_string_program_blocks_configured(
        primitive(1),
        vec![string, string, primitive(1)],
        Vec::new(),
        &path,
        vec![vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::Const {
                dst: 1,
                constant: 1,
            },
            Instruction::CapabilityCallSync {
                dst: 2,
                capability: 0,
                operation: 3,
                args: Box::new([0, 1]),
            },
            Instruction::Return { value: 2 },
        ]],
        |artifact| {
            let mut bytes = artifact.bytes.to_vec();
            let namespace_start = bytes.len();
            bytes.extend_from_slice(b"compukter");
            let namespace_end = bytes.len();
            let name_start = bytes.len();
            bytes.extend_from_slice(b"filesystem");
            let name_end = bytes.len();
            let content_start = bytes.len();
            for unit in &content {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            let content_end = bytes.len();
            artifact.bytes = Arc::from(bytes);

            let application = &mut artifact.modules[0];
            application.strings[0] = ByteRange {
                start: namespace_start,
                end: namespace_end,
            };
            application.strings[1] = ByteRange {
                start: name_start,
                end: name_end,
            };
            application.utf16_literals.push(ByteRange {
                start: content_start,
                end: content_end,
            });
            application
                .constants
                .push(Constant::String(Utf16LiteralId(1)));
            artifact.header.semantic_features = 0b1100;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 7,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
        },
    )
}

fn filesystem_marker_artifact(content: &str) -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    let directory = "/home/project".encode_utf16().collect::<Vec<_>>();
    let file = "/home/project/main.kt".encode_utf16().collect::<Vec<_>>();
    let content = content.encode_utf16().collect::<Vec<_>>();
    literal_string_program_blocks_configured(
        primitive(1),
        vec![
            string,
            string,
            string,
            primitive(1),
            primitive(1),
            string,
            string,
            primitive(1),
            primitive(1),
            primitive(1),
        ],
        Vec::new(),
        &directory,
        vec![vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::Const {
                dst: 1,
                constant: 1,
            },
            Instruction::Const {
                dst: 2,
                constant: 2,
            },
            Instruction::CapabilityCallSync {
                dst: 3,
                capability: 0,
                operation: 4,
                args: Box::new([0]),
            },
            Instruction::CapabilityCallSync {
                dst: 4,
                capability: 0,
                operation: 3,
                args: Box::new([1, 2]),
            },
            Instruction::CapabilityCallSync {
                dst: 5,
                capability: 0,
                operation: 2,
                args: Box::new([1]),
            },
            Instruction::CapabilityCallSync {
                dst: 6,
                capability: 0,
                operation: 1,
                args: Box::new([0]),
            },
            Instruction::StringHash { dst: 7, string: 5 },
            Instruction::StringHash { dst: 8, string: 6 },
            Instruction::Add {
                form: 1,
                dst: 9,
                lhs: 7,
                rhs: 8,
            },
            Instruction::Return { value: 9 },
        ]],
        |artifact| {
            let mut bytes = artifact.bytes.to_vec();
            let namespace_start = bytes.len();
            bytes.extend_from_slice(b"compukter");
            let namespace_end = bytes.len();
            let name_start = bytes.len();
            bytes.extend_from_slice(b"filesystem");
            let name_end = bytes.len();
            let file_start = bytes.len();
            for unit in &file {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            let file_end = bytes.len();
            let content_start = bytes.len();
            for unit in &content {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            let content_end = bytes.len();
            artifact.bytes = Arc::from(bytes);

            let application = &mut artifact.modules[0];
            application.strings[0] = ByteRange {
                start: namespace_start,
                end: namespace_end,
            };
            application.strings[1] = ByteRange {
                start: name_start,
                end: name_end,
            };
            application.utf16_literals.push(ByteRange {
                start: file_start,
                end: file_end,
            });
            application.utf16_literals.push(ByteRange {
                start: content_start,
                end: content_end,
            });
            application
                .constants
                .push(Constant::String(Utf16LiteralId(1)));
            application
                .constants
                .push(Constant::String(Utf16LiteralId(2)));
            artifact.header.semantic_features = 0b1100;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 7,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 4;
        },
    )
}

pub(crate) fn filesystem_recovery_reader_artifact() -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    let file = "/home/project/main.kt".encode_utf16().collect::<Vec<_>>();
    literal_string_program_blocks_configured(
        primitive(1),
        vec![string, string, primitive(1)],
        Vec::new(),
        &file,
        vec![vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::CapabilityCallSync {
                dst: 1,
                capability: 0,
                operation: 2,
                args: Box::new([0]),
            },
            Instruction::StringHash { dst: 2, string: 1 },
            Instruction::Return { value: 2 },
        ]],
        |artifact| {
            let mut bytes = artifact.bytes.to_vec();
            let namespace_start = bytes.len();
            bytes.extend_from_slice(b"compukter");
            let namespace_end = bytes.len();
            let name_start = bytes.len();
            bytes.extend_from_slice(b"filesystem");
            let name_end = bytes.len();
            artifact.bytes = Arc::from(bytes);

            let application = &mut artifact.modules[0];
            application.strings[0] = ByteRange {
                start: namespace_start,
                end: namespace_end,
            };
            application.strings[1] = ByteRange {
                start: name_start,
                end: name_end,
            };
            artifact.header.semantic_features = 0b1100;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 7,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
        },
    )
}

pub(super) fn string_response_gc_retry_artifact() -> VerifiedArtifact {
    let string = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    };
    literal_string_program_blocks_configured(
        primitive(1),
        vec![string, string, string, string, primitive(1)],
        Vec::new(),
        &[0x0100; 8],
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::Const {
                    dst: 1,
                    constant: 0,
                },
                Instruction::Jump { target: 1 },
            ],
            vec![
                Instruction::StringConcat {
                    dst: 2,
                    lhs: 0,
                    rhs: 1,
                },
                Instruction::Jump { target: 2 },
            ],
            vec![
                Instruction::Const {
                    dst: 2,
                    constant: 0,
                },
                Instruction::CapabilityCallAsync {
                    dst: 3,
                    capability: 0,
                    operation: 0,
                    args: Box::new([]),
                    resume_block: 3,
                },
            ],
            vec![
                Instruction::StringHash { dst: 4, string: 3 },
                Instruction::Return { value: 4 },
            ],
        ],
        |artifact| {
            artifact.header.semantic_features = 0b1110;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 1,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
            let NominalType::Function { flags, .. } = &mut artifact.modules[0].types[0] else {
                unreachable!();
            };
            *flags = 1;
            artifact.modules[0].functions[0].flags = 1;
        },
    )
}

pub(super) fn portable_layout_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let base_reference = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        artifact.modules[0].types.extend([
            NominalType::Class {
                flags: 0,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(u32::MAX),
                interfaces: Vec::new(),
                field_start: 0,
                field_count: 2,
                method_start: 0,
                method_count: 0,
                initializer: None,
            },
            NominalType::Class {
                flags: 0,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(1),
                interfaces: Vec::new(),
                field_start: 2,
                field_count: 3,
                method_start: 0,
                method_count: 0,
                initializer: None,
            },
            NominalType::Array {
                storage: 0,
                name: 0,
                super_type: None,
                element: primitive(6),
            },
        ]);
        artifact.modules[0].declared_types = 4;
        artifact.modules[0].fields = vec![
            Field {
                owner: TypeId(1),
                name: 0,
                value_type: primitive(2),
                flags: 0,
            },
            Field {
                owner: TypeId(1),
                name: 0,
                value_type: primitive(5),
                flags: 0,
            },
            Field {
                owner: TypeId(2),
                name: 0,
                value_type: primitive(6),
                flags: 0,
            },
            Field {
                owner: TypeId(2),
                name: 0,
                value_type: base_reference,
                flags: 0,
            },
            Field {
                owner: TypeId(2),
                name: 0,
                value_type: primitive(1),
                flags: 2,
            },
        ];
        artifact.modules[0].utf16_literals = vec![ByteRange { start: 0, end: 4 }];
        configure_stack(artifact, 0, 1);
    })
}

pub(super) fn object_allocation_artifact(field_count: u32) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let reference = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: reference,
            parameters: Vec::new(),
        };
        artifact.modules[0].types.push(NominalType::Class {
            flags: 0,
            generic_arity: 0,
            name: 0,
            super_type: TypeId(u32::MAX),
            interfaces: Vec::new(),
            field_start: 0,
            field_count,
            method_start: 0,
            method_count: 0,
            initializer: None,
        });
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].fields = (0..field_count)
            .map(|_| Field {
                owner: TypeId(1),
                name: 0,
                value_type: reference,
                flags: 0,
            })
            .collect();
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 1;
        function.values = crate::artifact::scalar_values(vec![reference]);
        let instructions = vec![
            Instruction::NewObject {
                dst: 0,
                type_ref: 1,
            },
            Instruction::Return { value: 0 },
        ];
        let fixed_cost = instructions
            .iter()
            .map(|instruction| instruction.fixed_cost().unwrap())
            .sum();
        artifact.modules[0].blocks[0].instruction_count = instructions.len() as u32;
        artifact.modules[0].blocks[0].declared_fixed_cost = fixed_cost;
        artifact.modules[0].code[0].instructions = instructions.into_boxed_slice();
        artifact.modules[0].code[0].fixed_cost = fixed_cost;
        artifact.manifest.maximum_block_cost = fixed_cost;
        artifact.manifest.minimum_slice_cost = fixed_cost;
        configure_stack(artifact, 1, 1);
    })
}

pub(super) fn gc_retry_artifact() -> VerifiedArtifact {
    gc_retry_with_result(false)
}

pub(crate) fn gc_retry_unit_artifact() -> VerifiedArtifact {
    gc_retry_with_result(true)
}

fn gc_retry_with_result(unit: bool) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let reference = ValueType {
            kind: 7,
            flags: 1,
            nominal_type: TypeId(1),
        };
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: if unit { primitive(0) } else { reference },
            parameters: Vec::new(),
        };
        artifact.modules[0]
            .types
            .push(plain_class(TypeId(u32::MAX), 0, 2));
        artifact.modules[0].declared_types = 2;
        // Sixteen payload bytes keep this fixture larger than half its 32-byte heap.
        artifact.modules[0].fields = (0..2)
            .map(|name| Field {
                owner: TypeId(1),
                name,
                value_type: primitive(2),
                flags: 0,
            })
            .collect();
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 1;
        function.values = crate::artifact::scalar_values(vec![reference]);
        install_entry_blocks(
            artifact,
            vec![
                vec![
                    Instruction::NewObject {
                        dst: 0,
                        type_ref: 1,
                    },
                    Instruction::Jump { target: 1 },
                ],
                vec![
                    Instruction::Null { dst: 0 },
                    Instruction::Jump { target: 2 },
                ],
                vec![
                    Instruction::NewObject {
                        dst: 0,
                        type_ref: 1,
                    },
                    Instruction::Jump { target: 3 },
                ],
                vec![Instruction::Return {
                    value: if unit { u16::MAX } else { 0 },
                }],
            ],
        );
        configure_stack(artifact, 1, 1);
    })
}

pub(super) fn gc_array_retry_artifact(length: i32) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let reference = ValueType {
            kind: 7,
            flags: 1,
            nominal_type: TypeId(1),
        };
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: reference,
            parameters: Vec::new(),
        };
        artifact.modules[0].types.push(NominalType::Array {
            storage: 0,
            name: 0,
            super_type: None,
            element: primitive(1),
        });
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].constants = vec![Constant::I32(length)];
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 2;
        function.values = crate::artifact::scalar_values(vec![primitive(1), reference]);
        install_entry_blocks(
            artifact,
            vec![
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: 0,
                    },
                    Instruction::Jump { target: 1 },
                ],
                vec![
                    Instruction::NewArray {
                        dst: 1,
                        type_ref: 1,
                        length: 0,
                    },
                    Instruction::Jump { target: 2 },
                ],
                vec![
                    Instruction::Null { dst: 1 },
                    Instruction::Jump { target: 3 },
                ],
                vec![
                    Instruction::NewArray {
                        dst: 1,
                        type_ref: 1,
                        length: 0,
                    },
                    Instruction::Jump { target: 4 },
                ],
                vec![Instruction::Return { value: 1 }],
            ],
        );
        configure_stack(artifact, 1, 1);
    })
}

pub(super) fn gc_failed_retry_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let reference = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: reference,
            parameters: Vec::new(),
        };
        artifact.modules[0]
            .types
            .push(plain_class(TypeId(u32::MAX), 0, 2));
        artifact.modules[0].declared_types = 2;
        // The first live object fills the tiny arena; the second requires GC
        // and must still fail after collection.
        artifact.modules[0].fields = (0..2)
            .map(|name| Field {
                owner: TypeId(1),
                name,
                value_type: primitive(2),
                flags: 0,
            })
            .collect();
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 2;
        function.values = crate::artifact::scalar_values(vec![reference, reference]);
        install_entry_blocks(
            artifact,
            vec![
                vec![
                    Instruction::NewObject {
                        dst: 0,
                        type_ref: 1,
                    },
                    Instruction::Jump { target: 1 },
                ],
                vec![
                    Instruction::NewObject {
                        dst: 1,
                        type_ref: 1,
                    },
                    Instruction::Jump { target: 2 },
                ],
                vec![Instruction::Return { value: 1 }],
            ],
        );
        configure_stack(artifact, 2, 1);
    })
}

pub(super) fn gc_graph_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let reference = ValueType {
            kind: 7,
            flags: 1,
            nominal_type: TypeId(1),
        };
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: primitive(0),
            parameters: Vec::new(),
        };
        artifact.modules[0]
            .types
            .push(plain_class(TypeId(u32::MAX), 0, 3));
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].fields = vec![
            Field {
                owner: TypeId(1),
                name: 0,
                value_type: reference,
                flags: 0,
            },
            Field {
                owner: TypeId(1),
                name: 0,
                value_type: reference,
                flags: 0,
            },
            Field {
                owner: TypeId(1),
                name: 0,
                value_type: reference,
                flags: 2,
            },
        ];
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 1;
        function.values = crate::artifact::scalar_values(vec![reference]);
        install_entry_blocks(
            artifact,
            vec![vec![Instruction::Return { value: u16::MAX }]],
        );
        configure_stack(artifact, 1, 2);
    })
}

pub(crate) fn array_allocation_artifact(length: i32) -> VerifiedArtifact {
    let reference = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(1),
    };
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: reference,
            parameters: Vec::new(),
        };
        artifact.modules[0].types.push(NominalType::Array {
            storage: 0,
            name: 0,
            super_type: None,
            element: primitive(5),
        });
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].constants = vec![Constant::I32(length)];
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 2;
        function.values = crate::artifact::scalar_values(vec![primitive(1), reference]);
        function.block_count = 2;
        let programs = [
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::Jump { target: 1 },
            ],
            vec![
                Instruction::NewArray {
                    dst: 1,
                    type_ref: 1,
                    length: 0,
                },
                Instruction::Return { value: 1 },
            ],
        ];
        let mut maximum = 0;
        artifact.modules[0].blocks.clear();
        artifact.modules[0].code.clear();
        for (block_id, instructions) in programs.into_iter().enumerate() {
            let fixed_cost = instructions
                .iter()
                .map(|instruction| instruction.fixed_cost().unwrap())
                .sum();
            maximum = maximum.max(fixed_cost);
            artifact.modules[0].blocks.push(Block {
                owner_function: FunctionId(0),
                code_record: BlockId(block_id as u32),
                instruction_count: instructions.len() as u32,
                declared_fixed_cost: fixed_cost,
                flags: 0,
            });
            artifact.modules[0].code.push(DecodedCode {
                bytes: ByteRange { start: 0, end: 0 },
                instructions: instructions.into_boxed_slice(),
                fixed_cost,
            });
        }
        artifact.manifest.maximum_block_cost = maximum;
        artifact.manifest.minimum_slice_cost = maximum;
        configure_stack(artifact, 2, 1);
    })
}

pub(crate) fn reference_identity_artifact(
    same_type: bool,
    right_is_null: bool,
    not_equal: bool,
) -> VerifiedArtifact {
    let base = array_allocation_artifact(0);
    let mut artifact = crate::decode::records::decode_artifact(
        base.decoded().bytes.clone(),
        &ArtifactLimits::default(),
    )
    .unwrap();
    artifact.header.runtime_minor = if same_type { 0 } else { 6 };
    let module = &mut artifact.modules[0];
    if let NominalType::Function { result, .. } = &mut module.types[0] {
        *result = primitive(5);
    }
    let name = match module.types[1] {
        NominalType::Array { name, .. } => name,
        _ => unreachable!(),
    };
    module.types.push(NominalType::Array {
        storage: 0,
        name,
        super_type: None,
        element: primitive(6),
    });
    module.declared_types = module.types.len() as u32;
    let source = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(1),
    };
    let destination = ValueType {
        kind: 7,
        flags: u8::from(right_is_null),
        nominal_type: TypeId(if same_type { 1 } else { 2 }),
    };
    module.functions[0].register_count = 4;
    module.functions[0].values =
        crate::artifact::scalar_values(vec![primitive(1), source, destination, primitive(5)]);
    let right = if right_is_null {
        Instruction::Null { dst: 2 }
    } else if same_type {
        Instruction::Move { dst: 2, src: 1 }
    } else {
        Instruction::NewArray {
            dst: 2,
            type_ref: 2,
            length: 0,
        }
    };
    let compare = if not_equal {
        Instruction::RefNotEqual {
            dst: 3,
            lhs: 1,
            rhs: 2,
        }
    } else {
        Instruction::RefEqual {
            dst: 3,
            lhs: 1,
            rhs: 2,
        }
    };
    install_entry_blocks(
        &mut artifact,
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::Jump { target: 1 },
            ],
            vec![
                Instruction::NewArray {
                    dst: 1,
                    type_ref: 1,
                    length: 0,
                },
                Instruction::Jump { target: 2 },
            ],
            vec![right, compare, Instruction::Return { value: 3 }],
        ],
    );
    configure_stack(&mut artifact, 4, 1);
    install_runtime_exception_dependencies(&mut artifact);
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default())
        .expect("reference comparison fixture verifies")
}

pub(crate) fn array_root_cast_artifact(
    wrong_type: bool,
    type_test: bool,
    nullable_root: bool,
) -> VerifiedArtifact {
    let base = reference_identity_artifact(true, false, false);
    let mut artifact = crate::decode::records::decode_artifact(
        base.decoded().bytes.clone(),
        &ArtifactLimits::default(),
    )
    .unwrap();
    artifact.header.runtime_minor = 7;
    let module = &mut artifact.modules[0];
    module.types.push(plain_class(TypeId(u32::MAX), 0, 0));
    module.declared_types = module.types.len() as u32;
    for nominal in &mut module.types[1..3] {
        if let NominalType::Array { super_type, .. } = nominal {
            *super_type = Some(TypeId(3));
        }
    }
    let array = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(if wrong_type { 2 } else { 1 }),
    };
    let root = ValueType {
        kind: 7,
        flags: u8::from(nullable_root),
        nominal_type: TypeId(3),
    };
    let function = &mut module.functions[0];
    function.register_count = 5;
    function.values = crate::artifact::scalar_values(vec![
        primitive(1),
        ValueType {
            nominal_type: TypeId(1),
            ..array
        },
        array,
        primitive(5),
        root,
    ]);
    let target = if wrong_type { 2 } else { 1 };
    let mut tail = vec![Instruction::CheckedCast {
        dst: 4,
        value: 1,
        type_ref: 3,
    }];
    if type_test {
        tail.push(Instruction::IsType {
            dst: 3,
            value: 4,
            type_ref: target,
        });
    } else {
        tail.push(Instruction::CheckedCast {
            dst: 2,
            value: 4,
            type_ref: target,
        });
        tail.push(Instruction::RefEqual {
            dst: 3,
            lhs: 1,
            rhs: 2,
        });
    }
    tail.push(Instruction::Return { value: 3 });
    install_entry_blocks(
        &mut artifact,
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::Jump { target: 1 },
            ],
            vec![
                Instruction::NewArray {
                    dst: 1,
                    type_ref: 1,
                    length: 0,
                },
                Instruction::Jump { target: 2 },
            ],
            tail,
        ],
    );
    configure_stack(&mut artifact, 5, 1);
    install_runtime_exception_dependencies(&mut artifact);
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default())
        .expect("array root fixture verifies")
}

pub(crate) fn array_copy_artifact() -> VerifiedArtifact {
    let artifact = array_allocation_artifact(700);
    let mut decoded = crate::decode::records::decode_artifact(
        artifact.decoded().bytes.clone(),
        &ArtifactLimits::default(),
    )
    .unwrap();
    decoded.header.runtime_minor = 5;
    decoded.header.semantic_features = 1 << 5;
    let module = &mut decoded.modules[0];
    if let NominalType::Function { result, .. } = &mut module.types[0] {
        *result = primitive(1);
    }
    if let NominalType::Array { element, .. } = &mut module.types[1] {
        *element = primitive(1);
    }
    module.constants = [0, 1, 42, 699, 700]
        .into_iter()
        .map(Constant::I32)
        .collect();
    let array = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(1),
    };
    module.functions[0].register_count = 7;
    module.functions[0].values = crate::artifact::scalar_values(vec![
        primitive(1),
        array,
        primitive(1),
        primitive(1),
        primitive(1),
        primitive(1),
        primitive(1),
    ]);
    let programs = [
        vec![
            Instruction::Const {
                dst: 0,
                constant: 4,
            },
            Instruction::Const {
                dst: 2,
                constant: 0,
            },
            Instruction::Const {
                dst: 3,
                constant: 1,
            },
            Instruction::Const {
                dst: 4,
                constant: 3,
            },
            Instruction::Const {
                dst: 5,
                constant: 2,
            },
            Instruction::Jump { target: 1 },
        ],
        vec![
            Instruction::NewArray {
                dst: 1,
                type_ref: 1,
                length: 0,
            },
            Instruction::ArrayStore {
                array: 1,
                index: 2,
                value: 5,
            },
            Instruction::ArrayCopy {
                source: 1,
                destination: 1,
                source_start: 2,
                destination_start: 3,
                length: 4,
            },
            Instruction::ArrayLoad {
                dst: 6,
                array: 1,
                index: 3,
            },
            Instruction::Return { value: 6 },
        ],
    ];
    let mut maximum = 0;
    for (index, instructions) in programs.into_iter().enumerate() {
        let cost = instructions
            .iter()
            .map(|instruction| instruction.fixed_cost().unwrap())
            .sum();
        maximum = maximum.max(cost);
        module.blocks[index].instruction_count = instructions.len() as u32;
        module.blocks[index].declared_fixed_cost = cost;
        module.code[index].fixed_cost = cost;
        module.code[index].instructions = instructions.into_boxed_slice();
    }
    decoded.manifest.maximum_block_cost = maximum;
    decoded.manifest.minimum_slice_cost = maximum;
    configure_stack(&mut decoded, 7, 1);
    install_runtime_exception_dependencies(&mut decoded);
    let bytes = crate::test_encode::encode_artifact_rehashed(decoded).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(super) fn static_roundtrip_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: primitive(1),
            parameters: vec![primitive(5), primitive(1)],
        };
        artifact.modules[0].types.push(NominalType::Class {
            flags: 0,
            generic_arity: 0,
            name: 0,
            super_type: TypeId(u32::MAX),
            interfaces: Vec::new(),
            field_start: 0,
            field_count: 1,
            method_start: 0,
            method_count: 0,
            initializer: None,
        });
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].fields = vec![Field {
            owner: TypeId(1),
            name: 0,
            value_type: primitive(1),
            flags: 3,
        }];
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 3;
        function.parameter_count = 2;
        function.values =
            crate::artifact::scalar_values(vec![primitive(5), primitive(1), primitive(1)]);
        install_entry_blocks(
            artifact,
            vec![
                vec![Instruction::Branch {
                    condition: 0,
                    true_block: 1,
                    false_block: 2,
                }],
                vec![
                    Instruction::StaticSet {
                        field_ref: 0,
                        value: 1,
                    },
                    Instruction::Jump { target: 2 },
                ],
                vec![
                    Instruction::StaticGet {
                        dst: 2,
                        field_ref: 0,
                    },
                    Instruction::Return { value: 2 },
                ],
            ],
        );
        configure_stack(artifact, 3, 1);
    })
}

pub(super) fn field_roundtrip_artifact() -> VerifiedArtifact {
    primitive_field_roundtrip_artifact(1, Constant::I32(42))
}

pub(super) fn primitive_field_roundtrip_cases() -> Vec<VerifiedArtifact> {
    [
        (1, Constant::I32(-7)),
        (2, Constant::I64(i64::MIN + 9)),
        (3, Constant::F32(0x7fc0_1234)),
        (4, Constant::F64(0x7ff8_0000_0000_1234)),
        (5, Constant::Bool(true)),
        (6, Constant::Char(0xd800)),
    ]
    .into_iter()
    .map(|(kind, constant)| primitive_field_roundtrip_artifact(kind, constant))
    .collect()
}

#[cfg(feature = "baseline-jit")]
pub(super) fn two_fields_artifact(references: bool) -> VerifiedArtifact {
    let (base, owner, block) = if references {
        (reference_field_roundtrip_artifact(), 1, 2)
    } else {
        (field_roundtrip_artifact(), 2, 1)
    };
    let mut artifact = crate::decode::records::decode_artifact(
        base.decoded().bytes.clone(),
        &ArtifactLimits::default(),
    )
    .unwrap();
    let module = &mut artifact.modules[0];
    if let NominalType::Class { field_count, .. } = &mut module.types[owner] {
        *field_count = 2;
    }
    if let Some(NominalType::Class { field_start, .. }) = module.types.get_mut(owner + 1) {
        *field_start = 2;
    }
    module.fields.push(Field {
        name: 1,
        owner: TypeId(owner as u32),
        value_type: module.fields[0].value_type,
        flags: 1,
    });
    if references {
        // Only the second field permits null.
        module.fields[1].value_type.flags = 1;
        module.functions[0].values[2].semantic_type.flags = 1;
        if let NominalType::Function { result, .. } = &mut module.types[0] {
            result.flags = 1;
        }
    }
    for instruction in &mut module.code[block].instructions {
        if let Instruction::FieldGet { field_ref, .. } = instruction {
            *field_ref = 1;
        }
    }
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

fn primitive_field_roundtrip_artifact(kind: u8, constant: Constant) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let subclass = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(3),
        };
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: primitive(kind),
            parameters: Vec::new(),
        };
        artifact.modules[0].types.extend([
            NominalType::Interface {
                flags: 0,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(u32::MAX),
                interfaces: Vec::new(),
                method_start: 0,
                method_count: 0,
            },
            NominalType::Class {
                flags: 0,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(u32::MAX),
                interfaces: vec![TypeId(1)],
                field_start: 0,
                field_count: 1,
                method_start: 0,
                method_count: 0,
                initializer: None,
            },
            NominalType::Class {
                flags: 0,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(2),
                interfaces: Vec::new(),
                field_start: 1,
                field_count: 0,
                method_start: 0,
                method_count: 0,
                initializer: None,
            },
        ]);
        artifact.modules[0].declared_types = 4;
        artifact.modules[0].fields = vec![Field {
            owner: TypeId(2),
            name: 0,
            value_type: primitive(kind),
            flags: 1,
        }];
        artifact.modules[0].constants = vec![constant];
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 4;
        function.values = crate::artifact::scalar_values(vec![
            subclass,
            primitive(kind),
            primitive(kind),
            primitive(5),
        ]);
        install_entry_blocks(
            artifact,
            vec![
                vec![
                    Instruction::NewObject {
                        dst: 0,
                        type_ref: 3,
                    },
                    Instruction::Jump { target: 1 },
                ],
                vec![
                    Instruction::Const {
                        dst: 1,
                        constant: 0,
                    },
                    Instruction::FieldSet {
                        receiver: 0,
                        field_ref: 0,
                        value: 1,
                    },
                    Instruction::FieldGet {
                        dst: 2,
                        receiver: 0,
                        field_ref: 0,
                    },
                    Instruction::IsType {
                        dst: 3,
                        value: 0,
                        type_ref: 1,
                    },
                    Instruction::Return { value: 2 },
                ],
            ],
        );
        configure_stack(artifact, 4, 1);
    })
}

pub(crate) fn packed_array_roundtrip_artifact(
    storage: u8,
    value: i32,
    expected: i32,
) -> VerifiedArtifact {
    primitive_array_storage_roundtrip_artifact(
        1,
        Constant::I32(value),
        RuntimeValue::I32(expected),
        storage,
    )
    .0
}

pub(super) fn primitive_array_roundtrip_cases() -> Vec<(VerifiedArtifact, RuntimeValue)> {
    vec![
        primitive_array_roundtrip_artifact(1, Constant::I32(-7), RuntimeValue::I32(-7)),
        primitive_array_roundtrip_artifact(
            2,
            Constant::I64(i64::MIN + 9),
            RuntimeValue::I64(i64::MIN + 9),
        ),
        primitive_array_roundtrip_artifact(
            3,
            Constant::F32(0x7fc0_1234),
            RuntimeValue::F32(0x7fc0_1234),
        ),
        primitive_array_roundtrip_artifact(
            4,
            Constant::F64(0x7ff8_0000_0000_1234),
            RuntimeValue::F64(0x7ff8_0000_0000_1234),
        ),
        primitive_array_roundtrip_artifact(5, Constant::Bool(true), RuntimeValue::Bool(true)),
        primitive_array_roundtrip_artifact(6, Constant::Char(0xd800), RuntimeValue::Char(0xd800)),
    ]
}

fn primitive_array_roundtrip_artifact(
    kind: u8,
    constant: Constant,
    expected: RuntimeValue,
) -> (VerifiedArtifact, RuntimeValue) {
    primitive_array_storage_roundtrip_artifact(kind, constant, expected, 0)
}

fn primitive_array_storage_roundtrip_artifact(
    kind: u8,
    constant: Constant,
    expected: RuntimeValue,
    storage: u8,
) -> (VerifiedArtifact, RuntimeValue) {
    let element = primitive(kind);
    let array = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(1),
    };
    let artifact = verified_mutated(|artifact| {
        if storage != 0 {
            artifact.header.runtime_minor = 14;
        }
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: element,
            parameters: Vec::new(),
        };
        artifact.modules[0].types.push(NominalType::Array {
            storage,
            name: 0,
            element,
            super_type: None,
        });
        artifact.modules[0].declared_types = 2;
        let mut constants = vec![Constant::I32(0), Constant::I32(1), constant];
        let original = constants
            .iter()
            .map(crate::test_encode::encode_constant)
            .collect::<Vec<_>>();
        constants.sort_by_key(crate::test_encode::encode_constant);
        let ids = original
            .iter()
            .map(|key| {
                constants
                    .iter()
                    .position(|value| &crate::test_encode::encode_constant(value) == key)
                    .unwrap() as u32
            })
            .collect::<Vec<_>>();
        artifact.modules[0].constants = constants;
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 6;
        function.values = crate::artifact::scalar_values(vec![
            primitive(1),
            primitive(1),
            element,
            array,
            element,
            primitive(1),
        ]);
        install_entry_blocks(
            artifact,
            vec![
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: ids[1],
                    },
                    Instruction::Const {
                        dst: 1,
                        constant: ids[0],
                    },
                    Instruction::Const {
                        dst: 2,
                        constant: ids[2],
                    },
                    Instruction::Jump { target: 1 },
                ],
                vec![
                    Instruction::NewArray {
                        dst: 3,
                        type_ref: 1,
                        length: 0,
                    },
                    Instruction::ArrayStore {
                        array: 3,
                        index: 1,
                        value: 2,
                    },
                    Instruction::ArrayLoad {
                        dst: 4,
                        array: 3,
                        index: 1,
                    },
                    Instruction::ArrayLength { dst: 5, array: 3 },
                    Instruction::Return { value: 4 },
                ],
            ],
        );
        configure_stack(artifact, 6, 1);
    });
    (artifact, expected)
}

pub(super) fn reference_array_roundtrip_artifact() -> VerifiedArtifact {
    reference_array_artifact(false)
}

pub(super) fn reference_array_artifact(extra_store_targets: bool) -> VerifiedArtifact {
    let base = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(1),
    };
    let subclass = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(2),
    };
    let array = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(3),
    };
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: base,
            parameters: Vec::new(),
        };
        artifact.modules[0].types.extend([
            plain_class(TypeId(u32::MAX), 0, 0),
            plain_class(TypeId(1), 0, 0),
            NominalType::Array {
                storage: 0,
                name: 0,
                super_type: None,
                element: base,
            },
        ]);
        if extra_store_targets {
            for element in [ValueType { flags: 1, ..base }, subclass] {
                artifact.modules[0].types.push(NominalType::Array {
                    storage: 0,
                    name: 0,
                    super_type: None,
                    element,
                });
            }
        }
        artifact.modules[0].declared_types = artifact.modules[0].types.len() as u32;
        artifact.modules[0].constants = vec![Constant::I32(0), Constant::I32(1)];
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 5;
        function.values =
            crate::artifact::scalar_values(vec![primitive(1), primitive(1), subclass, array, base]);
        install_entry_blocks(
            artifact,
            vec![
                vec![
                    Instruction::NewObject {
                        dst: 2,
                        type_ref: 2,
                    },
                    Instruction::Jump { target: 1 },
                ],
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: 1,
                    },
                    Instruction::Const {
                        dst: 1,
                        constant: 0,
                    },
                    Instruction::Jump { target: 2 },
                ],
                vec![
                    Instruction::NewArray {
                        dst: 3,
                        type_ref: 3,
                        length: 0,
                    },
                    Instruction::ArrayStore {
                        array: 3,
                        index: 1,
                        value: 2,
                    },
                    Instruction::ArrayLoad {
                        dst: 4,
                        array: 3,
                        index: 1,
                    },
                    Instruction::Return { value: 4 },
                ],
            ],
        );
        configure_stack(artifact, 5, 1);
    })
}

pub(super) fn array_bounds_artifact() -> VerifiedArtifact {
    let array = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(1),
    };
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: primitive(1),
            parameters: vec![primitive(1)],
        };
        artifact.modules[0].types.push(NominalType::Array {
            storage: 0,
            name: 0,
            super_type: None,
            element: primitive(1),
        });
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].constants = vec![Constant::I32(1), Constant::I32(99)];
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 4;
        function.parameter_count = 1;
        function.values =
            crate::artifact::scalar_values(vec![primitive(1), primitive(1), primitive(1), array]);
        install_entry_blocks(
            artifact,
            vec![
                vec![
                    Instruction::Const {
                        dst: 1,
                        constant: 0,
                    },
                    Instruction::Const {
                        dst: 2,
                        constant: 1,
                    },
                    Instruction::Jump { target: 1 },
                ],
                vec![
                    Instruction::NewArray {
                        dst: 3,
                        type_ref: 1,
                        length: 1,
                    },
                    Instruction::ArrayLoad {
                        dst: 2,
                        array: 3,
                        index: 0,
                    },
                    Instruction::Return { value: 2 },
                ],
            ],
        );
        configure_stack(artifact, 4, 1);
    })
}

pub(super) fn nonnull_zero_field_artifact() -> VerifiedArtifact {
    let reference = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(1),
    };
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: reference,
            parameters: Vec::new(),
        };
        artifact.modules[0]
            .types
            .push(plain_class(TypeId(u32::MAX), 0, 1));
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].fields = vec![Field {
            owner: TypeId(1),
            name: 0,
            value_type: reference,
            flags: 1,
        }];
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 2;
        function.values = crate::artifact::scalar_values(vec![reference, reference]);
        install_entry_blocks(
            artifact,
            vec![vec![
                Instruction::NewObject {
                    dst: 0,
                    type_ref: 1,
                },
                Instruction::FieldGet {
                    dst: 1,
                    receiver: 0,
                    field_ref: 0,
                },
                Instruction::Return { value: 1 },
            ]],
        );
        configure_stack(artifact, 2, 1);
    })
}

pub(super) fn nullable_cast_artifact(destination_nullable: bool) -> VerifiedArtifact {
    let source = ValueType {
        kind: 7,
        flags: 1,
        nominal_type: TypeId(1),
    };
    let destination = ValueType {
        kind: 7,
        flags: u8::from(destination_nullable),
        nominal_type: TypeId(2),
    };
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: destination,
            parameters: vec![source],
        };
        artifact.modules[0].types.extend([
            plain_class(TypeId(u32::MAX), 0, 0),
            plain_class(TypeId(1), 0, 0),
        ]);
        artifact.modules[0].declared_types = 3;
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 2;
        function.parameter_count = 1;
        function.values = crate::artifact::scalar_values(vec![source, destination]);
        install_entry_blocks(
            artifact,
            vec![vec![
                Instruction::CheckedCast {
                    dst: 1,
                    value: 0,
                    type_ref: 2,
                },
                Instruction::Return { value: 1 },
            ]],
        );
        configure_stack(artifact, 2, 1);
    })
}

pub(super) fn incompatible_cast_artifact() -> VerifiedArtifact {
    let source = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(1),
    };
    let target = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(2),
    };
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: target,
            parameters: Vec::new(),
        };
        artifact.modules[0].types.extend([
            plain_class(TypeId(u32::MAX), 0, 0),
            plain_class(TypeId(u32::MAX), 0, 0),
        ]);
        artifact.modules[0].declared_types = 3;
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 2;
        function.values = crate::artifact::scalar_values(vec![source, target]);
        install_entry_blocks(
            artifact,
            vec![vec![
                Instruction::NewObject {
                    dst: 0,
                    type_ref: 1,
                },
                Instruction::CheckedCast {
                    dst: 1,
                    value: 0,
                    type_ref: 2,
                },
                Instruction::Return { value: 1 },
            ]],
        );
        configure_stack(artifact, 2, 1);
    })
}

pub(super) fn reference_field_roundtrip_artifact() -> VerifiedArtifact {
    let reference = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(1),
    };
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: reference,
            parameters: Vec::new(),
        };
        artifact.modules[0]
            .types
            .push(plain_class(TypeId(u32::MAX), 0, 1));
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].fields = vec![Field {
            owner: TypeId(1),
            name: 0,
            value_type: reference,
            flags: 1,
        }];
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 3;
        function.values = crate::artifact::scalar_values(vec![reference, reference, reference]);
        install_entry_blocks(
            artifact,
            vec![
                vec![
                    Instruction::NewObject {
                        dst: 0,
                        type_ref: 1,
                    },
                    Instruction::Jump { target: 1 },
                ],
                vec![
                    Instruction::NewObject {
                        dst: 1,
                        type_ref: 1,
                    },
                    Instruction::Jump { target: 2 },
                ],
                vec![
                    Instruction::FieldSet {
                        receiver: 0,
                        field_ref: 0,
                        value: 1,
                    },
                    Instruction::FieldGet {
                        dst: 2,
                        receiver: 0,
                        field_ref: 0,
                    },
                    Instruction::Return { value: 2 },
                ],
            ],
        );
        configure_stack(artifact, 3, 1);
    })
}

pub(super) fn failed_array_store_artifact() -> VerifiedArtifact {
    let array = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(1),
    };
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: primitive(0),
            parameters: vec![primitive(1)],
        };
        artifact.modules[0].types.push(NominalType::Array {
            storage: 0,
            name: 0,
            super_type: None,
            element: primitive(1),
        });
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].constants = vec![Constant::I32(1), Constant::I32(7)];
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 4;
        function.parameter_count = 1;
        function.values =
            crate::artifact::scalar_values(vec![primitive(1), primitive(1), array, primitive(1)]);
        install_entry_blocks(
            artifact,
            vec![
                vec![
                    Instruction::Const {
                        dst: 1,
                        constant: 0,
                    },
                    Instruction::Const {
                        dst: 3,
                        constant: 1,
                    },
                    Instruction::Jump { target: 1 },
                ],
                vec![
                    Instruction::NewArray {
                        dst: 2,
                        type_ref: 1,
                        length: 1,
                    },
                    Instruction::ArrayStore {
                        array: 2,
                        index: 0,
                        value: 3,
                    },
                    Instruction::Return { value: u16::MAX },
                ],
            ],
        );
        configure_stack(artifact, 4, 1);
    })
}

pub(super) fn null_is_type_artifact() -> VerifiedArtifact {
    let nullable = ValueType {
        kind: 7,
        flags: 1,
        nominal_type: TypeId(1),
    };
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: primitive(5),
            parameters: Vec::new(),
        };
        artifact.modules[0]
            .types
            .push(plain_class(TypeId(u32::MAX), 0, 0));
        artifact.modules[0].declared_types = 2;
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 2;
        function.values = crate::artifact::scalar_values(vec![nullable, primitive(5)]);
        install_entry_blocks(
            artifact,
            vec![vec![
                Instruction::Null { dst: 0 },
                Instruction::IsType {
                    dst: 1,
                    value: 0,
                    type_ref: 1,
                },
                Instruction::Return { value: 1 },
            ]],
        );
        configure_stack(artifact, 2, 1);
    })
}

pub(super) fn lazy_type_initializer_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let reference = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        artifact.modules[0].types = vec![
            function_type(primitive(5), Vec::new()),
            NominalType::Class {
                flags: 2,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(u32::MAX),
                interfaces: Vec::new(),
                field_start: 0,
                field_count: 1,
                method_start: 0,
                method_count: 0,
                initializer: Some(FunctionId(1)),
            },
            function_type(primitive(0), Vec::new()),
        ];
        artifact.modules[0].declared_types = 3;
        artifact.modules[0].fields = vec![Field {
            owner: TypeId(1),
            name: 0,
            value_type: reference,
            flags: 3,
        }];
        artifact.modules[0].functions = vec![
            function(0, 0, vec![reference, reference, primitive(5)], 0),
            Function {
                owner: TypeId(1),
                name: 1,
                signature: TypeId(2),
                flags: 2,
                register_count: 1,
                parameter_count: 0,
                first_block: BlockId(1),
                block_count: 1,
                first_exception: 0,
                exception_count: 0,
                values: crate::artifact::scalar_values(vec![reference]),
            },
        ];
        artifact.modules[0].declared_functions = 2;
        install_function_blocks(
            artifact,
            vec![
                vec![
                    Instruction::StaticGet {
                        dst: 0,
                        field_ref: 0,
                    },
                    Instruction::StaticGet {
                        dst: 1,
                        field_ref: 0,
                    },
                    Instruction::RefEqual {
                        dst: 2,
                        lhs: 0,
                        rhs: 1,
                    },
                    Instruction::Return { value: 2 },
                ],
                vec![
                    Instruction::NewObject {
                        dst: 0,
                        type_ref: 1,
                    },
                    Instruction::StaticSet {
                        field_ref: 0,
                        value: 0,
                    },
                    Instruction::Return { value: u16::MAX },
                ],
            ],
        );
        configure_stack(artifact, 3, 2);
    })
}

pub(super) fn unused_failing_type_initializer_artifact() -> VerifiedArtifact {
    failing_type_initializer_artifact(false)
}

pub(super) fn actively_used_failing_type_initializer_artifact() -> VerifiedArtifact {
    failing_type_initializer_artifact(true)
}

fn failing_type_initializer_artifact(active_use: bool) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let reference = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        artifact.modules[0].types = vec![
            function_type(primitive(0), Vec::new()),
            NominalType::Class {
                flags: 0,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(u32::MAX),
                interfaces: Vec::new(),
                field_start: 0,
                field_count: 0,
                method_start: 0,
                method_count: 0,
                initializer: Some(FunctionId(1)),
            },
            function_type(primitive(0), Vec::new()),
        ];
        artifact.modules[0].declared_types = 3;
        artifact.modules[0].functions = vec![
            function(
                0,
                0,
                if active_use {
                    vec![reference]
                } else {
                    Vec::new()
                },
                0,
            ),
            Function {
                owner: TypeId(1),
                name: 1,
                signature: TypeId(2),
                flags: 2,
                register_count: 0,
                parameter_count: 0,
                first_block: BlockId(1),
                block_count: 1,
                first_exception: 0,
                exception_count: 0,
                values: Vec::new(),
            },
        ];
        artifact.modules[0].declared_functions = 2;
        let entry = if active_use {
            vec![
                Instruction::NewObject {
                    dst: 0,
                    type_ref: 1,
                },
                Instruction::Return { value: u16::MAX },
            ]
        } else {
            vec![Instruction::Return { value: u16::MAX }]
        };
        install_function_blocks(artifact, vec![entry, vec![Instruction::Unreachable]]);
        configure_stack(artifact, 1, 2);
    })
}

fn plain_class(super_type: TypeId, field_start: u32, field_count: u32) -> NominalType {
    NominalType::Class {
        flags: 0,
        generic_arity: 0,
        name: 0,
        super_type,
        interfaces: Vec::new(),
        field_start,
        field_count,
        method_start: 0,
        method_count: 0,
        initializer: None,
    }
}

pub(super) fn artifact_with_new_object() -> VerifiedArtifact {
    verified_with_stack(crate::test_support::language_runtime_vector(), 160)
}

pub(crate) fn typed_entry_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: primitive(0),
            parameters: vec![primitive(1)],
        };
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 1;
        function.parameter_count = 1;
        function.values = crate::artifact::scalar_values(vec![primitive(1)]);
        artifact.manifest.required_stack_bytes = 48;
    })
}

pub(super) fn reference_entry_case() -> (
    ExecutionImage,
    EntryArgument,
    EntryArgument,
    EntryArgument,
    EntryArgument,
) {
    let artifact = verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: primitive(0),
            parameters: vec![ValueType {
                kind: 7,
                flags: 0,
                nominal_type: TypeId(1),
            }],
        };
        artifact.modules[0].types.push(NominalType::Class {
            flags: 0,
            generic_arity: 0,
            name: 0,
            super_type: TypeId(u32::MAX),
            interfaces: Vec::new(),
            field_start: 0,
            field_count: 0,
            method_start: 0,
            method_count: 0,
            initializer: None,
        });
        artifact.modules[0].declared_types = 2;
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 1;
        function.parameter_count = 1;
        function.values = crate::artifact::scalar_values(vec![ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        }]);
        artifact.manifest.required_stack_bytes = 48;
    });
    let hash = artifact.content_hash();
    let ty = TypeKey { module: 0, ty: 1 };
    let mut profile = profile();
    profile.host_references = Box::new([
        AdmittedReference {
            ty,
            handle: 1,
            generation: 1,
            live: true,
        },
        AdmittedReference {
            ty,
            handle: 2,
            generation: 1,
            live: false,
        },
    ]);
    let image = ExecutionImage::admit(artifact, profile).unwrap();
    let reference = |owner, handle, generation| {
        EntryArgument::owned_external(
            owner,
            Ref32::external(handle).unwrap(),
            super::external_roots::ExternalHandle {
                slot: handle,
                generation,
            },
        )
    };
    (
        image,
        reference(hash, 1, 1),
        reference([0xff; 32], 1, 1),
        reference(hash, 2, 1),
        reference(hash, 1, 2),
    )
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
        capability_mask: u32::MAX,
        host_references: Box::new([]),
    }
}

pub(super) fn profiles_below_each_manifest_limit() -> Vec<ExecutionProfile> {
    let mut profiles = Vec::new();
    let mut compiler = profile();
    compiler.compiler_abi = [1; 32];
    profiles.push(compiler);
    let mut platform = profile();
    platform.platform_abi = [1; 32];
    profiles.push(platform);
    let mut call_depth = profile();
    call_depth.maximum_call_depth = 0;
    profiles.push(call_depth);
    let mut coroutines = profile();
    coroutines.maximum_coroutines = 0;
    profiles.push(coroutines);
    let mut slice = profile();
    slice.maximum_slice_budget = 0;
    profiles.push(slice);
    profiles
}

fn verified_with_stack(mut bytes: Vec<u8>, required_stack_bytes: u32) -> VerifiedArtifact {
    let manifest = section_offset(&bytes, crate::artifact::format::MANIFEST, 0);
    bytes[manifest + 4..manifest + 8].copy_from_slice(&required_stack_bytes.to_le_bytes());
    crate::test_support::rehash(&mut bytes);
    verify_artifact(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

fn verified_mutated(
    change: impl FnOnce(&mut crate::artifact::DecodedArtifact),
) -> VerifiedArtifact {
    let mut decoded = crate::decode::records::decode_artifact(
        Arc::from(crate::test_support::minimal_vector()),
        &ArtifactLimits::default(),
    )
    .unwrap();
    change(&mut decoded);
    install_runtime_exception_dependencies(&mut decoded);
    let bytes = crate::test_encode::encode_artifact_rehashed(decoded).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

fn install_runtime_exception_dependencies(artifact: &mut crate::artifact::DecodedArtifact) {
    // Test artifact producers retain implicit dependencies just as the compiler linker does.
    // Admission itself never repairs legacy or incomplete artifacts.
    let required = artifact
        .modules
        .iter()
        .flat_map(|module| &module.code)
        .flat_map(|code| &code.instructions)
        .fold(0, |mask, instruction| {
            mask | crate::verify::exceptions::required_runtime_exception_roles(instruction)
        });
    if required == 0 {
        return;
    }
    let root = artifact
        .modules
        .iter()
        .enumerate()
        .find_map(|(owner, module)| {
            module
                .types
                .iter()
                .position(|ty| matches!(ty, NominalType::Class { flags, .. } if flags & 4 != 0))
                .map(|index| (owner, index))
        });
    let (owner, root) = root.unwrap_or_else(|| {
        let string = artifact
            .modules
            .iter()
            .enumerate()
            .find_map(|(owner, module)| {
                module
                    .types
                    .iter()
                    .position(|ty| {
                        matches!(ty, NominalType::Class { name, .. }
                if module.strings[*name as usize].slice(&artifact.bytes) == b"kotlin.String")
                    })
                    .map(|index| (owner, index))
            });
        if let Some((owner, string)) = string {
            let module = &mut artifact.modules[owner];
            let root = module.types.len();
            module.types.push(NominalType::Class {
                flags: 4,
                generic_arity: 0,
                name: 0,
                super_type: TypeId(u32::MAX),
                interfaces: Vec::new(),
                field_start: module.fields.len() as u32,
                field_count: 2,
                method_start: 0,
                method_count: 0,
                initializer: None,
            });
            for (name, nominal_type) in [string, root].into_iter().enumerate() {
                module.fields.push(Field {
                    owner: TypeId(root as u32),
                    name: name as u32,
                    value_type: ValueType {
                        kind: 7,
                        flags: 1,
                        nominal_type: TypeId(nominal_type as u32),
                    },
                    flags: 0,
                });
            }
            (owner, root)
        } else {
            let runtime = throwable_root_artifact();
            let mut library = crate::decode::records::decode_artifact(
                runtime.decoded().bytes.clone(),
                &ArtifactLimits::default(),
            )
            .unwrap();
            let mut module = library.modules.remove(1);
            let offset = artifact.bytes.len();
            let mut bytes = artifact.bytes.to_vec();
            bytes.extend_from_slice(&library.bytes);
            artifact.bytes = Arc::from(bytes);
            for name in &mut module.strings {
                name.start += offset;
                name.end += offset;
            }
            for literal in &mut module.utf16_literals {
                literal.start += offset;
                literal.end += offset;
            }
            let owner = artifact.modules.len();
            artifact.modules.push(module);
            (owner, 2)
        }
    });
    for tag in 1..=8 {
        if required & (1 << (tag - 1)) == 0
            || artifact.modules.iter().any(|module| {
                module
                    .types
                    .iter()
                    .any(|ty| matches!(ty, NominalType::Class { flags, .. } if flags >> 3 == tag))
            })
        {
            continue;
        }
        artifact.modules[owner].types.push(NominalType::Class {
            flags: tag << 3,
            generic_arity: 0,
            name: 0,
            super_type: TypeId(root as u32),
            interfaces: Vec::new(),
            field_start: 0,
            field_count: 0,
            method_start: 0,
            method_count: 0,
            initializer: None,
        });
    }
    artifact.modules[owner].declared_types = artifact.modules[owner].types.len() as u32;
    artifact.header.runtime_minor = artifact.header.runtime_minor.max(9);
}

pub(crate) fn fallible_operation_artifacts() -> [VerifiedArtifact; 5] {
    [
        array_allocation_artifact(-1),
        array_bounds_artifact(),
        nonnull_zero_field_artifact(),
        nullable_cast_artifact(false),
        channel_handoff_artifact(),
    ]
}

pub(super) fn finish_exception(machine: &mut Machine, message: &str) {
    for _ in 0..1024 {
        match machine.run_slice(64, 64).unwrap() {
            Outcome::SliceExhausted => {}
            Outcome::UncaughtException => {
                assert_eq!(message, machine.test_exception_message());
                return;
            }
            outcome => panic!("expected managed exception, got {outcome:?}"),
        }
    }
    panic!("exception factory did not finish");
}

fn verified_program(
    result: ValueType,
    parameter_count: usize,
    registers: Vec<ValueType>,
    constants: Vec<Constant>,
    instructions: Vec<Instruction>,
) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result,
            parameters: registers[..parameter_count].to_vec(),
        };
        artifact.modules[0].constants = constants;
        let register_count = registers.len() as u16;
        artifact.modules[0].functions[0].register_count = register_count;
        artifact.modules[0].functions[0].parameter_count = parameter_count as u16;
        artifact.modules[0].functions[0].values = crate::artifact::scalar_values(registers);
        let fixed_cost = instructions
            .iter()
            .map(|instruction| instruction.fixed_cost().unwrap())
            .sum();
        artifact.modules[0].blocks[0].instruction_count = instructions.len() as u32;
        artifact.modules[0].blocks[0].declared_fixed_cost = fixed_cost;
        if instructions.iter().any(|instruction| {
            matches!(
                instruction,
                Instruction::MathUnary { .. } | Instruction::MathBinary { .. }
            )
        }) {
            artifact.header.runtime_minor = 16;
        }
        artifact.modules[0].code[0].instructions = instructions.into_boxed_slice();
        artifact.modules[0].code[0].fixed_cost = fixed_cost;
        artifact.manifest.maximum_block_cost = fixed_cost;
        artifact.manifest.minimum_slice_cost = fixed_cost;
        artifact.manifest.required_stack_bytes =
            super::image::frame_charge(&artifact.modules[0].functions[0].values).unwrap() as u32;
    })
}

fn verified_blocks(
    result: ValueType,
    parameter_count: usize,
    registers: Vec<ValueType>,
    constants: Vec<Constant>,
    blocks: Vec<(u32, Vec<Instruction>)>,
    maximum_call_depth: u32,
) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result,
            parameters: registers[..parameter_count].to_vec(),
        };
        artifact.modules[0].constants = constants;
        let register_count = registers.len() as u16;
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = register_count;
        function.parameter_count = parameter_count as u16;
        function.values = crate::artifact::scalar_values(registers);
        function.first_block = BlockId(0);
        function.block_count = blocks.len() as u32;
        if blocks.iter().any(|(_, instructions)| {
            instructions
                .iter()
                .any(Instruction::uses_unsigned_semantics)
        }) {
            artifact.header.runtime_minor = 14;
        }
        if blocks.iter().any(|(_, instructions)| {
            instructions.iter().any(|instruction| {
                matches!(
                    instruction,
                    Instruction::MathUnary { .. } | Instruction::MathBinary { .. }
                )
            })
        }) {
            artifact.header.runtime_minor = 16;
        }
        let mut block_records = Vec::new();
        let mut code_records = Vec::new();
        let mut maximum_block_cost = 0;
        for (block_id, (flags, instructions)) in blocks.into_iter().enumerate() {
            let fixed_cost = instructions
                .iter()
                .map(|instruction| instruction.fixed_cost().unwrap())
                .sum();
            maximum_block_cost = maximum_block_cost.max(fixed_cost);
            block_records.push(Block {
                owner_function: FunctionId(0),
                code_record: BlockId(block_id as u32),
                instruction_count: instructions.len() as u32,
                declared_fixed_cost: fixed_cost,
                flags,
            });
            code_records.push(DecodedCode {
                bytes: ByteRange { start: 0, end: 0 },
                instructions: instructions.into_boxed_slice(),
                fixed_cost,
            });
        }
        artifact.modules[0].blocks = block_records;
        artifact.modules[0].code = code_records;
        artifact.manifest.maximum_block_cost = maximum_block_cost;
        artifact.manifest.minimum_slice_cost = maximum_block_cost;
        artifact.manifest.maximum_call_depth = maximum_call_depth;
        artifact.manifest.required_stack_bytes =
            (super::image::frame_charge(&artifact.modules[0].functions[0].values).unwrap()
                * u64::from(maximum_call_depth)) as u32;
    })
}

fn function_type(result: ValueType, parameters: Vec<ValueType>) -> NominalType {
    NominalType::Function {
        name: 1,
        flags: 0,
        result,
        parameters,
    }
}

fn function(
    signature: u32,
    parameter_count: u16,
    registers: Vec<ValueType>,
    first_block: u32,
) -> Function {
    Function {
        owner: TypeId(u32::MAX),
        name: 1,
        signature: TypeId(signature),
        flags: 0,
        register_count: registers.len() as u16,
        parameter_count,
        first_block: BlockId(first_block),
        block_count: 1,
        first_exception: 0,
        exception_count: 0,
        values: crate::artifact::scalar_values(registers),
    }
}

fn install_function_blocks(
    artifact: &mut crate::artifact::DecodedArtifact,
    programs: Vec<Vec<Instruction>>,
) {
    install_owned_blocks(
        artifact,
        programs
            .into_iter()
            .enumerate()
            .map(|(owner, instructions)| (FunctionId(owner as u32), instructions))
            .collect(),
    );
}

fn install_owned_blocks(
    artifact: &mut crate::artifact::DecodedArtifact,
    programs: Vec<(FunctionId, Vec<Instruction>)>,
) {
    let mut blocks = Vec::with_capacity(programs.len());
    let mut code = Vec::with_capacity(programs.len());
    let mut maximum_block_cost = 0;
    for (block_id, (owner, instructions)) in programs.into_iter().enumerate() {
        let fixed_cost = instructions
            .iter()
            .map(|instruction| {
                instruction
                    .fixed_cost_for_values(&artifact.modules[0].functions[owner.0 as usize].values)
                    .unwrap()
            })
            .sum();
        maximum_block_cost = maximum_block_cost.max(fixed_cost);
        blocks.push(Block {
            owner_function: owner,
            code_record: BlockId(block_id as u32),
            instruction_count: instructions.len() as u32,
            declared_fixed_cost: fixed_cost,
            flags: 0,
        });
        code.push(DecodedCode {
            bytes: ByteRange { start: 0, end: 0 },
            instructions: instructions.into_boxed_slice(),
            fixed_cost,
        });
    }
    artifact.modules[0].blocks = blocks;
    artifact.modules[0].code = code;
    artifact.manifest.maximum_block_cost = maximum_block_cost;
    artifact.manifest.minimum_slice_cost = maximum_block_cost;
}

fn install_entry_blocks(
    artifact: &mut crate::artifact::DecodedArtifact,
    programs: Vec<Vec<Instruction>>,
) {
    let function = &mut artifact.modules[0].functions[0];
    function.first_block = BlockId(0);
    function.block_count = programs.len() as u32;
    let mut blocks = Vec::with_capacity(programs.len());
    let mut code = Vec::with_capacity(programs.len());
    let mut maximum_block_cost = 0;
    for (block_id, instructions) in programs.into_iter().enumerate() {
        let fixed_cost = instructions
            .iter()
            .map(|instruction| instruction.fixed_cost().unwrap())
            .sum();
        maximum_block_cost = maximum_block_cost.max(fixed_cost);
        blocks.push(Block {
            owner_function: FunctionId(0),
            code_record: BlockId(block_id as u32),
            instruction_count: instructions.len() as u32,
            declared_fixed_cost: fixed_cost,
            flags: 0,
        });
        code.push(DecodedCode {
            bytes: ByteRange { start: 0, end: 0 },
            instructions: instructions.into_boxed_slice(),
            fixed_cost,
        });
    }
    artifact.modules[0].blocks = blocks;
    artifact.modules[0].code = code;
    artifact.manifest.maximum_block_cost = maximum_block_cost;
    artifact.manifest.minimum_slice_cost = maximum_block_cost;
}

fn configure_stack(
    artifact: &mut crate::artifact::DecodedArtifact,
    _registers_per_frame: u64,
    maximum_call_depth: u32,
) {
    artifact.manifest.maximum_call_depth = maximum_call_depth;
    let largest_frame = artifact
        .modules
        .iter()
        .flat_map(|module| &module.functions)
        .map(|function| super::image::frame_charge(&function.values).unwrap())
        .max()
        .unwrap_or(0);
    artifact.manifest.required_stack_bytes = (largest_frame * u64::from(maximum_call_depth)) as u32;
}

fn primitive(kind: u8) -> ValueType {
    ValueType {
        kind,
        flags: 0,
        nominal_type: TypeId(u32::MAX),
    }
}

fn section_offset(bytes: &[u8], kind: u16, scope: u32) -> usize {
    let count = u32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
    for index in 0..count {
        let entry = crate::artifact::format::HEADER_SIZE
            + index * crate::artifact::format::DIRECTORY_ENTRY_SIZE;
        let entry_kind = u16::from_le_bytes(bytes[entry..entry + 2].try_into().unwrap());
        let entry_scope = u32::from_le_bytes(bytes[entry + 4..entry + 8].try_into().unwrap());
        if entry_kind == kind && entry_scope == scope {
            return u64::from_le_bytes(bytes[entry + 8..entry + 16].try_into().unwrap()) as usize;
        }
    }
    panic!("fixture section must exist")
}

#[allow(dead_code)]
pub(super) fn reference_type(module: u32, ty: u32) -> TypeKey {
    TypeKey { module, ty }
}

pub(super) fn scalar_hash_artifact(form: u8, value: Constant) -> VerifiedArtifact {
    literal_string_program_blocks_configured(
        primitive(1),
        vec![primitive(form), primitive(1)],
        vec![value],
        &[],
        vec![vec![
            Instruction::Const {
                dst: 0,
                constant: 0,
            },
            Instruction::ValueHash {
                form,
                dst: 1,
                source: 0,
            },
            Instruction::Return { value: 1 },
        ]],
        |artifact| {
            artifact.header.runtime_minor = if form == 4 { 12 } else { 11 };
        },
    )
}

pub(crate) fn record_response_artifact(runtime_minor: u16, mutable: bool) -> VerifiedArtifact {
    literal_string_program_blocks_configured(
        primitive(4),
        vec![
            ValueType {
                kind: 7,
                flags: 0,
                nominal_type: TypeId(1),
            },
            ValueType {
                kind: 7,
                flags: 0,
                nominal_type: TypeId(2),
            },
            primitive(4),
        ],
        Vec::new(),
        &[],
        vec![
            vec![Instruction::CapabilityCallAsync {
                dst: 0,
                capability: 0,
                operation: 0,
                args: Box::new([]),
                resume_block: 1,
            }],
            vec![
                Instruction::FieldGet {
                    dst: 1,
                    receiver: 0,
                    field_ref: 1,
                },
                Instruction::FieldGet {
                    dst: 2,
                    receiver: 1,
                    field_ref: 3,
                },
                Instruction::Return { value: 2 },
            ],
        ],
        |artifact| {
            artifact.header.runtime_minor = runtime_minor;
            artifact.header.semantic_features = 0b1110;
            artifact.capabilities.push(Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 1,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
            let mut bytes = artifact.bytes.to_vec();
            let module = &mut artifact.modules[0];
            let mut name = |value: &[u8]| {
                let id = module.strings.len() as u32;
                let start = bytes.len();
                bytes.extend_from_slice(value);
                module.strings.push(ByteRange {
                    start,
                    end: bytes.len(),
                });
                id
            };
            let snapshot = name(b"fixture.Snapshot");
            let vector = name(b"fixture.Vector");
            let tick = name(b"tick");
            let position = name(b"position");
            let label = name(b"label");
            let x = name(b"x");
            artifact.bytes = Arc::from(bytes);
            module.types.extend([
                NominalType::Class {
                    flags: 2,
                    generic_arity: 0,
                    name: snapshot,
                    super_type: TypeId(u32::MAX),
                    interfaces: Vec::new(),
                    field_start: 0,
                    field_count: 3,
                    method_start: 0,
                    method_count: 0,
                    initializer: None,
                },
                NominalType::Class {
                    flags: 2,
                    generic_arity: 0,
                    name: vector,
                    super_type: TypeId(u32::MAX),
                    interfaces: Vec::new(),
                    field_start: 3,
                    field_count: 1,
                    method_start: 0,
                    method_count: 0,
                    initializer: None,
                },
            ]);
            module.declared_types = module.types.len() as u32;
            module.fields = vec![
                Field {
                    owner: TypeId(1),
                    name: tick,
                    value_type: primitive(2),
                    flags: u32::from(mutable),
                },
                Field {
                    owner: TypeId(1),
                    name: position,
                    value_type: ValueType {
                        kind: 7,
                        flags: 0,
                        nominal_type: TypeId(2),
                    },
                    flags: 0,
                },
                Field {
                    owner: TypeId(1),
                    name: label,
                    value_type: ValueType {
                        kind: 7,
                        flags: 0,
                        nominal_type: TypeId(0x8000_0000),
                    },
                    flags: 0,
                },
                Field {
                    owner: TypeId(2),
                    name: x,
                    value_type: primitive(4),
                    flags: 0,
                },
            ];
            if let NominalType::Function { flags, .. } = &mut module.types[0] {
                *flags = 1;
            }
            module.functions[0].flags = 1;
        },
    )
}

pub(super) fn record_and_scalar_tasks_artifact() -> VerifiedArtifact {
    let base = record_response_artifact(13, true);
    let mut artifact = crate::decode::records::decode_artifact(
        base.decoded().bytes.clone(),
        &ArtifactLimits::default(),
    )
    .unwrap();
    let unit = primitive(0);
    let i32_type = primitive(1);
    let module = &mut artifact.modules[0];
    let worker_values = std::mem::take(&mut module.functions[0].values);
    let worker_program = std::mem::take(&mut module.code[1].instructions).into_vec();
    module.types.push(NominalType::Function {
        name: 1,
        flags: 1,
        result: unit,
        parameters: Vec::new(),
    });
    module.declared_types = module.types.len() as u32;
    let mut root = function(3, 0, vec![i32_type, i32_type], 0);
    root.flags = 1;
    root.block_count = 3;
    let mut worker = function(3, 0, Vec::new(), 3);
    worker.flags = 1;
    worker.block_count = 2;
    worker.register_count = worker_values.len() as u16;
    worker.values = worker_values;
    let mut scalar = function(3, 0, vec![i32_type], 5);
    scalar.flags = 1;
    scalar.block_count = 2;
    module.functions = vec![root, worker, scalar];
    module.declared_functions = 3;
    let mut reader = worker_program;
    *reader.last_mut().unwrap() = Instruction::Return { value: u16::MAX };
    let programs = vec![
        (
            0,
            vec![
                Instruction::CoroutineSpawn {
                    dst: 0,
                    function_ref: 1,
                    args: Box::new([]),
                },
                Instruction::CoroutineSpawn {
                    dst: 1,
                    function_ref: 2,
                    args: Box::new([]),
                },
                Instruction::CoroutineJoin {
                    dst: u16::MAX,
                    coroutine: 0,
                    resume_block: 1,
                },
            ],
        ),
        (
            0,
            vec![Instruction::CoroutineJoin {
                dst: u16::MAX,
                coroutine: 1,
                resume_block: 2,
            }],
        ),
        (0, vec![Instruction::Return { value: u16::MAX }]),
        (
            1,
            vec![Instruction::CapabilityCallAsync {
                dst: 0,
                capability: 0,
                operation: 0,
                args: Box::new([]),
                resume_block: 4,
            }],
        ),
        (1, reader),
        (
            2,
            vec![Instruction::CapabilityCallAsync {
                dst: 0,
                capability: 0,
                operation: 1,
                args: Box::new([]),
                resume_block: 6,
            }],
        ),
        (2, vec![Instruction::Return { value: u16::MAX }]),
    ];
    module.blocks.clear();
    module.code.clear();
    let mut maximum = 0;
    for (index, (owner, instructions)) in programs.into_iter().enumerate() {
        let cost = instructions
            .iter()
            .map(|instruction| instruction.fixed_cost().unwrap())
            .sum();
        maximum = maximum.max(cost);
        module.blocks.push(Block {
            owner_function: FunctionId(owner),
            code_record: BlockId(index as u32),
            instruction_count: instructions.len() as u32,
            declared_fixed_cost: cost,
            flags: 0,
        });
        module.code.push(DecodedCode {
            bytes: ByteRange { start: 0, end: 0 },
            instructions: instructions.into_boxed_slice(),
            fixed_cost: cost,
        });
    }
    artifact.capabilities[0].operation_count = 2;
    artifact.manifest.maximum_host_requests = 2;
    artifact.manifest.maximum_coroutines = 3;
    artifact.manifest.maximum_call_depth = 1;
    artifact.manifest.required_stack_bytes = 64;
    artifact.manifest.maximum_block_cost = maximum;
    artifact.manifest.minimum_slice_cost = maximum;
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(super) fn reference_and_scalar_tasks_artifact(byte_array: bool) -> VerifiedArtifact {
    let base = record_and_scalar_tasks_artifact();
    let mut artifact = crate::decode::records::decode_artifact(
        base.decoded().bytes.clone(),
        &ArtifactLimits::default(),
    )
    .unwrap();
    artifact.header.runtime_minor = 14;
    let module = &mut artifact.modules[0];
    let nominal_type = if byte_array {
        let id = TypeId(module.types.len() as u32);
        module.types.push(NominalType::Array {
            storage: 1,
            name: 0,
            element: primitive(1),
            super_type: None,
        });
        module.declared_types = module.types.len() as u32;
        id
    } else {
        TypeId(0x8000_0000)
    };
    module.functions[1].register_count = 1;
    module.functions[1].values = crate::artifact::scalar_values(vec![ValueType {
        kind: 7,
        flags: 0,
        nominal_type,
    }]);
    let instruction = Instruction::Return { value: u16::MAX };
    let cost = instruction.fixed_cost().unwrap();
    module.code[4].instructions = vec![instruction].into_boxed_slice();
    module.code[4].fixed_cost = cost;
    module.blocks[4].instruction_count = 1;
    module.blocks[4].declared_fixed_cost = cost;
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(super) fn outbound_bytes_and_waiting_string_tasks_artifact() -> VerifiedArtifact {
    let base = reference_and_scalar_tasks_artifact(true);
    let mut artifact = crate::decode::records::decode_artifact(
        base.decoded().bytes.clone(),
        &ArtifactLimits::default(),
    )
    .unwrap();
    let module = &mut artifact.modules[0];
    module.functions[2].values = crate::artifact::scalar_values(vec![ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x8000_0000),
    }]);
    let outbound = Instruction::CapabilityCallAsync {
        dst: u16::MAX,
        capability: 0,
        operation: 2,
        args: vec![0].into_boxed_slice(),
        resume_block: 5,
    };
    let cost = outbound.fixed_cost().unwrap();
    module.code[4].instructions = vec![outbound].into_boxed_slice();
    module.code[4].fixed_cost = cost;
    module.blocks[4].declared_fixed_cost = cost;
    module.functions[1].block_count = 3;
    module.functions[2].first_block = BlockId(6);
    if let Instruction::CapabilityCallAsync { resume_block, .. } =
        &mut module.code[5].instructions[0]
    {
        *resume_block = 7;
    }
    let ret = Instruction::Return { value: u16::MAX };
    let ret_cost = ret.fixed_cost().unwrap();
    module.blocks.insert(
        5,
        Block {
            owner_function: FunctionId(1),
            code_record: BlockId(5),
            instruction_count: 1,
            declared_fixed_cost: ret_cost,
            flags: 0,
        },
    );
    module.code.insert(
        5,
        DecodedCode {
            bytes: ByteRange { start: 0, end: 0 },
            instructions: vec![ret].into_boxed_slice(),
            fixed_cost: ret_cost,
        },
    );
    for (index, block) in module.blocks.iter_mut().enumerate() {
        block.code_record = BlockId(index as u32);
    }
    artifact.capabilities[0].operation_count = 3;
    artifact.manifest.maximum_block_cost =
        artifact.manifest.maximum_block_cost.max(cost).max(ret_cost);
    artifact.manifest.minimum_slice_cost = artifact.manifest.maximum_block_cost;
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(crate) fn inline_value_decoded(component: u16) -> crate::artifact::DecodedArtifact {
    let mut artifact = crate::decode::records::decode_artifact(
        Arc::from(crate::test_support::minimal_vector()),
        &ArtifactLimits::default(),
    )
    .unwrap();
    artifact.header.runtime_minor = 15;
    let payload = vec![primitive(1), primitive(4), primitive(5)];
    let inline = ValueType {
        kind: 8,
        flags: 0,
        nominal_type: TypeId(3),
    };
    let selected = payload[component as usize];
    let inline_value = || crate::artifact::FunctionValue {
        semantic_type: inline,
        components: vec![
            crate::artifact::PhysicalAtom::I32,
            crate::artifact::PhysicalAtom::F64,
            crate::artifact::PhysicalAtom::I32,
        ],
    };
    let module = &mut artifact.modules[0];
    module.types = vec![
        function_type(selected, Vec::new()),
        function_type(inline, vec![inline]),
        function_type(inline, vec![inline]),
        NominalType::InlineValue {
            name: 1,
            components: payload.clone(),
        },
    ];
    module.declared_types = 4;
    module.constants = vec![
        Constant::I32(42),
        Constant::F64(3.5f64.to_bits()),
        Constant::Bool(true),
    ];
    let mut main = function(
        0,
        0,
        vec![
            payload[0],
            payload[1],
            payload[2],
            primitive(1),
            primitive(1),
            selected,
        ],
        0,
    );
    main.values[3] = inline_value();
    main.values[4] = inline_value();
    let mut callee = function(1, 1, vec![primitive(1), primitive(1)], 1);
    callee.values = vec![inline_value(), inline_value()];
    let mut nested = function(2, 1, vec![primitive(1), primitive(1)], 2);
    nested.values = vec![inline_value(), inline_value()];
    module.functions = vec![main, callee, nested];
    module.declared_functions = 3;
    install_function_blocks(
        &mut artifact,
        vec![
            vec![
                Instruction::Const {
                    dst: 0,
                    constant: 0,
                },
                Instruction::Const {
                    dst: 1,
                    constant: 1,
                },
                Instruction::Const {
                    dst: 2,
                    constant: 2,
                },
                Instruction::InlineConstruct {
                    dst: 3,
                    components: Box::new([0, 1, 2]),
                },
                Instruction::CallDirect {
                    dst: 4,
                    function_ref: 1,
                    args: Box::new([3]),
                },
                Instruction::InlineComponent {
                    dst: 5,
                    src: 4,
                    component,
                },
                Instruction::Return { value: 5 },
            ],
            vec![
                Instruction::CallDirect {
                    dst: 1,
                    function_ref: 2,
                    args: Box::new([0]),
                },
                Instruction::Return { value: 1 },
            ],
            vec![
                Instruction::Move { dst: 1, src: 0 },
                Instruction::Return { value: 1 },
            ],
        ],
    );
    configure_stack(&mut artifact, 0, 3);
    artifact
}

pub(super) fn inline_value_artifact(component: u16) -> VerifiedArtifact {
    let bytes =
        crate::test_encode::encode_artifact_rehashed(inline_value_decoded(component)).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

pub(super) fn inline_reference_root_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        artifact.header.runtime_minor = 15;
        let reference = ValueType {
            kind: 7,
            flags: 1,
            nominal_type: TypeId(1),
        };
        let module = &mut artifact.modules[0];
        module.types = vec![
            function_type(primitive(0), Vec::new()),
            plain_class(TypeId(u32::MAX), 0, 0),
            NominalType::InlineValue {
                name: 1,
                components: vec![reference, primitive(1), reference],
            },
        ];
        module.declared_types = 3;
        module.functions[0].register_count = 1;
        module.functions[0].values = vec![crate::artifact::FunctionValue {
            semantic_type: ValueType {
                kind: 8,
                flags: 0,
                nominal_type: TypeId(2),
            },
            components: vec![
                crate::artifact::PhysicalAtom::Ref32,
                crate::artifact::PhysicalAtom::I32,
                crate::artifact::PhysicalAtom::Ref32,
            ],
        }];
        install_entry_blocks(
            artifact,
            vec![vec![Instruction::Return { value: u16::MAX }]],
        );
        configure_stack(artifact, 0, 1);
    })
}

pub(super) fn inline_task_argument_artifact() -> VerifiedArtifact {
    let mut artifact = inline_value_decoded(0);
    artifact.header.semantic_features |= 0b10;
    artifact.manifest.maximum_coroutines = 2;
    let inline = artifact.modules[0].functions[0].values[3].semantic_type;
    let module = &mut artifact.modules[0];
    module.types[0] = NominalType::Function {
        name: 1,
        flags: 1,
        result: primitive(1),
        parameters: Vec::new(),
    };
    module.types[1] = NominalType::Function {
        name: 1,
        flags: 1,
        result: primitive(0),
        parameters: vec![inline],
    };
    module.types.push(plain_class(TypeId(u32::MAX), 0, 1));
    module.declared_types += 1;
    module.fields = vec![Field {
        owner: TypeId(4),
        name: 0,
        value_type: primitive(1),
        flags: 3,
    }];
    module.functions.truncate(2);
    module.declared_functions = 2;
    module.functions[0].flags = 1;
    module.functions[0].block_count = 2;
    module.functions[0].values[4] = crate::artifact::scalar_values(vec![primitive(1)]).remove(0);
    module.functions[1].flags = 1;
    module.functions[1].first_block = BlockId(2);
    module.functions[1].register_count = 3;
    module.functions[1]
        .values
        .push(crate::artifact::scalar_values(vec![primitive(1)]).remove(0));
    install_owned_blocks(
        &mut artifact,
        vec![
            (
                FunctionId(0),
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: 0,
                    },
                    Instruction::Const {
                        dst: 1,
                        constant: 1,
                    },
                    Instruction::Const {
                        dst: 2,
                        constant: 2,
                    },
                    Instruction::InlineConstruct {
                        dst: 3,
                        components: Box::new([0, 1, 2]),
                    },
                    Instruction::CoroutineSpawn {
                        dst: 4,
                        function_ref: 1,
                        args: Box::new([3]),
                    },
                    Instruction::CoroutineJoin {
                        dst: u16::MAX,
                        coroutine: 4,
                        resume_block: 1,
                    },
                ],
            ),
            (
                FunctionId(0),
                vec![
                    Instruction::StaticGet {
                        dst: 5,
                        field_ref: 0,
                    },
                    Instruction::Return { value: 5 },
                ],
            ),
            (
                FunctionId(1),
                vec![
                    Instruction::Move { dst: 1, src: 0 },
                    Instruction::InlineComponent {
                        dst: 2,
                        src: 1,
                        component: 0,
                    },
                    Instruction::StaticSet {
                        field_ref: 0,
                        value: 2,
                    },
                    Instruction::Return { value: u16::MAX },
                ],
            ),
        ],
    );
    configure_stack(&mut artifact, 0, 1);
    artifact.manifest.required_stack_bytes *= 2;
    install_runtime_exception_dependencies(&mut artifact);
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

/// Receive bytes, pass the managed array back to the host, then return its length.
pub(super) fn byte_array_capability_artifact(storage: u8) -> VerifiedArtifact {
    byte_array_capability_artifact_with_arguments(storage, 1)
}

pub(super) fn byte_array_capability_artifact_with_arguments(
    storage: u8,
    arguments: usize,
) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let array = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        artifact.header.runtime_minor = 14;
        artifact.header.semantic_features = 0b110;
        artifact.capabilities.push(Capability {
            namespace: 0,
            name: 1,
            abi_major: 1,
            minimum_abi_minor: 0,
            flags: 1,
            operation_count: 2,
        });
        artifact.manifest.required_capabilities = 1;
        artifact.manifest.maximum_host_requests = 1;
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 1,
            result: primitive(1),
            parameters: vec![],
        };
        artifact.modules[0].types.push(NominalType::Array {
            storage,
            name: 0,
            element: primitive(1),
            super_type: None,
        });
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].functions[0].flags = 1;
        artifact.modules[0].functions[0].register_count = 2;
        artifact.modules[0].functions[0].values =
            crate::artifact::scalar_values(vec![array, primitive(1)]);
        install_entry_blocks(
            artifact,
            vec![
                vec![Instruction::CapabilityCallAsync {
                    dst: 0,
                    capability: 0,
                    operation: 0,
                    args: Box::new([]),
                    resume_block: 1,
                }],
                vec![Instruction::CapabilityCallAsync {
                    dst: u16::MAX,
                    capability: 0,
                    operation: 1,
                    args: vec![0; arguments].into_boxed_slice(),
                    resume_block: 2,
                }],
                vec![
                    Instruction::ArrayLength { dst: 1, array: 0 },
                    Instruction::Return { value: 1 },
                ],
            ],
        );
        configure_stack(artifact, 2, 1);
    })
}

pub(crate) fn matrix_decoded(
    operation: crate::artifact::MatrixOperation,
    destination: u16,
    component: u16,
) -> crate::artifact::DecodedArtifact {
    let mut artifact = crate::decode::records::decode_artifact(
        Arc::from(crate::test_support::minimal_vector()),
        &ArtifactLimits::default(),
    )
    .unwrap();
    artifact.header.runtime_minor = operation.runtime_minor();
    let right_count = operation
        .right_components()
        .unwrap_or(operation.left_components());
    let kind = operation.scalar_kind();
    let counts = [
        operation.left_components(),
        right_count,
        operation.result_components(),
    ];
    let module = &mut artifact.modules[0];
    module.types = vec![function_type(primitive(kind), Vec::new())];
    for count in counts {
        module.types.push(NominalType::InlineValue {
            name: 1,
            components: vec![primitive(kind); count],
        });
    }
    module.declared_types = 4;
    module.constants = (1..=32)
        .map(|value| {
            if kind == 3 {
                Constant::F32((value as f32).to_bits())
            } else {
                Constant::F64((value as f64).to_bits())
            }
        })
        .collect();
    module
        .constants
        .sort_by_key(crate::test_encode::encode_constant);
    let mut main = function(0, 0, vec![primitive(kind); 36], 0);
    for (index, count) in counts.into_iter().enumerate() {
        main.values[index + 32] = crate::artifact::FunctionValue {
            semantic_type: ValueType {
                kind: 8,
                flags: 0,
                nominal_type: TypeId(index as u32 + 1),
            },
            components: vec![
                if kind == 3 {
                    crate::artifact::PhysicalAtom::F32
                } else {
                    crate::artifact::PhysicalAtom::F64
                };
                count
            ],
        };
    }
    module.functions = vec![main];
    module.declared_functions = 1;
    let mut instructions: Vec<_> = (0..32)
        .map(|index| Instruction::Const {
            dst: index as u16,
            constant: module
                .constants
                .iter()
                .position(|constant| match constant {
                    Constant::F32(bits) => *bits == ((index + 1) as f32).to_bits(),
                    Constant::F64(bits) => *bits == ((index + 1) as f64).to_bits(),
                    _ => false,
                })
                .unwrap() as u32,
        })
        .collect();
    instructions.extend([
        Instruction::InlineConstruct {
            dst: 32,
            components: (0..operation.left_components() as u16).collect(),
        },
        Instruction::InlineConstruct {
            dst: 33,
            components: (16..16 + right_count as u16).collect(),
        },
        Instruction::MatrixMath {
            operation,
            dst: destination,
            lhs: 32,
            rhs: operation.right_components().map(|_| 33),
        },
        Instruction::InlineComponent {
            dst: 35,
            src: destination,
            component,
        },
        Instruction::Return { value: 35 },
    ]);
    install_entry_blocks(&mut artifact, vec![instructions]);
    configure_stack(&mut artifact, 0, 1);
    artifact
}

pub(super) fn matrix_artifact(
    operation: crate::artifact::MatrixOperation,
    destination: u16,
    component: u16,
) -> VerifiedArtifact {
    let bytes = crate::test_encode::encode_artifact_rehashed(matrix_decoded(
        operation,
        destination,
        component,
    ))
    .unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

/// Independent scalar opcode baseline: same inputs, row-major products, left-associated sums.
pub(super) fn matrix_comparison_artifact(scalar: bool, repetitions: usize) -> VerifiedArtifact {
    use crate::artifact::MatrixOperation;
    let mut artifact = matrix_decoded(MatrixOperation::MultiplyMatrix, 34, 0);
    let module = &mut artifact.modules[0];
    if scalar {
        module.functions[0]
            .values
            .extend(crate::artifact::scalar_values(vec![primitive(3); 19]));
        module.functions[0].register_count = 55;
    }
    let body = || {
        let mut body = Vec::new();
        if scalar {
            for row in 0..4u16 {
                for column in 0..4u16 {
                    let output = 39 + row * 4 + column;
                    for k in 0..4u16 {
                        body.extend([
                            Instruction::InlineComponent {
                                dst: 36,
                                src: 32,
                                component: row * 4 + k,
                            },
                            Instruction::InlineComponent {
                                dst: 37,
                                src: 33,
                                component: k * 4 + column,
                            },
                            Instruction::Mul {
                                form: 3,
                                dst: if k == 0 { output } else { 38 },
                                lhs: 36,
                                rhs: 37,
                            },
                        ]);
                        if k != 0 {
                            body.push(Instruction::Add {
                                form: 3,
                                dst: output,
                                lhs: output,
                                rhs: 38,
                            });
                        }
                    }
                }
            }
            body.push(Instruction::InlineConstruct {
                dst: 34,
                components: (39..55).collect(),
            });
        } else {
            body.push(Instruction::MatrixMath {
                operation: MatrixOperation::MultiplyMatrix,
                dst: 34,
                lhs: 32,
                rhs: Some(33),
            });
        }
        body
    };
    let mut instructions = std::mem::take(&mut module.code[0].instructions).into_vec();
    instructions.truncate(34);
    for _ in 0..repetitions {
        instructions.extend(body());
    }
    instructions.extend([
        Instruction::InlineComponent {
            dst: 35,
            src: 34,
            component: 0,
        },
        Instruction::Return { value: 35 },
    ]);
    install_entry_blocks(&mut artifact, vec![instructions]);
    configure_stack(&mut artifact, 0, 1);
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

/// A large reusable buffer with a small selectable UTF-16 range.
pub(crate) fn char_array_range_artifact(start: i32, end: i32, capacity: i32) -> VerifiedArtifact {
    let array = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(1),
    };
    let mut constants = vec![
        Constant::I32(start),
        Constant::I32(end),
        Constant::I32(capacity),
        Constant::I32(0),
        Constant::I32(1),
        Constant::I32(2),
        Constant::I32(3),
        Constant::Char('A' as u16),
        Constant::Char(0xd83d),
        Constant::Char(0xde00),
        Constant::Char('Z' as u16),
    ];
    constants.sort_by_key(crate::test_encode::encode_constant);
    constants.dedup();
    let id = |value: Constant| constants.iter().position(|v| *v == value).unwrap() as u32;
    let mut code = vec![
        Instruction::Const {
            dst: 1,
            constant: id(Constant::I32(start)),
        },
        Instruction::Const {
            dst: 2,
            constant: id(Constant::I32(end)),
        },
        Instruction::Const {
            dst: 5,
            constant: id(Constant::I32(capacity)),
        },
        Instruction::NewArray {
            dst: 0,
            type_ref: 1,
            length: 5,
        },
    ];
    for (index, unit) in ['A' as u16, 0xd83d, 0xde00, 'Z' as u16]
        .iter()
        .copied()
        .enumerate()
    {
        code.push(Instruction::Const {
            dst: 3,
            constant: id(Constant::I32(index as i32)),
        });
        code.push(Instruction::Const {
            dst: 4,
            constant: id(Constant::Char(unit)),
        });
        code.push(Instruction::ArrayStore {
            array: 0,
            index: 3,
            value: 4,
        });
    }
    code.push(Instruction::CapabilityCallSync {
        dst: u16::MAX,
        capability: 0,
        operation: 0,
        args: Box::new([0, 1, 2]),
    });
    code.push(Instruction::Return { value: 1 });
    let allocation = code.remove(3);
    let mut prepare = code.drain(..3).collect::<Vec<_>>();
    prepare.push(Instruction::Jump { target: 1 });
    code.insert(0, allocation);
    literal_string_program_blocks_configured(
        primitive(1),
        vec![
            array,
            primitive(1),
            primitive(1),
            primitive(1),
            primitive(6),
            primitive(1),
        ],
        constants,
        &[],
        vec![prepare, code],
        |artifact| {
            artifact.modules[0].types.push(NominalType::Array {
                name: 0,
                storage: 0,
                element: primitive(6),
                super_type: None,
            });
            artifact.modules[0].declared_types = 2;
            artifact.header.semantic_features = 0b1100;
            artifact.capabilities.push(crate::artifact::Capability {
                namespace: 0,
                name: 1,
                abi_major: 1,
                minimum_abi_minor: 0,
                flags: 1,
                operation_count: 1,
            });
            artifact.manifest.required_capabilities = 1;
            artifact.manifest.maximum_host_requests = 1;
        },
    )
}

pub(super) fn inline_record_response_artifact() -> VerifiedArtifact {
    inline_record_response_fixture(false)
}

pub(super) fn wide_inline_record_response_artifact() -> VerifiedArtifact {
    inline_record_response_fixture(true)
}

fn inline_record_response_fixture(wide: bool) -> VerifiedArtifact {
    let base = record_response_artifact(20, true);
    let mut artifact = crate::decode::records::decode_artifact(
        base.decoded().bytes.clone(),
        &ArtifactLimits::default(),
    )
    .unwrap();
    artifact.manifest.required_stack_bytes = if wide { 192 } else { 32 };
    let module = &mut artifact.modules[0];
    let mut bytes = artifact.bytes.to_vec();
    let name = match module.types[1] {
        NominalType::Class { name, .. } => name,
        _ => unreachable!(),
    };
    let start = bytes.len();
    bytes.extend_from_slice(b"fixture.Snapshot.<inline-value>");
    module.strings[name as usize] = ByteRange {
        start,
        end: bytes.len(),
    };
    artifact.bytes = Arc::from(bytes);
    let reference = ValueType {
        kind: 7,
        flags: 0,
        nominal_type: TypeId(0x80000000),
    };
    module.types[1] = NominalType::InlineValue {
        name,
        components: vec![primitive(2), primitive(4), reference],
    };
    module.fields = vec![module.fields.remove(3)];
    if let NominalType::Class { field_start, .. } = &mut module.types[2] {
        *field_start = 0;
    }
    module.functions[0].values[0] = crate::artifact::FunctionValue {
        semantic_type: ValueType {
            kind: 8,
            flags: 0,
            nominal_type: TypeId(1),
        },
        components: vec![
            crate::artifact::PhysicalAtom::I64,
            crate::artifact::PhysicalAtom::F64,
            crate::artifact::PhysicalAtom::Ref32,
        ],
    };
    if wide {
        if let NominalType::InlineValue { components, .. } = &mut module.types[1] {
            components.extend((0..16).map(|_| primitive(2)));
        }
        module.functions[0].values[0]
            .components
            .extend((0..16).map(|_| crate::artifact::PhysicalAtom::I64));
    }
    let instructions = vec![
        Instruction::InlineComponent {
            dst: 2,
            src: 0,
            component: 1,
        },
        Instruction::Return { value: 2 },
    ];
    let cost = instructions.iter().map(|i| i.fixed_cost().unwrap()).sum();
    module.blocks[1].instruction_count = instructions.len() as u32;
    module.blocks[1].declared_fixed_cost = cost;
    module.code[1].instructions = instructions.into_boxed_slice();
    module.code[1].fixed_cost = cost;
    // The only reference component of the new direct value is the label.
    for roots in &mut module.safepoint_roots {
        for reference in &mut roots.references {
            if reference.value == 0 {
                reference.component = 2;
            }
        }
    }
    let bytes = crate::test_encode::encode_artifact_rehashed(artifact).unwrap();
    crate::verify::verify_execution_fixture(Arc::from(bytes), ArtifactLimits::default()).unwrap()
}

#[cfg(feature = "baseline-jit")]
pub(super) fn jit_numeric_loop_artifact() -> VerifiedArtifact {
    let mut operations = vec![Instruction::Const {
        dst: 0,
        constant: 0,
    }];
    for _ in 0..6 {
        operations.push(Instruction::Add {
            form: 1,
            dst: 0,
            lhs: 0,
            rhs: 0,
        });
    }
    operations.push(Instruction::Jump { target: 0 });
    verified_blocks(
        primitive(0),
        0,
        vec![primitive(1)],
        vec![Constant::I32(1)],
        vec![(1, operations)],
        1,
    )
}

#[cfg(feature = "baseline-jit")]
pub(crate) fn jit_heap_loop_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let reference = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        artifact.modules[0].types[0] = NominalType::Function {
            name: 1,
            flags: 0,
            result: primitive(0),
            parameters: Vec::new(),
        };
        artifact.modules[0]
            .types
            .push(plain_class(TypeId(u32::MAX), 0, 1));
        artifact.modules[0].declared_types = 2;
        artifact.modules[0].fields = vec![Field {
            owner: TypeId(1),
            name: 0,
            value_type: primitive(1),
            flags: 1,
        }];
        artifact.modules[0].constants = vec![Constant::I32(1)];
        let function = &mut artifact.modules[0].functions[0];
        function.register_count = 3;
        function.values =
            crate::artifact::scalar_values(vec![reference, primitive(1), primitive(1)]);
        install_entry_blocks(
            artifact,
            vec![
                vec![
                    Instruction::NewObject {
                        dst: 0,
                        type_ref: 1,
                    },
                    Instruction::Jump { target: 1 },
                ],
                vec![
                    Instruction::Const {
                        dst: 1,
                        constant: 0,
                    },
                    Instruction::FieldGet {
                        dst: 2,
                        receiver: 0,
                        field_ref: 0,
                    },
                    Instruction::Add {
                        form: 1,
                        dst: 2,
                        lhs: 2,
                        rhs: 1,
                    },
                    Instruction::FieldSet {
                        receiver: 0,
                        field_ref: 0,
                        value: 2,
                    },
                    Instruction::Jump { target: 1 },
                ],
            ],
        );
        artifact.modules[0].blocks[1].flags = 1;
        configure_stack(artifact, 3, 1);
    })
}

#[cfg(feature = "baseline-jit")]
pub(super) fn jit_connected_loop_artifact(fault: bool) -> VerifiedArtifact {
    jit_counted_loop_artifact(fault, 7)
}

#[cfg(feature = "baseline-jit")]
pub(super) fn jit_counted_loop_artifact(fault: bool, bound: i32) -> VerifiedArtifact {
    let mut body = vec![Instruction::Add {
        form: 1,
        dst: 0,
        lhs: 0,
        rhs: 1,
    }];
    if fault {
        body.extend([
            Instruction::Sub {
                form: 1,
                dst: 4,
                lhs: 2,
                rhs: 0,
            },
            Instruction::Div {
                form: 1,
                dst: 4,
                lhs: 1,
                rhs: 4,
            },
        ]);
    }
    body.extend([
        Instruction::Less {
            form: 1,
            dst: 3,
            lhs: 0,
            rhs: 2,
        },
        Instruction::Branch {
            condition: 3,
            true_block: 2,
            false_block: 3,
        },
    ]);
    verified_blocks(
        primitive(1),
        0,
        vec![
            primitive(1),
            primitive(1),
            primitive(1),
            primitive(5),
            primitive(1),
        ],
        vec![Constant::I32(0), Constant::I32(1), Constant::I32(bound)],
        vec![
            (
                1,
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: 0,
                    },
                    Instruction::Const {
                        dst: 1,
                        constant: 1,
                    },
                    Instruction::Const {
                        dst: 2,
                        constant: 2,
                    },
                    Instruction::Const {
                        dst: 4,
                        constant: 0,
                    },
                    Instruction::Jump { target: 1 },
                ],
            ),
            (1, body),
            (
                1,
                vec![
                    Instruction::Add {
                        form: 1,
                        dst: 4,
                        lhs: 4,
                        rhs: 0,
                    },
                    Instruction::Jump { target: 1 },
                ],
            ),
            (0, vec![Instruction::Return { value: 0 }]),
        ],
        1,
    )
}

#[cfg(feature = "baseline-jit")]
pub(super) fn jit_float_loop_artifact() -> VerifiedArtifact {
    let init = (0..5)
        .map(|dst| Instruction::Const {
            dst,
            constant: dst.into(),
        })
        .chain([Instruction::Jump { target: 1 }])
        .collect();
    verified_blocks(
        primitive(4),
        0,
        vec![
            primitive(1),
            primitive(1),
            primitive(1),
            primitive(4),
            primitive(4),
            primitive(5),
        ],
        vec![
            Constant::I32(0),
            Constant::I32(1),
            Constant::I32(43),
            Constant::F64(1.0_f64.to_bits()),
            Constant::F64(0xfff0_0000_0000_1234),
        ],
        vec![
            (1, init),
            (
                1,
                vec![
                    Instruction::Less {
                        form: 1,
                        dst: 5,
                        lhs: 0,
                        rhs: 2,
                    },
                    Instruction::Branch {
                        condition: 5,
                        true_block: 2,
                        false_block: 3,
                    },
                ],
            ),
            (
                1,
                vec![
                    Instruction::Sub {
                        form: 4,
                        dst: 4,
                        lhs: 4,
                        rhs: 3,
                    },
                    Instruction::Add {
                        form: 1,
                        dst: 0,
                        lhs: 0,
                        rhs: 1,
                    },
                    Instruction::Jump { target: 1 },
                ],
            ),
            (0, vec![Instruction::Return { value: 4 }]),
        ],
        1,
    )
}

#[cfg(feature = "baseline-jit")]
pub(super) fn jit_packed_loop_artifact(
    form: u8,
    lanes: u16,
    bound: i32,
    dependent: bool,
) -> VerifiedArtifact {
    use Instruction::*;
    let mut registers = vec![primitive(1), primitive(1), primitive(1), primitive(5)];
    registers.extend((0..lanes + 2).map(|_| primitive(form)));
    let mut init = vec![
        Const {
            dst: 0,
            constant: 0,
        },
        Const {
            dst: 1,
            constant: 1,
        },
    ];
    let mut body = Vec::new();
    for x in 6..6 + lanes {
        init.push(if x == 6 {
            Const {
                dst: x,
                constant: 4,
            }
        } else {
            Convert {
                form: 0,
                dst: x,
                src: 1,
            }
        });
        body.extend([
            Const {
                dst: 4,
                constant: 3,
            },
            Add {
                form,
                dst: 5,
                lhs: if dependent && x == 7 { 6 } else { x },
                rhs: 4,
            },
            Move { dst: x, src: 5 },
        ]);
    }
    init.push(Jump { target: 1 });
    body.extend([
        Const {
            dst: 1,
            constant: 1,
        },
        Add {
            form: 1,
            dst: 2,
            lhs: 0,
            rhs: 1,
        },
        Move { dst: 0, src: 2 },
        Jump { target: 1 },
    ]);
    let (step, nan) = if form == 3 {
        (
            Constant::F32(1.25_f32.to_bits()),
            Constant::F32(0xff80_1234),
        )
    } else {
        (
            Constant::F64(1.25_f64.to_bits()),
            Constant::F64(0xfff0_0000_0000_1234),
        )
    };
    verified_blocks(
        primitive(1),
        0,
        registers,
        vec![
            Constant::I32(0),
            Constant::I32(1),
            Constant::I32(bound),
            step,
            nan,
        ],
        vec![
            (1, init),
            (
                1,
                vec![
                    Move { dst: 1, src: 0 },
                    Const {
                        dst: 2,
                        constant: 2,
                    },
                    Less {
                        form: 1,
                        dst: 3,
                        lhs: 1,
                        rhs: 2,
                    },
                    Branch {
                        condition: 3,
                        true_block: 2,
                        false_block: 3,
                    },
                ],
            ),
            (1, body),
            (
                0,
                vec![
                    Convert {
                        form: 0,
                        dst: 1,
                        src: 5 + lanes,
                    },
                    Return { value: 1 },
                ],
            ),
        ],
        1,
    )
}

#[cfg(feature = "baseline-jit")]
pub(super) fn jit_large_region_artifact(wide: bool) -> VerifiedArtifact {
    let mut blocks = Vec::new();
    for block in 0..24 {
        let mut ops = if block == 0 {
            vec![Instruction::Const {
                dst: 0,
                constant: 0,
            }]
        } else {
            Vec::new()
        };
        for _ in 0..if wide { 20 } else { 1 } {
            ops.push(Instruction::Add {
                form: 1,
                dst: 0,
                lhs: 0,
                rhs: 0,
            });
        }
        ops.push(Instruction::Jump { target: block + 1 });
        blocks.push((0, ops));
    }
    blocks.push((0, vec![Instruction::Return { value: 0 }]));
    verified_blocks(
        primitive(1),
        0,
        vec![primitive(1)],
        vec![Constant::I32(1)],
        blocks,
        1,
    )
}

#[cfg(all(test, feature = "baseline-jit"))]
pub(super) fn jit_leaf_loop_artifact(divide: bool, split_call: bool) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let int = primitive(1);
        let module = &mut artifact.modules[0];
        module.types = vec![
            function_type(primitive(0), vec![]),
            function_type(int, vec![int]),
        ];
        module.declared_types = 2;
        module.constants = vec![Constant::I32(13), Constant::I32(31)];
        let caller_blocks = 2 + u32::from(split_call);
        module.functions = vec![
            function(0, 0, vec![int, int], 0),
            function(1, 1, vec![int, int, int], caller_blocks),
        ];
        module.declared_functions = 2;
        module.functions[0].block_count = caller_blocks;
        let mut blocks = vec![
            (
                FunctionId(0),
                vec![
                    Instruction::Const {
                        dst: 0,
                        constant: 0,
                    },
                    Instruction::Const {
                        dst: 1,
                        constant: 1,
                    },
                    Instruction::Jump { target: 1 },
                ],
            ),
            (
                FunctionId(0),
                vec![
                    Instruction::Add {
                        form: 1,
                        dst: 0,
                        lhs: 0,
                        rhs: 1,
                    },
                    Instruction::CallDirect {
                        dst: 0,
                        function_ref: 1,
                        args: Box::new([0]),
                    },
                    Instruction::Const {
                        dst: 1,
                        constant: 1,
                    },
                    Instruction::Add {
                        form: 1,
                        dst: 0,
                        lhs: 0,
                        rhs: 1,
                    },
                    Instruction::Jump { target: 1 },
                ],
            ),
            (
                FunctionId(1),
                vec![
                    Instruction::Const {
                        dst: 1,
                        constant: 1,
                    },
                    if divide {
                        Instruction::Div {
                            form: 1,
                            dst: 2,
                            lhs: 0,
                            rhs: 1,
                        }
                    } else {
                        Instruction::Add {
                            form: 1,
                            dst: 2,
                            lhs: 0,
                            rhs: 1,
                        }
                    },
                    Instruction::Return { value: 2 },
                ],
            ),
        ];
        if split_call {
            let suffix = blocks[1].1.split_off(1);
            blocks[1].1.push(Instruction::Jump { target: 2 });
            blocks.insert(2, (FunctionId(0), suffix));
        }
        install_owned_blocks(artifact, blocks);
        artifact.modules[0].blocks[1].flags = 1;
        configure_stack(artifact, 3, 2);
    })
}

#[cfg(feature = "baseline-jit")]
pub(super) fn jit_integer_reduction_artifact(array: bool, weighted: bool) -> VerifiedArtifact {
    jit_bounded_reduction_artifact(array, weighted, None)
}

#[cfg(all(test, feature = "baseline-jit"))]
pub(super) fn jit_bounded_reduction_artifact(
    array: bool,
    weighted: bool,
    limit: Option<i32>,
) -> VerifiedArtifact {
    integer_loop(array, weighted, limit, LoopUpdate::None)
}

#[cfg(all(test, feature = "baseline-jit"))]
pub(super) fn jit_array_update_artifact(limit: Option<i32>) -> VerifiedArtifact {
    integer_loop(true, false, limit, LoopUpdate::Always)
}

#[cfg(all(test, feature = "baseline-jit"))]
pub(super) fn jit_conditional_update_artifact(limit: Option<i32>) -> VerifiedArtifact {
    integer_loop(true, false, limit, LoopUpdate::Conditional)
}

#[cfg(all(test, feature = "baseline-jit"))]
enum LoopUpdate {
    None,
    Always,
    Conditional,
}

#[cfg(all(test, feature = "baseline-jit"))]
fn integer_loop(
    array: bool,
    weighted: bool,
    limit: Option<i32>,
    update: LoopUpdate,
) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        use Instruction::*;
        let int = primitive(1);
        let reference = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        let m = &mut artifact.modules[0];
        m.types = vec![
            function_type(int, vec![]),
            NominalType::Array {
                storage: 0,
                name: 0,
                super_type: None,
                element: int,
            },
        ];
        m.declared_types = 2;
        let constants = [0, 1, 8, 16, 19, 31, i32::MAX, limit.unwrap_or(19)];
        m.constants = constants.into_iter().map(Constant::I32).collect();
        m.constants.sort_by_key(crate::test_encode::encode_constant);
        m.constants.dedup();
        let indices = constants.map(|n| {
            m.constants
                .iter()
                .position(|c| *c == Constant::I32(n))
                .unwrap() as u32
        });
        m.functions = vec![function(
            0,
            0,
            vec![reference, int, int, int, int, primitive(5), int],
            0,
        )];
        m.declared_functions = 1;
        let mut init = vec![
            NewArray {
                dst: 0,
                type_ref: 1,
                length: 1,
            },
            Const {
                dst: 2,
                constant: indices[6],
            },
        ];
        for &constant in &indices[..4] {
            init.extend([
                Const { dst: 1, constant },
                ArrayStore {
                    array: 0,
                    index: 1,
                    value: 2,
                },
            ]);
        }
        init.extend([
            Const {
                dst: 1,
                constant: indices[0],
            },
            Jump { target: 2 },
        ]);
        if limit.is_some() {
            init.insert(
                1,
                Const {
                    dst: 6,
                    constant: indices[7],
                },
            );
        }
        let test = vec![
            Move { dst: 3, src: 1 },
            if limit.is_some() {
                Move { dst: 4, src: 6 }
            } else if array {
                ArrayLength { dst: 4, array: 0 }
            } else {
                Const {
                    dst: 4,
                    constant: indices[4],
                }
            },
            Less {
                form: 1,
                dst: 5,
                lhs: 3,
                rhs: 4,
            },
            Branch {
                condition: 5,
                true_block: 3,
                false_block: 4,
            },
        ];
        let mut body = if weighted {
            vec![
                Const {
                    dst: 3,
                    constant: indices[5],
                },
                Mul {
                    form: 1,
                    dst: 4,
                    lhs: 2,
                    rhs: 3,
                },
                Move { dst: 2, src: 1 },
                ArrayLoad {
                    dst: 3,
                    array: 0,
                    index: 2,
                },
                BitXor {
                    form: 1,
                    dst: 2,
                    lhs: 4,
                    rhs: 3,
                },
            ]
        } else if array {
            vec![
                Move { dst: 3, src: 1 },
                ArrayLoad {
                    dst: 4,
                    array: 0,
                    index: 3,
                },
                Add {
                    form: 1,
                    dst: 3,
                    lhs: 2,
                    rhs: 4,
                },
                Move { dst: 2, src: 3 },
            ]
        } else {
            vec![
                Const {
                    dst: 3,
                    constant: indices[5],
                },
                Mul {
                    form: 1,
                    dst: 4,
                    lhs: 2,
                    rhs: 3,
                },
                BitXor {
                    form: 1,
                    dst: 2,
                    lhs: 4,
                    rhs: 1,
                },
            ]
        };
        if matches!(update, LoopUpdate::Always) {
            body.push(ArrayStore {
                array: 0,
                index: 1,
                value: 2,
            });
        }
        body.extend([
            Const {
                dst: 3,
                constant: indices[1],
            },
            Add {
                form: 1,
                dst: 4,
                lhs: 1,
                rhs: 3,
            },
            Move { dst: 1, src: 4 },
            Jump { target: 2 },
        ]);
        let mut blocks = vec![
            vec![
                Const {
                    dst: 1,
                    constant: indices[4],
                },
                Jump { target: 1 },
            ],
            init,
            test,
            body,
            vec![Return { value: 2 }],
        ];
        if matches!(update, LoopUpdate::Conditional) {
            // Odd iterations store before reading. Even iterations skip the store.
            let join = std::mem::replace(
                &mut blocks[3],
                vec![
                    Const {
                        dst: 3,
                        constant: indices[1],
                    },
                    BitAnd {
                        form: 1,
                        dst: 4,
                        lhs: 1,
                        rhs: 3,
                    },
                    Equal {
                        form: 1,
                        dst: 5,
                        lhs: 4,
                        rhs: 3,
                    },
                    Branch {
                        condition: 5,
                        true_block: 5,
                        false_block: 6,
                    },
                ],
            );
            blocks.push(vec![
                ArrayStore {
                    array: 0,
                    index: 1,
                    value: 1,
                },
                Jump { target: 6 },
            ]);
            blocks.push(join);
        }
        install_entry_blocks(artifact, blocks);
        artifact.modules[0].blocks[2].flags = 1;
        configure_stack(artifact, 7, 1);
    })
}

#[cfg(all(test, feature = "baseline-jit"))]
pub(super) fn jit_nested_array_loop_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        let int = primitive(1);
        let array = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        let m = &mut artifact.modules[0];
        m.types = vec![
            function_type(primitive(0), vec![]),
            NominalType::Array {
                storage: 0,
                name: 0,
                super_type: None,
                element: int,
            },
            function_type(int, vec![array, int]),
        ];
        m.declared_types = 3;
        m.constants = vec![Constant::I32(0), Constant::I32(1), Constant::I32(2)];
        m.functions = vec![
            function(0, 0, vec![array, int, int, int], 0),
            function(2, 2, vec![array, int, int], 3),
            function(2, 2, vec![array, int, int, int, int, primitive(5)], 4),
        ];
        m.functions[0].block_count = 3;
        m.functions[2].block_count = 3;
        m.declared_functions = 3;
        use Instruction::*;
        install_owned_blocks(
            artifact,
            vec![
                (
                    FunctionId(0),
                    vec![
                        Const {
                            dst: 2,
                            constant: 2,
                        },
                        Jump { target: 1 },
                    ],
                ),
                (
                    FunctionId(0),
                    vec![
                        NewArray {
                            dst: 0,
                            type_ref: 1,
                            length: 2,
                        },
                        Const {
                            dst: 1,
                            constant: 0,
                        },
                        Const {
                            dst: 3,
                            constant: 1,
                        },
                        Jump { target: 2 },
                    ],
                ),
                (
                    FunctionId(0),
                    vec![
                        Add {
                            form: 1,
                            dst: 1,
                            lhs: 1,
                            rhs: 3,
                        },
                        CallDirect {
                            dst: 2,
                            function_ref: 1,
                            args: Box::new([0, 1]),
                        },
                        Jump { target: 2 },
                    ],
                ),
                (
                    FunctionId(1),
                    vec![
                        CallDirect {
                            dst: 2,
                            function_ref: 2,
                            args: Box::new([0, 1]),
                        },
                        Return { value: 2 },
                    ],
                ),
                (
                    FunctionId(2),
                    vec![
                        Const {
                            dst: 2,
                            constant: 0,
                        },
                        Const {
                            dst: 3,
                            constant: 1,
                        },
                        Jump { target: 5 },
                    ],
                ),
                (
                    FunctionId(2),
                    vec![
                        ArrayLoad {
                            dst: 4,
                            array: 0,
                            index: 2,
                        },
                        Add {
                            form: 1,
                            dst: 4,
                            lhs: 4,
                            rhs: 3,
                        },
                        ArrayStore {
                            array: 0,
                            index: 2,
                            value: 4,
                        },
                        Add {
                            form: 1,
                            dst: 2,
                            lhs: 2,
                            rhs: 3,
                        },
                        Less {
                            form: 1,
                            dst: 5,
                            lhs: 2,
                            rhs: 1,
                        },
                        Branch {
                            condition: 5,
                            true_block: 5,
                            false_block: 6,
                        },
                    ],
                ),
                (FunctionId(2), vec![Return { value: 4 }]),
            ],
        );
        artifact.modules[0].blocks[2].flags = 1;
        artifact.modules[0].blocks[5].flags = 1;
        configure_stack(artifact, 6, 3);
    })
}

#[cfg(all(test, feature = "baseline-jit"))]
pub(super) fn jit_checked_index_artifact(diamond: bool) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        use Instruction::*;
        let int = primitive(1);
        let boolean = primitive(5);
        let unit = primitive(0);
        let array = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        let m = &mut artifact.modules[0];
        m.types = vec![
            function_type(unit, vec![]),
            NominalType::Array {
                storage: 0,
                name: 0,
                super_type: None,
                element: int,
            },
            function_type(int, vec![array, int]),
            function_type(unit, vec![boolean]),
        ];
        m.declared_types = 4;
        m.constants = vec![Constant::I32(0), Constant::I32(1), Constant::I32(19)];
        m.functions = vec![
            function(0, 0, vec![array, int, int, int, int, boolean], 0),
            function(2, 2, vec![array, int, int, boolean], 4),
            function(3, 1, vec![boolean], if diamond { 8 } else { 5 }),
        ];
        m.functions[0].block_count = 4;
        m.functions[2].block_count = 3;
        m.declared_functions = 3;
        let mut blocks = vec![
            (
                FunctionId(0),
                vec![
                    Const {
                        dst: 2,
                        constant: 2,
                    },
                    Jump { target: 1 },
                ],
            ),
            (
                FunctionId(0),
                vec![
                    NewArray {
                        dst: 0,
                        type_ref: 1,
                        length: 2,
                    },
                    Const {
                        dst: 1,
                        constant: 0,
                    },
                    Const {
                        dst: 3,
                        constant: 1,
                    },
                    ArrayStore {
                        array: 0,
                        index: 1,
                        value: 2,
                    },
                    Jump { target: 2 },
                ],
            ),
            (
                FunctionId(0),
                vec![
                    Const {
                        dst: 3,
                        constant: 1,
                    },
                    CallDirect {
                        dst: 4,
                        function_ref: 1,
                        args: Box::new([0, 1]),
                    },
                    Add {
                        form: 1,
                        dst: 1,
                        lhs: 1,
                        rhs: 3,
                    },
                    Less {
                        form: 1,
                        dst: 5,
                        lhs: 1,
                        rhs: 2,
                    },
                    Branch {
                        condition: 5,
                        true_block: 2,
                        false_block: 3,
                    },
                ],
            ),
            (FunctionId(0), vec![Return { value: u16::MAX }]),
            (
                FunctionId(1),
                vec![
                    ArrayLength { dst: 2, array: 0 },
                    Less {
                        form: 1,
                        dst: 3,
                        lhs: 1,
                        rhs: 2,
                    },
                    CallDirect {
                        dst: u16::MAX,
                        function_ref: 2,
                        args: Box::new([3]),
                    },
                    ArrayLoad {
                        dst: 2,
                        array: 0,
                        index: 1,
                    },
                    Return { value: 2 },
                ],
            ),
            (
                FunctionId(2),
                vec![Branch {
                    condition: 0,
                    true_block: if diamond { 9 } else { 6 },
                    false_block: if diamond { 10 } else { 7 },
                }],
            ),
            (FunctionId(2), vec![Return { value: u16::MAX }]),
            (FunctionId(2), vec![Return { value: u16::MAX }]),
        ];
        if diamond {
            // Split the callee on a live argument, write a different index
            // on each edge, and join before the nested check and read.
            m.functions[1].block_count = 4;
            blocks.splice(
                4..4,
                [
                    (
                        FunctionId(1),
                        vec![
                            Const {
                                dst: 2,
                                constant: 1,
                            },
                            Less {
                                form: 1,
                                dst: 3,
                                lhs: 1,
                                rhs: 2,
                            },
                            Branch {
                                condition: 3,
                                true_block: 5,
                                false_block: 6,
                            },
                        ],
                    ),
                    (
                        FunctionId(1),
                        vec![
                            Const {
                                dst: 1,
                                constant: 1,
                            },
                            Jump { target: 7 },
                        ],
                    ),
                    (
                        FunctionId(1),
                        vec![
                            Const {
                                dst: 1,
                                constant: 0,
                            },
                            Jump { target: 7 },
                        ],
                    ),
                ],
            );
        }
        install_owned_blocks(artifact, blocks);
        artifact.modules[0].blocks[2].flags = 1;
        configure_stack(artifact, 6, 3);
    })
}

#[cfg(all(test, feature = "baseline-jit"))]
pub(super) fn jit_validation_artifact(nested_calls: usize, helpers: usize) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        use Instruction::*;
        let int = primitive(1);
        let boolean = primitive(5);
        let unit = primitive(0);
        let m = &mut artifact.modules[0];
        let array = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(2),
        };
        m.types = vec![
            function_type(unit, vec![]),
            function_type(unit, vec![boolean]),
            NominalType::Array {
                storage: 0,
                name: 0,
                super_type: None,
                element: int,
            },
        ];
        m.declared_types = 3;
        m.constants = vec![
            Constant::I32(0),
            Constant::I32(1),
            Constant::I32(2),
            Constant::I32(-1),
        ];
        m.functions = vec![
            function(0, 0, vec![int, int, int, boolean], 0),
            function(1, 1, vec![boolean, int, array], 2),
        ];
        m.functions[0].block_count = 2;
        m.functions[1].block_count = 3;
        m.declared_functions = 2;
        let mut blocks = vec![
            (
                FunctionId(0),
                vec![
                    Const {
                        dst: 0,
                        constant: 0,
                    },
                    Const {
                        dst: 1,
                        constant: 1,
                    },
                    Const {
                        dst: 2,
                        constant: 2,
                    },
                    Jump { target: 1 },
                ],
            ),
            (
                FunctionId(0),
                vec![
                    Add {
                        form: 1,
                        dst: 0,
                        lhs: 0,
                        rhs: 1,
                    },
                    Less {
                        form: 1,
                        dst: 3,
                        lhs: 0,
                        rhs: 2,
                    },
                    CallDirect {
                        dst: u16::MAX,
                        function_ref: 1,
                        args: Box::new([3]),
                    },
                    Jump { target: 1 },
                ],
            ),
            (
                FunctionId(1),
                vec![
                    Const {
                        dst: 1,
                        constant: 3,
                    },
                    Branch {
                        condition: 0,
                        true_block: 3,
                        false_block: 4,
                    },
                ],
            ),
            (FunctionId(1), vec![Return { value: u16::MAX }]),
            (
                FunctionId(1),
                vec![
                    NewArray {
                        dst: 2,
                        type_ref: 2,
                        length: 1,
                    },
                    Return { value: u16::MAX },
                ],
            ),
        ];
        if nested_calls > 0 {
            // Seven validation calls, each with a nested allocation path, would
            // exceed the twelve-site limit before reaching the loop backedge.
            let repeat = &mut blocks[1].1;
            for _ in 1..nested_calls {
                repeat.insert(
                    2,
                    CallDirect {
                        dst: u16::MAX,
                        function_ref: 1,
                        args: Box::new([3]),
                    },
                );
            }
            m.types.push(function_type(unit, vec![int]));
            m.declared_types += 1;
            m.functions.push(function(3, 1, vec![int, array], 5));
            m.functions[2].block_count = 2;
            m.declared_functions += 1;
            blocks[4].1 = vec![
                CallDirect {
                    dst: u16::MAX,
                    function_ref: 2,
                    args: Box::new([1]),
                },
                Return { value: u16::MAX },
            ];
            blocks.push((FunctionId(2), vec![Jump { target: 6 }]));
            blocks.push((
                FunctionId(2),
                vec![
                    NewArray {
                        dst: 1,
                        type_ref: 2,
                        length: 0,
                    },
                    Return { value: u16::MAX },
                ],
            ));
        }
        if helpers != 0 {
            // Both call sites reach the same successful branch. Its leaf calls
            // can exhaust the region budget on a later visit to the callee.
            assert!(nested_calls > 0);
            // Warm both stack levels before the native success and failure iterations.
            m.constants[2] = Constant::I32(3);
            m.functions.push(function(3, 1, vec![int], 7));
            m.declared_functions += 1;
            blocks.push((FunctionId(3), vec![Return { value: u16::MAX }]));
            for _ in 0..helpers {
                blocks[3].1.insert(
                    0,
                    CallDirect {
                        dst: u16::MAX,
                        function_ref: 3,
                        args: Box::new([1]),
                    },
                );
            }
        }
        install_owned_blocks(artifact, blocks);
        artifact.modules[0].blocks[1].flags = 1;
        configure_stack(artifact, 4, 3);
    })
}

#[cfg(all(test, feature = "baseline-jit"))]
pub(super) fn jit_array_reference_artifact() -> VerifiedArtifact {
    use Instruction::*;
    verified_mutated(|artifact| {
        artifact.header.runtime_minor = 11;
        let int = primitive(1);
        let array = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        let m = &mut artifact.modules[0];
        m.types = vec![
            function_type(primitive(0), vec![]),
            NominalType::Array {
                storage: 0,
                name: 0,
                super_type: None,
                element: int,
            },
            function_type(array, vec![array, int]),
        ];
        m.declared_types = 3;
        m.constants = vec![Constant::I32(0), Constant::I32(1), Constant::I32(5)];
        m.functions = vec![
            function(0, 0, vec![array, int, int, int, array], 0),
            function(2, 2, vec![array, int, int], 3),
        ];
        m.functions[0].block_count = 3;
        m.functions[1].block_count = 16;
        m.declared_functions = 2;
        let mut blocks = vec![
            (
                FunctionId(0),
                vec![
                    Const {
                        dst: 2,
                        constant: 2,
                    },
                    Jump { target: 1 },
                ],
            ),
            (
                FunctionId(0),
                vec![
                    NewArray {
                        dst: 0,
                        type_ref: 1,
                        length: 2,
                    },
                    Const {
                        dst: 1,
                        constant: 0,
                    },
                    Const {
                        dst: 3,
                        constant: 1,
                    },
                    Jump { target: 2 },
                ],
            ),
            (
                FunctionId(0),
                vec![
                    Add {
                        form: 1,
                        dst: 1,
                        lhs: 1,
                        rhs: 3,
                    },
                    CallDirect {
                        dst: 4,
                        function_ref: 1,
                        args: Box::new([0, 1]),
                    },
                    ArrayLoad {
                        dst: 2,
                        array: 4,
                        index: 1,
                    },
                    Jump { target: 2 },
                ],
            ),
            (
                FunctionId(1),
                vec![
                    ValueHash {
                        form: 1,
                        dst: 2,
                        source: 1,
                    },
                    Jump { target: 4 },
                ],
            ),
        ];
        // Reach the last bit of the inline graph's visited set.
        for target in 5..=18 {
            blocks.push((FunctionId(1), vec![Jump { target }]));
        }
        blocks.push((
            FunctionId(1),
            vec![
                ArrayStore {
                    array: 0,
                    index: 2,
                    value: 1,
                },
                Return { value: 0 },
            ],
        ));
        install_owned_blocks(artifact, blocks);
        artifact.modules[0].blocks[2].flags = 1;
        configure_stack(artifact, 5, 2);
    })
}

#[cfg(all(test, feature = "baseline-jit"))]
pub(super) fn jit_store_then_allocate_artifact() -> VerifiedArtifact {
    verified_mutated(|artifact| {
        use Instruction::*;
        let int = primitive(1);
        let unit = primitive(0);
        let array = ValueType {
            kind: 7,
            flags: 0,
            nominal_type: TypeId(1),
        };
        let m = &mut artifact.modules[0];
        m.types = vec![
            function_type(unit, vec![]),
            NominalType::Array {
                storage: 0,
                name: 0,
                super_type: None,
                element: int,
            },
            function_type(unit, vec![array, int]),
            function_type(int, vec![array, int]),
        ];
        m.declared_types = 4;
        m.constants = vec![Constant::I32(0), Constant::I32(1), Constant::I32(5)];
        m.functions = vec![
            function(0, 0, vec![array, int, int, int, int, primitive(5)], 0),
            function(2, 2, vec![array, int], 4),
            function(3, 2, vec![array, int, int, array], 5),
        ];
        m.functions[0].block_count = 4;
        m.functions[2].block_count = 2;
        m.declared_functions = 3;
        install_owned_blocks(
            artifact,
            vec![
                (
                    FunctionId(0),
                    vec![
                        Const {
                            dst: 2,
                            constant: 2,
                        },
                        Jump { target: 1 },
                    ],
                ),
                (
                    FunctionId(0),
                    vec![
                        NewArray {
                            dst: 0,
                            type_ref: 1,
                            length: 2,
                        },
                        Const {
                            dst: 1,
                            constant: 0,
                        },
                        Jump { target: 2 },
                    ],
                ),
                (
                    FunctionId(0),
                    vec![
                        Const {
                            dst: 3,
                            constant: 1,
                        },
                        CallDirect {
                            dst: u16::MAX,
                            function_ref: 1,
                            args: Box::new([0, 1]),
                        },
                        CallDirect {
                            dst: 4,
                            function_ref: 2,
                            args: Box::new([0, 1]),
                        },
                        Add {
                            form: 1,
                            dst: 1,
                            lhs: 4,
                            rhs: 3,
                        },
                        Less {
                            form: 1,
                            dst: 5,
                            lhs: 1,
                            rhs: 2,
                        },
                        Branch {
                            condition: 5,
                            true_block: 2,
                            false_block: 3,
                        },
                    ],
                ),
                (FunctionId(0), vec![Return { value: u16::MAX }]),
                (
                    FunctionId(1),
                    vec![
                        ArrayStore {
                            array: 0,
                            index: 1,
                            value: 1,
                        },
                        Return { value: u16::MAX },
                    ],
                ),
                (
                    FunctionId(2),
                    vec![
                        ArrayLoad {
                            dst: 2,
                            array: 0,
                            index: 1,
                        },
                        Jump { target: 6 },
                    ],
                ),
                (
                    FunctionId(2),
                    vec![
                        NewArray {
                            dst: 3,
                            type_ref: 1,
                            length: 1,
                        },
                        Return { value: 2 },
                    ],
                ),
            ],
        );
        artifact.modules[0].blocks[2].flags = 1;
        configure_stack(artifact, 6, 2);
    })
}

#[cfg(feature = "baseline-jit")]
pub(super) fn jit_conditional_callee(seed: i32, early: bool, divide: bool) -> VerifiedArtifact {
    verified_mutated(|artifact| {
        use Instruction::*;
        let int = primitive(1);
        let module = &mut artifact.modules[0];
        module.types = vec![function_type(int, vec![]), function_type(int, vec![int])];
        module.declared_types = 2;
        let constants = [0, 3, 7, 9, -4];
        let input = constants.iter().position(|&n| n == seed).unwrap() as u32;
        module.constants = constants.into_iter().map(Constant::I32).collect();
        module.functions = vec![
            function(0, 0, vec![int, int], 0),
            function(1, 1, vec![int, int], 2),
            function(1, 1, vec![int, int, primitive(5)], 3),
        ];
        module.declared_functions = 3;
        module.functions[0].block_count = 2;
        module.functions[2].block_count = 4;
        let outer = || CallDirect {
            dst: 1,
            function_ref: 1,
            args: Box::new([0]),
        };
        let blocks = vec![
            (
                FunctionId(0),
                vec![
                    Const {
                        dst: 0,
                        constant: input,
                    },
                    outer(),
                    Jump { target: 1 },
                ],
            ),
            (
                FunctionId(0),
                vec![
                    Const {
                        dst: 0,
                        constant: input,
                    },
                    outer(),
                    Add {
                        form: 1,
                        dst: 0,
                        lhs: 0,
                        rhs: 1,
                    },
                    Return { value: 0 },
                ],
            ),
            (
                FunctionId(1),
                vec![
                    CallDirect {
                        dst: 1,
                        function_ref: 2,
                        args: Box::new([0]),
                    },
                    Add {
                        form: 1,
                        dst: 0,
                        lhs: 1,
                        rhs: 0,
                    },
                    Return { value: 0 },
                ],
            ),
            (
                FunctionId(2),
                vec![
                    Const {
                        dst: 1,
                        constant: 0,
                    },
                    Less {
                        form: 1,
                        dst: 2,
                        lhs: 0,
                        rhs: 1,
                    },
                    Branch {
                        condition: 2,
                        true_block: 4,
                        false_block: 5,
                    },
                ],
            ),
            (
                FunctionId(2),
                vec![
                    Const {
                        dst: 1,
                        constant: 1,
                    },
                    if divide {
                        Div {
                            form: 1,
                            dst: 0,
                            lhs: 0,
                            rhs: 1,
                        }
                    } else {
                        Add {
                            form: 1,
                            dst: 0,
                            lhs: 0,
                            rhs: 1,
                        }
                    },
                    Jump { target: 6 },
                ],
            ),
            (
                FunctionId(2),
                vec![if early {
                    Return { value: 0 }
                } else {
                    Jump { target: 6 }
                }],
            ),
            (
                FunctionId(2),
                vec![
                    Add {
                        form: 1,
                        dst: 1,
                        lhs: 0,
                        rhs: 0,
                    },
                    Return { value: 1 },
                ],
            ),
        ];
        install_owned_blocks(artifact, blocks);
        configure_stack(artifact, 3, 3);
    })
}
