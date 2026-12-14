/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! One frame footprint for range admission and scalar promotion analysis.
use super::*;

pub(super) struct Access {
    pub offset: u32,
    pub ty: Type,
    pub write: bool,
}

pub(super) fn visit(op: Operation, copies: &[Copy], mut visit: impl FnMut(Access)) -> Option<()> {
    let mut add = |offset, ty, write| visit(Access { offset, ty, write });
    if let Some(ty) = numeric_type(op.opcode) {
        add(op.lhs, ty, false);
        if !(21..=28).contains(&op.opcode) {
            add(
                op.rhs,
                if matches!(op.opcode, 134 | 138 | 142) {
                    types::I32
                } else {
                    ty
                },
                false,
            );
        }
        add(
            op.dst,
            if (29..=74).contains(&op.opcode) {
                types::I32
            } else {
                ty
            },
            true,
        );
    } else if let Some(kind) = heap_kind(op.opcode) {
        add(op.lhs, types::I32, false);
        if matches!(op.opcode & 0xffff, 217..=231) {
            add(op.rhs, types::I32, false);
        }
        add(
            op.dst,
            if matches!(kind, 2 | 4) {
                types::I64
            } else {
                types::I32
            },
            !matches!(op.opcode & 0xffff, 209..=215 | 225..=231),
        );
    } else {
        match op.opcode {
            COPY32 | COPY_BOOL | COPY_CHAR | COPY64 => {
                let ty = if op.opcode == COPY64 {
                    types::I64
                } else {
                    types::I32
                };
                add(op.lhs, ty, false);
                add(op.dst, ty, true);
            }
            BOOL_EQ | BOOL_NE => {
                add(op.lhs, types::I32, false);
                add(op.rhs, types::I32, false);
                add(op.dst, types::I32, true);
            }
            I32_TO_I64 | U32_TO_I64 => {
                add(op.lhs, types::I32, false);
                add(op.dst, types::I64, true);
            }
            I64_TO_I32 => {
                add(op.lhs, types::I64, false);
                add(op.dst, types::I32, true);
            }
            F32_TO_I32 | F64_TO_I32 => {
                add(
                    op.lhs,
                    if op.opcode == F32_TO_I32 {
                        types::F32
                    } else {
                        types::F64
                    },
                    false,
                );
                add(op.dst, types::I32, true);
            }
            I32_TO_F32 | U32_TO_F32 => {
                add(op.lhs, types::I32, false);
                add(op.dst, types::F32, true);
            }
            I32_TO_F64 | U32_TO_F64 => {
                add(op.lhs, types::I32, false);
                add(op.dst, types::F64, true);
            }
            IMMEDIATE32 | IMMEDIATE64 => {
                add(
                    op.dst,
                    if op.opcode == IMMEDIATE64 {
                        types::I64
                    } else {
                        types::I32
                    },
                    true,
                );
            }
            COPIES => {
                for copy in copies.get(op.dst as usize..op.lhs as usize)? {
                    let ty = match copy.width {
                        4 => types::I32,
                        8 => types::I64,
                        _ => return None,
                    };
                    add(copy.src, ty, false);
                    add(copy.dst, ty, true);
                }
            }
            BRANCH => add(op.dst, types::I32, false),
            JUMP | NOP => {}
            _ => return None,
        }
    }
    Some(())
}

// Within one uninterrupted segment, a successful adjacent read proves the
// same checks and value for the next instruction. A write to the receiver
// or index would invalidate that proof, including a partial-width alias.
pub(super) fn reuse_read(
    code: &PreparedCode,
    previous: Option<&Operation>,
    op: Operation,
) -> Operation {
    let Some(prev) = previous else { return op };
    if prev.opcode != op.opcode || prev.lhs != op.lhs {
        return op;
    }
    let Some(kind) = heap_kind(op.opcode) else {
        return op;
    };
    let width = if matches!(kind, 2 | 4) { 8 } else { 4 };
    let overlaps = |offset: u32| prev.dst < offset + 4 && offset < prev.dst + width;
    if overlaps(op.lhs) {
        return op;
    }
    match op.opcode & 0xffff {
        ARRAY_LENGTH => {}
        201..=207
            if code
                .fields
                .get(prev.rhs as usize)
                .is_some_and(|field| Some(field) == code.fields.get(op.rhs as usize)) => {}
        217..=223 if prev.rhs == op.rhs && !overlaps(op.rhs) => {}
        _ => return op,
    }
    Operation {
        opcode: if width == 4 { COPY32 } else { COPY64 },
        dst: op.dst,
        lhs: prev.dst,
        rhs: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::prepared::tests::simple_code;
    #[test]
    fn read_reuse_requires_the_same_proof_and_intact_operands() {
        let code = simple_code(&[]);
        let load = Operation {
            opcode: ARRAY_LOAD + 7,
            dst: 8,
            lhs: 0,
            rhs: 4,
        };
        let next = Operation { dst: 12, ..load };
        assert_eq!(reuse_read(&code, Some(&load), next).opcode, COPY32);
        for previous in [
            Operation { dst: 1, ..load },
            Operation { dst: 7, ..load },
            Operation { rhs: 16, ..load },
            Operation {
                opcode: load.opcode | NON_NULL,
                ..load
            },
            Operation {
                opcode: ARRAY_STORE + 7,
                ..load
            },
        ] {
            assert_eq!(reuse_read(&code, Some(&previous), next).opcode, next.opcode);
        }
        let length = Operation {
            opcode: ARRAY_LENGTH,
            ..load
        };
        assert_eq!(reuse_read(&code, Some(&length), length).opcode, COPY32);
    }
}
