/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Pack independent scalar updates across variables, never across time.
use super::*;
use cranelift_frontend::Variable;

const UPDATE: usize = 3;

pub(super) struct Packed {
    opcode: u32,
    lanes: Vec<u32>,
    vectors: Vec<(Variable, Value)>,
    immediate_pc: usize,
    result: u32,
}

impl Packed {
    pub(super) fn start(
        cycle: &Cycle<'_>,
        b: &mut FunctionBuilder<'_>,
        emitter: &Emitter<'_>,
    ) -> Option<Self> {
        // Vector constants below have little-endian lanes. Restrict this
        // lowering to targets with native 128-bit floating-point vectors.
        if !cfg!(all(
            target_endian = "little",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )) {
            return None;
        }
        let cache = emitter.values.as_ref()?;
        let ops = &emitter.plan.ops;
        let body = &ops[cycle.body.start..cycle.body.end - 1];
        let opcode = body.get(1)?.opcode;
        let (ty, vector, imm, mov) = match opcode {
            3 | 7 | 11 => (types::F32, types::F32X4, IMMEDIATE32, 27),
            4 | 8 | 12 => (types::F64, types::F64X2, IMMEDIATE64, 28),
            _ => return None,
        };
        let constant = body[0].dst;
        let result = body[1].dst;
        if constant == result || !cache.promoted(constant, ty) || !cache.promoted(result, ty) {
            return None;
        }
        let mut lanes = Vec::new();
        // Each update must read its own accumulator, use the same two
        // scratch slots and copy back to that accumulator alone.
        for [k, op, store] in body.as_chunks::<UPDATE>().0 {
            if k.opcode != imm
                || k.dst != constant
                || op.opcode != opcode
                || op.rhs != constant
                || op.dst != result
                || store.opcode != mov
                || store.lhs != result
                || store.dst != op.lhs
            {
                break;
            }
            let x = op.lhs;
            if x == constant || x == result || lanes.contains(&x) || !cache.promoted(x, ty) {
                return None;
            }
            lanes.push(x);
        }
        if lanes.len() < 2 {
            return None;
        }
        let end = lanes.len() * UPDATE;
        // The scalar tail and loop condition cannot touch packed values.
        // Slot promotion already excludes partial overlaps.
        let test = cycle.test.map_or(&[][..], |t| &ops[t.start..t.end - 1]);
        for &op in body[end..].iter().chain(test) {
            let mut independent = true;
            access::visit(op, &[], |a| {
                independent &=
                    a.offset != constant && a.offset != result && !lanes.contains(&a.offset);
            })?;
            if !independent {
                return None;
            }
        }

        let mut vectors = Vec::new();
        let zero = b.func.dfg.constants.insert(vec![0u8; 16].into());
        let width = vector.lane_count() as usize;
        for (group, chunk) in lanes.chunks(width).enumerate() {
            let mut bytes = Vec::with_capacity(16);
            let mut initial = b.ins().vconst(vector, zero);
            for (i, &offset) in chunk.iter().enumerate() {
                let x = slots::read(b, emitter.base, Some(cache), ty, offset);
                initial = b.ins().insertlane(initial, x, i as u8);
                let k = body[(group * width + i) * UPDATE];
                bytes.extend_from_slice(&k.lhs.to_le_bytes());
                if ty == types::F64 {
                    bytes.extend_from_slice(&k.rhs.to_le_bytes());
                }
            }
            bytes.resize(16, 0);
            let handle = b.func.dfg.constants.insert(bytes.into());
            let variable = b.declare_var(vector);
            b.def_var(variable, initial);
            vectors.push((variable, b.ins().vconst(vector, handle)));
        }
        Some(Self {
            opcode,
            lanes,
            vectors,
            immediate_pc: cycle.body.start + end - UPDATE,
            result,
        })
    }

    pub(super) fn operations(&self) -> usize {
        self.lanes.len() * UPDATE
    }

    pub(super) fn step(&self, b: &mut FunctionBuilder<'_>) {
        for &(variable, k) in &self.vectors {
            let x = b.use_var(variable);
            let out = match self.opcode {
                3 | 4 => b.ins().fadd(x, k),
                7 | 8 => b.ins().fsub(x, k),
                11 | 12 => b.ins().fmul(x, k),
                _ => unreachable!(),
            };
            b.def_var(variable, out);
        }
    }

    pub(super) fn finish(&self, b: &mut FunctionBuilder<'_>, emitter: &mut Emitter<'_>) {
        // Materialize the final scratch values as well, even when dead to
        // Guest code. Suspended frames include every written byte.
        let pc = self.immediate_pc;
        assert!(!emitter.operation(b, emitter.plan.ops[pc], pc, None));
        let cache = emitter.values.as_ref();
        let mut offsets = self.lanes.iter().peekable();
        for &(variable, k) in &self.vectors {
            let v = b.use_var(variable);
            for i in 0..b.func.dfg.value_type(k).lane_count() {
                let Some(&offset) = offsets.next() else {
                    break;
                };
                let x = b.ins().extractlane(v, i as u8);
                slots::write(b, emitter.base, cache, offset, x);
                if offsets.peek().is_none() {
                    slots::write(b, emitter.base, cache, self.result, x);
                }
            }
        }
    }
}
