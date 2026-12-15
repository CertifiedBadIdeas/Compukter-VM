/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Invocation-local typed SSA with exact frame materialization on every exit.
use super::*;
use cranelift_codegen::ir::Block;
use cranelift_frontend::Variable;
use std::collections::BTreeMap;

const MAX_CELLS: usize = 64;

// A cold benchmark-only control; no per-session setting or hot-path test.
#[cfg(feature = "guest-benchmark")]
static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

#[cfg(feature = "guest-benchmark")]
pub(in crate::execution) fn benchmark_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::Relaxed);
}

struct Cell {
    offset: u32,
    ty: Type,
    write: bool,
    uses: usize,
    computational: bool,
}

struct Slot {
    cell: Cell,
    variable: Variable,
}

pub(super) struct Cache {
    slots: Vec<Slot>,
    pub exit: Block,
}

// A native heap access sees the same SSA bindings as arithmetic. Only
// checked Rust helpers consume the backing frame directly.
#[derive(Clone, Copy)]
pub(super) struct Operands<'a> {
    pub base: Value,
    pub cache: Option<&'a Cache>,
}

impl Operands<'_> {
    pub fn read(self, b: &mut FunctionBuilder<'_>, ty: Type, offset: u32) -> Value {
        read(b, self.base, self.cache, ty, offset)
    }
    pub fn write(self, b: &mut FunctionBuilder<'_>, offset: u32, value: Value) {
        write(b, self.base, self.cache, offset, value)
    }

    pub fn spill_inputs(self, b: &mut FunctionBuilder<'_>, op: Operation) {
        let Some(cache) = self.cache else {
            return;
        };
        debug_assert!(heap_kind(op.opcode).is_some());
        access::visit(op, &[], |a| {
            if !a.write {
                if let Some(slot) = cache.get(a.offset, a.ty.bytes()).filter(|s| s.cell.write) {
                    let bits = b.use_var(slot.variable);
                    store(b, self.base, a.offset, bits);
                }
            }
        })
        .expect("verified heap operands");
    }

    // Only the success edge defines a new value. The trap edge must
    // materialize the pre-instruction destination, even if it aliases an input.
    pub fn reload_result(self, b: &mut FunctionBuilder<'_>, op: Operation) {
        let Some(cache) = self.cache else {
            return;
        };
        debug_assert!(heap_kind(op.opcode).is_some());
        access::visit(op, &[], |a| {
            if a.write {
                if let Some(slot) = cache.get(a.offset, a.ty.bytes()) {
                    let value = load(b, self.base, slot.cell.ty, a.offset);
                    b.def_var(slot.variable, value);
                }
            }
        })
        .expect("verified heap result");
    }
}

fn eligible(plan: &Plan) -> Vec<Cell> {
    if plan.region.is_empty()
        || ((plan.has_heap || !plan.calls.is_empty()) && !plan.promote_across_helpers())
    {
        return Vec::new();
    }
    let mut cells = BTreeMap::<(u32, u32), Cell>::new();
    let mut record = |access: access::Access, computational: bool| {
        let cell = cells
            .entry((access.offset, access.ty.bytes()))
            .or_insert(Cell {
                offset: access.offset,
                ty: access.ty,
                write: false,
                uses: 0,
                computational: false,
            });
        if access.ty.is_float() {
            cell.ty = access.ty;
        }
        cell.write |= access.write;
        cell.uses += 1;
        cell.computational |= computational;
    };
    for &op in &plan.ops {
        // Copy-only temporaries make every side exit carry more values without
        // removing arithmetic frame traffic. Keep them memory-backed.
        let computational = numeric_type(op.opcode).is_some()
            || heap_kind(op.opcode).is_some()
            || matches!(op.opcode, BRANCH | COPY_BOOL | COPY_CHAR);
        access::visit(op, &plan.copies, |a| record(a, computational))
            .expect("verified frame footprint");
    }
    // A call marker itself is a NOP. Include all argument and result
    // ranges, including alternative targets, when testing for overlaps.
    let mut transfer = |offset, width, write| {
        let ty = match width {
            4 => types::I32,
            8 => types::I64,
            _ => unreachable!("verified call transfer"),
        };
        record(access::Access { offset, ty, write }, true);
    };
    for call in plan.calls.iter().flat_map(inline::Call::targets) {
        for arg in &call.args {
            transfer(arg.src, u32::from(arg.width), false);
        }
        for result in call.returns.iter().filter_map(|(_, copy)| copy.as_ref()) {
            transfer(result.dst, result.width, true);
        }
    }
    let ranges: Vec<_> = cells.keys().copied().collect();
    let mut cells: Vec<_> = cells
        .into_iter()
        .filter_map(|((offset, width), cell)| {
            // Every partially overlapping access remains memory-backed. Exact-range
            // typed aliases share one variable and lossless bitcasts instead.
            (cell.computational
                && !ranges.iter().any(|&(other, size)| {
                    (other, size) != (offset, width)
                        && offset < other + size
                        && other < offset + width
                }))
            .then_some(cell)
        })
        .collect();
    cells.sort_by_key(|cell| (std::cmp::Reverse(cell.uses), cell.offset));
    cells.truncate(MAX_CELLS);
    cells
}

impl Cache {
    pub(super) fn new(plan: &Plan, b: &mut FunctionBuilder<'_>, base: Value) -> Option<Self> {
        #[cfg(feature = "guest-benchmark")]
        if !ENABLED.load(Ordering::Relaxed) {
            return None;
        }
        let cells = eligible(plan);
        if cells.is_empty() {
            return None;
        }
        let exit = b.create_block();
        b.append_block_param(exit, types::I64);
        let slots = cells
            .into_iter()
            .map(|cell| {
                let variable = b.declare_var(cell.ty);
                let value = load(b, base, cell.ty, cell.offset);
                b.def_var(variable, value);
                Slot { cell, variable }
            })
            .collect();
        Some(Self { slots, exit })
    }

    pub(super) fn promoted(&self, offset: u32, ty: Type) -> bool {
        self.get(offset, ty.bytes()).is_some()
    }

    fn get(&self, offset: u32, width: u32) -> Option<&Slot> {
        self.slots
            .iter()
            .find(|slot| slot.cell.offset == offset && slot.cell.ty.bytes() == width)
    }

    pub(super) fn finish(&self, b: &mut FunctionBuilder<'_>, base: Value) {
        b.switch_to_block(self.exit);
        let status = b.block_params(self.exit)[0];
        for slot in &self.slots {
            if slot.cell.write {
                let value = b.use_var(slot.variable);
                store(b, base, slot.cell.offset, value);
            }
        }
        b.ins().return_(&[status]);
    }
}

fn cast(b: &mut FunctionBuilder<'_>, value: Value, ty: Type) -> Value {
    if b.func.dfg.value_type(value) == ty {
        value
    } else {
        b.ins().bitcast(ty, MemFlagsData::new(), value)
    }
}

pub(super) fn read(
    b: &mut FunctionBuilder<'_>,
    base: Value,
    cache: Option<&Cache>,
    ty: Type,
    offset: u32,
) -> Value {
    if let Some(slot) = cache.and_then(|cache| cache.get(offset, ty.bytes())) {
        let value = b.use_var(slot.variable);
        cast(b, value, ty)
    } else {
        load(b, base, ty, offset)
    }
}

pub(super) fn write(
    b: &mut FunctionBuilder<'_>,
    base: Value,
    cache: Option<&Cache>,
    offset: u32,
    value: Value,
) {
    if let Some(slot) =
        cache.and_then(|cache| cache.get(offset, b.func.dfg.value_type(value).bytes()))
    {
        let value = cast(b, value, slot.cell.ty);
        b.def_var(slot.variable, value);
    } else {
        store(b, base, offset, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::prepared::tests::simple_code;

    fn op(opcode: u32, dst: u32, lhs: u32, rhs: u32) -> Operation {
        Operation {
            opcode,
            dst,
            lhs,
            rhs,
        }
    }

    #[test]
    fn heap_operands_are_eligible_only_for_exact_frame_ranges() {
        let ops = [
            op(CAST_NONNULL, 4, 0, 1),
            op(FIELD_GET + 1, 8, 4, 0),
            op(1, 8, 8, 12),
            op(FIELD_SET + 1, 8, 4, 0),
            op(IMMEDIATE64, 16, 1, 0),
            op(FIELD_GET + 1, 20, 4, 0),
            op(1, 20, 20, 8),
            op(JUMP, 0, 0, 0),
        ];
        let mut plan = Plan::prefix(&simple_code(&ops), 0, ops.len()).unwrap();
        assert!(eligible(&plan).is_empty());
        plan.region.push(regions::RegionBlock {
            id: 0,
            first_instruction: 0,
            start: 0,
            end: ops.len(),
            cost: 1,
        });
        let cells = eligible(&plan);
        let contains = |offset| cells.iter().any(|c| c.offset == offset);
        assert!(contains(4));
        assert!(contains(8));
        assert!(!contains(16));
        assert!(!contains(20));
        plan.ops.last_mut().unwrap().dst = 1;
        assert!(eligible(&plan).is_empty(), "acyclic helper region");
    }
}
