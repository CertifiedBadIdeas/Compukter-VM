/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Inline only complete, non-trapping scalar calls. Every guard precedes
//! the call, so fallback can always materialize a real frame normally.
use super::*;
use crate::execution::image::{ExecutionImage, ResolvedInstruction};

pub(super) struct Leaf {
    pub pc: usize,
    pub bytes: u32,
    pub cost: u32,
    pub args: Vec<ArgumentTransfer>,
    pub ops: Vec<Operation>,
    pub result: Copy,
}

impl Plan {
    /// Keep a nonempty prefix so fallback at the call cannot charge the
    /// already paid block again. One site per block bounds expansion.
    pub(super) fn extend_leaf(
        &mut self,
        image: &ExecutionImage,
        id: usize,
        first: usize,
        room: usize,
    ) -> Option<Leaf> {
        if self.has_heap {
            return None;
        }
        let pc = first + self.ops.len();
        let mut leaf = Leaf::read(image, id, pc)?;
        let consumed = self.ops.len() + 1 + leaf.attempts();
        let block = image.block(id)?;
        let suffix = Self::prefix(
            image.code(),
            block.code_start + pc + 1,
            (block.instruction_count - pc - 1).min(room.checked_sub(consumed)?),
        )?;
        if suffix.has_heap || !suffix.copies.is_empty() {
            return None;
        }
        leaf.pc = self.ops.len();
        for a in &leaf.args {
            self.required_bytes = self.required_bytes.max(a.src + u32::from(a.width));
        }
        self.required_bytes = self
            .required_bytes
            .max(leaf.result.dst + leaf.result.width)
            .max(suffix.required_bytes);
        // Keep one position for the call in the caller's PC and write maps.
        self.ops.push(Operation {
            opcode: NOP,
            ..Default::default()
        });
        self.ops.extend(suffix.ops);
        #[cfg(test)]
        {
            self.writes.push(vec![(leaf.result.dst, leaf.result.width)]);
            self.writes.extend(suffix.writes);
        }
        Some(leaf)
    }
}

impl Leaf {
    fn read(image: &ExecutionImage, id: usize, instruction: usize) -> Option<Self> {
        let ResolvedInstruction::PreparedCall {
            dst,
            target,
            transfers_start,
            transfers_count,
            resume_block: usize::MAX,
        } = *image.instruction(id, instruction)?
        else {
            return None;
        };
        let caller = image.function(image.block(id)?.function)?;
        let callee = image.function(target)?;
        if callee.static_owner.is_some()
            || !callee.handlers.is_empty()
            || callee.block_count != 1
            || !(1..=4).contains(&callee.result.kind)
            || transfers_count > 8
            || callee.frame_layout.byte_len > 64
        {
            return None;
        }
        let block = image.block(callee.first_block)?;
        let count = block.instruction_count.checked_sub(1)?;
        if !(1..=16).contains(&count) {
            return None;
        }
        let ResolvedInstruction::PreparedReturn { value, .. } =
            *image.instruction(callee.first_block, count)?
        else {
            return None;
        };
        let [source] = callee
            .frame_layout
            .values
            .get(value as usize)?
            .components
            .as_ref()
        else {
            return None;
        };
        let [destination] = caller
            .frame_layout
            .values
            .get(dst as usize)?
            .components
            .as_ref()
        else {
            return None;
        };
        if source.atom != destination.atom
            || caller.registers.get(dst as usize)?.kind != callee.result.kind
        {
            return None;
        }
        let result = Copy {
            src: source.offset,
            dst: destination.offset,
            width: source.atom.byte_size(),
        };
        let start = transfers_start as usize;
        let args = image
            .code()
            .arguments
            .get(start..start.checked_add(transfers_count as usize)?)?;
        let fits = |offset: u32, width: u32, limit: u32| {
            offset
                .checked_add(width)
                .is_some_and(|end| end <= limit && end <= i32::MAX as u32)
        };
        let bytes = callee.frame_layout.byte_len;
        if !fits(result.src, result.width, bytes)
            || !fits(result.dst, result.width, caller.frame_layout.byte_len)
            || args.iter().any(|a| {
                !matches!(a.kind, 1..=4)
                    || !matches!(a.width, 4 | 8)
                    || !fits(a.src, a.width.into(), caller.frame_layout.byte_len)
                    || !fits(a.dst, a.width.into(), bytes)
            })
        {
            return None;
        }
        let body = Plan::prefix(image.code(), block.code_start, count)?;
        if body.ops.len() != count
            || body.required_bytes > bytes
            || !body.ops.iter().all(|op| {
                matches!(op.opcode, COPY32 | COPY64 | IMMEDIATE32 | IMMEDIATE64 | NOP)
                    || (numeric_type(op.opcode).is_some()
                        && !matches!(op.opcode, 13 | 14 | 17 | 18 | 105 | 106 | 109 | 110))
            })
        {
            return None;
        }
        Some(Self {
            pc: 0,
            bytes: bytes.next_multiple_of(8),
            cost: block.fixed_cost,
            args: args.to_vec(),
            ops: body.ops,
            result,
        })
    }

    pub fn attempts(&self) -> usize {
        self.ops.len() + 1 // The call itself already occupies a caller PC.
    }

    pub fn emit(&self, b: &mut FunctionBuilder<'_>, emitter: &mut Emitter<'_>) {
        let caller = emitter.base;
        let frame = emitter.opaque;
        // A checkpoint includes free bytes. Reproduce the zeroed allocation,
        // remainder header and merged free-list header of push followed by pop.
        let header = load(b, frame, types::I64, 0);
        let remainder = b.ins().iadd_imm_s(header, -(i64::from(self.bytes) << 32));
        store(b, frame, self.bytes, remainder);
        let zero = b.ins().iconst(types::I64, 0);
        for offset in (0..self.bytes).step_by(8) {
            store(b, frame, offset, zero);
        }
        let ty = |width| if width == 4 { types::I32 } else { types::I64 };
        for a in &self.args {
            let v = load(b, caller, ty(u32::from(a.width)), a.src);
            store(b, frame, a.dst, v);
        }
        emitter.base = frame;
        for &op in &self.ops {
            assert!(!emitter.operation(b, op, 0, None));
        }
        emitter.base = caller;
        let v = load(b, frame, ty(self.result.width), self.result.src);
        store(b, caller, self.result.dst, v);
        store(b, frame, 0, header);
    }
}
