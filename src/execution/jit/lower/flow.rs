/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Sparse value numbering on verified 32-bit operations. Register names only
//! identify live bindings. Copies preserve identity, including across branches.
use super::*;
use std::collections::BTreeMap;
mod ranges;
use ranges::Range;

pub(super) type Id = usize;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Expr {
    Input(u32),
    Const(u32),
    Binary(u32, Id, Id),
    Select(Id, Id, Id),
    // The final operand is an SSA index for array loads and a field ID
    // for fields. An invalidated read still names its old scalar bits.
    Read(u32, Id, usize),
    Invalidated,
}

#[derive(Default, Clone)]
pub(super) struct Flow {
    pub slots: BTreeMap<u32, Id>,
    pub nodes: Vec<Expr>,
    facts: Vec<Range>,
    closed: bool,
}

impl Flow {
    fn intern(&mut self, expr: Expr) -> Id {
        if let Some(i) = self.nodes.iter().position(|&n| n == expr) {
            return i;
        }
        let range = match expr {
            Expr::Const(k) => Range::exact(k as i32),
            Expr::Binary(code, a, b) => self.facts[a].binary(code, self.facts[b]),
            Expr::Select(_, a, b) => self.facts[a].union(self.facts[b]),
            Expr::Read(ARRAY_LENGTH, ..) => Range::NON_NEGATIVE,
            _ => Range::ANY,
        };
        let id = self.nodes.len();
        self.nodes.push(expr);
        self.facts.push(range);
        id
    }

    pub(super) fn constant(&mut self, bits: u32) -> Id {
        self.intern(Expr::Const(bits))
    }

    pub(super) fn select(&mut self, cond: Id, yes: Id, no: Id) -> Id {
        if yes == no {
            return yes;
        }
        match self.range(cond).constant() {
            Some(0) => no,
            Some(1) => yes,
            _ => self.intern(Expr::Select(cond, yes, no)),
        }
    }

    pub fn args(call: &inline::Call) -> Option<Self> {
        let mut f = Self {
            closed: true,
            ..Self::default()
        };
        for arg in &call.args {
            if arg.width != 4 || !arg.dst.is_multiple_of(4) {
                return None;
            }
            let id = f.intern(Expr::Input(arg.src));
            f.slots.insert(arg.dst, id);
        }
        Some(f)
    }

    // Incoming maps share one expression arena. An absent binding means
    // the original frame input on that path. A phi retains identity only
    // when both paths agree. Otherwise keep just the enclosing interval.
    pub(super) fn join(&mut self, other: &BTreeMap<u32, Id>) -> Option<()> {
        let offsets: std::collections::BTreeSet<_> =
            self.slots.keys().chain(other.keys()).copied().collect();
        for offset in offsets {
            let a = self.operand(offset)?;
            let b = other
                .get(&offset)
                .copied()
                .unwrap_or_else(|| self.intern(Expr::Input(offset)));
            if a != b {
                let range = self.range(a).union(self.range(b));
                self.forget(offset);
                self.facts[self.slots[&offset]] = range;
            }
        }
        Some(())
    }

    pub(super) fn forget(&mut self, offset: u32) {
        // Distinct writes of unknown bits must not compare equal.
        let id = self.nodes.len();
        self.nodes.push(Expr::Invalidated);
        self.facts.push(Range::ANY);
        self.slots.insert(offset, id);
    }

    pub(super) fn operand(&mut self, offset: u32) -> Option<Id> {
        if let Some(&v) = self.slots.get(&offset) {
            return Some(v);
        }
        if self.closed || !offset.is_multiple_of(4) {
            return None;
        }
        let v = self.intern(Expr::Input(offset));
        self.slots.insert(offset, v);
        Some(v)
    }

    // Identity laws are exact for wrapping Guest Int operations. Inputs
    // have already executed, including their guards and observable costs.
    fn combine(&mut self, code: u32, a: Id, b: Id) -> Id {
        let (left, right) = (self.range(a).constant(), self.range(b).constant());
        let constant = match (code, left, right) {
            (1, Some(x), Some(y)) => Some(x.wrapping_add(y)),
            (5, Some(x), Some(y)) => Some(x.wrapping_sub(y)),
            (9, Some(x), Some(y)) => Some(x.wrapping_mul(y)),
            (9 | 121, Some(0), _) | (9 | 121, _, Some(0)) => Some(0),
            (5 | 129, _, _) if a == b => Some(0),
            (1 | 5 | 125 | 129, _, Some(0)) | (9, _, Some(1)) | (121, _, Some(-1)) => return a,
            (1 | 125 | 129, Some(0), _) | (9, Some(1), _) | (121, Some(-1), _) => return b,
            (121 | 125, _, _) if a == b => return a,
            _ => self.range(a).binary(code, self.range(b)).constant(),
        };
        match constant {
            Some(x) => self.intern(Expr::Const(x as u32)),
            None => self.intern(Expr::Binary(code, a, b)),
        }
    }

    pub fn step(&mut self, op: Operation) -> Option<Id> {
        if !op.dst.is_multiple_of(4) {
            return None;
        }
        let id = match op.opcode {
            COPY32 | 25 => self.operand(op.lhs)?,
            IMMEDIATE32 => self.intern(Expr::Const(op.lhs)),
            code if binary(code) => {
                let a = self.operand(op.lhs)?;
                let b = self.operand(op.rhs)?;
                self.combine(op.opcode, a, b)
            }
            code if reads::read_type(code) == Some(types::I32) => {
                let owner = self.operand(op.lhs)?;
                let key = if is_indexed(code) {
                    self.operand(op.rhs)?
                } else {
                    op.rhs as usize
                };
                self.intern(Expr::Read(code, owner, key))
            }
            _ => return None,
        };
        self.slots.insert(op.dst, id);
        Some(id)
    }

    pub fn range(&self, id: Id) -> Range {
        self.facts[id]
    }

    pub fn assume(&mut self, id: Id, yes: bool) {
        self.facts[id] = Range::exact(i32::from(yes));
        if let Expr::Binary(code, a, b) = self.nodes[id] {
            let (left, right) = self.facts[a].refine(code, self.facts[b], yes);
            self.facts[a] = left;
            self.facts[b] = right;
        }
    }

    // A successful store cannot resize an array or change the class of
    // an object. Different receiver registers may still name the same
    // object. Only disjoint slot kinds and proven index ranges are safe.
    // This reuses scalar bits only. Runtime span metadata is independent.
    fn invalidate(&mut self, store: Operation, layouts: &memo::Layouts) {
        let array = store.opcode > ARRAY_STORE;
        let written = self
            .slots
            .get(&store.rhs)
            .map_or(Range::ANY, |&i| self.range(i));
        for node in &mut self.nodes {
            let Expr::Read(code, _, key) = *node else {
                continue;
            };
            if code == ARRAY_LENGTH || is_indexed(code) != array {
                continue;
            }
            if !array && memo::disjoint(layouts, code, key as u32, store) {
                continue;
            }
            if array && self.facts[key].disjoint(written) {
                continue;
            }
            *node = Expr::Invalidated;
        }
    }

    // Only the final value of the counter matters. Its source can cross
    // copies and scratch registers as long as it is exactly input + 1.
    pub fn induction(&self, cond: u32) -> Option<(u32, Id)> {
        let Expr::Binary(37, next, bound) = self.nodes[*self.slots.get(&cond)?] else {
            return None;
        };
        let Expr::Binary(1, a, b) = self.nodes[next] else {
            return None;
        };
        let index = match (self.nodes[a], self.nodes[b]) {
            (Expr::Input(x), Expr::Const(1)) | (Expr::Const(1), Expr::Input(x)) => x,
            _ => return None,
        };
        (self.slots.get(&index) == Some(&next)).then_some((index, bound))
    }
}

pub(super) fn emit_binary(b: &mut FunctionBuilder<'_>, code: u32, a: Value, c: Value) -> Value {
    match code {
        1 => b.ins().iadd(a, c),
        5 => b.ins().isub(a, c),
        9 => b.ins().imul(a, c),
        121 => b.ins().band(a, c),
        125 => b.ins().bor(a, c),
        129 => b.ins().bxor(a, c),
        _ => {
            let flag = b.ins().icmp(integer_condition(code), a, c);
            b.ins().uextend(types::I32, flag)
        }
    }
}

fn binary(code: u32) -> bool {
    matches!(
        code,
        1 | 5 | 9 | 121 | 125 | 129 | 29 | 33 | 37 | 41 | 45 | 49 | 53 | 57 | 61 | 65 | 69 | 73
    )
}

pub(super) fn supported(code: u32) -> bool {
    matches!(code, COPY32 | 25 | IMMEDIATE32)
        || binary(code)
        || reads::read_type(code) == Some(types::I32)
}

pub(super) fn is_indexed(code: u32) -> bool {
    (ARRAY_LOAD + 1..ARRAY_STORE).contains(&(code & 0xffff))
}

mod reuse;
pub(super) use reuse::reuse_reads;

// The slow path populates an initially empty slot. In a graph that
// mutates the heap only speculate if the call can be reached again
// without crossing a direct store. This is a profitability heuristic.
// Indirect stores may change values, but never the checked layout.
pub(super) fn recurrent(plan: &Plan, pc: usize) -> bool {
    let Some(start) = plan.region.iter().find(|r| (r.start..r.end).contains(&pc)) else {
        return false;
    };
    if start.first_instruction != 0 {
        return false;
    }
    let mut pending = vec![start.id];
    let mut seen = Vec::new();
    while let Some(id) = pending.pop() {
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        let Some(block) = plan
            .region
            .iter()
            .find(|r| r.id == id && r.first_instruction == 0)
        else {
            continue;
        };
        if plan.ops[block.start..block.end]
            .iter()
            .any(|op| matches!(op.opcode, 209..=215 | 225..=231))
        {
            continue;
        }
        let op = plan.ops[block.end - 1];
        match op.opcode {
            JUMP => pending.push(op.dst as usize),
            BRANCH => pending.extend([op.lhs as usize, op.rhs as usize]),
            _ => continue,
        }
        if pending.contains(&start.id) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    fn op(opcode: u32, dst: u32, lhs: u32, rhs: u32) -> Operation {
        Operation {
            opcode,
            dst,
            lhs,
            rhs,
        }
    }

    fn optimized(blocks: Vec<Vec<Operation>>) -> Plan {
        let mut plan = Plan {
            has_heap: true,
            ..Plan::default()
        };
        for (id, ops) in blocks.into_iter().enumerate() {
            let start = plan.ops.len();
            plan.ops.extend(ops);
            plan.region.push(regions::RegionBlock {
                id,
                first_instruction: 0,
                start,
                end: plan.ops.len(),
                cost: 1,
            });
        }
        reuse_reads(&mut plan);
        plan
    }

    #[test]
    fn repeated_guards_and_reads_require_a_dominating_success() {
        let cast = op(CAST_NONNULL, 16, 0, 7);
        let get = op(ARRAY_LOAD + 1, 8, 0, 4);
        let plan = optimized(vec![
            vec![op(IS_TYPE, 12, 0, 7), op(BRANCH, 12, 1, 2)],
            vec![cast, get, op(BRANCH, 12, 3, 4)],
            vec![cast, op(JUMP, 4, 0, 0)],
            vec![op(ARRAY_LOAD + 1, 24, 16, 4), op(JUMP, 4, 0, 0)],
            vec![cast, get],
        ]);
        assert_eq!(plan.ops[2].opcode, COPY32);
        assert_eq!(plan.ops[5].opcode, CAST_NONNULL);
        assert_eq!(plan.ops[7].opcode, COPY32);
        assert_eq!(plan.ops[7].lhs, 8);
        assert_eq!(plan.ops[9].opcode, CAST_NONNULL);
        assert_eq!(plan.ops[10].opcode, ARRAY_LOAD + 1);
    }

    #[test]
    fn repeated_casts_keep_the_first_strict_check_and_new_operands() {
        let plan = optimized(vec![vec![
            op(CAST, 4, 0, 3),
            op(CAST_NONNULL, 8, 4, 3),
            op(CAST_NONNULL, 12, 0, 3),
            op(CAST_NONNULL, 16, 8, 7),
            op(IMMEDIATE32, 0, 0, 0),
            op(CAST_NONNULL, 4, 0, 3),
        ]]);
        assert_eq!(plan.ops[1].opcode, CAST_NONNULL);
        assert_eq!(plan.ops[2].opcode, COPY32);
        assert_eq!(plan.ops[3].opcode, CAST_NONNULL);
        assert_eq!(plan.ops[5].opcode, CAST_NONNULL);
    }

    #[test]
    fn only_a_proven_non_null_value_can_fold_a_null_test() {
        for (cast, folded) in [(CAST, false), (CAST_NONNULL, true)] {
            let plan = optimized(vec![vec![
                op(cast, 4, 0, 3),
                op(IMMEDIATE32, 8, 0, 0),
                op(29, 12, 4, 8),
                op(33, 16, 8, 0),
                op(IS_TYPE, 20, 4, 3),
            ]]);
            for pc in 2..=4 {
                assert_eq!(plan.ops[pc].opcode == IMMEDIATE32, folded);
                if folded {
                    assert_eq!(plan.ops[pc].lhs, u32::from(pc != 2));
                }
            }
        }
    }

    #[test]
    fn bounds_require_the_checked_receiver_and_index_on_every_entry() {
        let load = op(ARRAY_LOAD + 1, 8, 0, 4);
        let write = op(ARRAY_STORE + 1, 8, 0, 4);
        let plan = optimized(vec![
            vec![load, op(COPY32, 12, 4, 0), write, op(JUMP, 1, 0, 0)],
            vec![
                op(ARRAY_LOAD + 1, 16, 0, 12),
                op(1, 4, 4, 8),
                write,
                op(COPY32, 0, 24, 0),
                load,
                op(JUMP, 0, 0, 0),
            ],
        ]);
        assert_eq!(plan.checked_indices, [2, 4]);
        // Bounds survive stores, contents do not.
        assert_eq!(plan.ops[4].opcode, ARRAY_LOAD + 1);
        let join = optimized(vec![
            vec![op(BRANCH, 12, 1, 2)],
            vec![load, op(JUMP, 2, 0, 0)],
            vec![write],
        ]);
        assert!(join.checked_indices.is_empty());
    }

    #[test]
    fn a_signed_upper_bound_needs_a_separate_nonnegative_proof() {
        for (lower, upper, safe) in [(49, 37, true), (41, 37, false), (49, 41, false)] {
            let plan = optimized(vec![
                vec![
                    op(IMMEDIATE32, 8, 0, 0),
                    op(lower, 12, 4, 8),
                    op(BRANCH, 12, 1, 8),
                ],
                vec![
                    op(ARRAY_LENGTH, 16, 0, 0),
                    op(upper, 20, 4, 16),
                    op(BRANCH, 20, 2, 8),
                ],
                vec![op(ARRAY_LOAD + 1, 24, 0, 4), op(ARRAY_LOAD + 1, 28, 32, 4)],
            ]);
            assert_eq!(plan.checked_indices.contains(&6), safe);
            assert!(!plan.checked_indices.contains(&7));
        }
    }

    #[test]
    fn forwarding_does_not_cross_aliasing_fields_calls_or_narrow_array_stores() {
        let set = op(FIELD_SET + 1, 8, 0, 3);
        let get = op(FIELD_GET + 1, 12, 0, 3);
        for (effect, reuse) in [
            (op(COPY32, 4, 8, 0), true),
            (op(FIELD_SET + 1, 8, 4, 3), false),
            (op(IMMEDIATE32, 8, 7, 0), false),
            (op(NOP, 0, 0, 0), false),
        ] {
            let plan = optimized(vec![vec![set, effect, get]]);
            assert_eq!(plan.ops[2].opcode == COPY32, reuse);
        }
        let plan = optimized(vec![vec![
            op(ARRAY_STORE + 1, 8, 0, 4),
            op(ARRAY_LOAD + 1, 12, 0, 4),
        ]]);
        assert_eq!(plan.ops[1].opcode, ARRAY_LOAD + 1);
    }

    #[test]
    fn only_reuse_reads_with_a_live_source_and_disjoint_writes() {
        let get = op(ARRAY_LOAD + 1, 8, 0, 4);
        for (effect, reuse) in [
            (op(ARRAY_STORE + 1, 16, 20, 4), false), // a different reference may alias
            (op(ARRAY_STORE + 1, 16, 20, 12), true), // index one vs zero
            (op(ARRAY_STORE + 1, 16, 0, 24), false), // unknown index
            (op(IMMEDIATE32, 4, 2, 0), false),
            (op(COPY32, 0, 12, 0), false),
            (op(IMMEDIATE64, 4, 0, 0), false), // overlaps index and result
            (op(IMMEDIATE32, 10, 1, 0), false),
            (op(IMMEDIATE32, 8, 0, 0), false),
            (op(NOP, 0, 0, 0), false), // includes inline calls
            (op(FIELD_SET + 1, 16, 20, 0), true),
        ] {
            let ops = vec![
                op(IMMEDIATE32, 4, 0, 0),
                op(IMMEDIATE32, 12, 1, 0),
                get,
                effect,
                op(ARRAY_LOAD + 1, 28, 0, 4),
            ];
            let region = vec![regions::RegionBlock {
                id: 0,
                first_instruction: 0,
                start: 0,
                end: ops.len(),
                cost: 1,
            }];
            let mut plan = Plan {
                has_heap: true,
                ops,
                region,
                ..Plan::default()
            };
            reuse_reads(&mut plan);
            assert_eq!(plan.ops[4].opcode == COPY32, reuse);
            if reuse {
                assert_eq!(plan.ops[4].lhs, 8)
            }
        }
    }

    #[test]
    fn branch_facts_follow_copies_but_do_not_leak_across_edges_or_wrap() {
        let mut f = Flow::default();
        f.step(op(IMMEDIATE32, 4, 0, 0)).unwrap();
        let cond = f.step(op(37, 8, 0, 4)).unwrap();
        let mut opposite = f.clone();
        f.assume(cond, false);
        opposite.assume(cond, true);
        for (mut path, expected) in [(f, 1), (opposite, 0)] {
            path.step(op(COPY32, 12, 0, 0)).unwrap();
            let proof = path.step(op(49, 16, 12, 4)).unwrap();
            assert_eq!(path.range(proof).constant(), Some(expected));
        }
        let mut f = Flow::default();
        f.step(op(IMMEDIATE32, 0, i32::MAX as u32, 0)).unwrap();
        f.step(op(IMMEDIATE32, 4, 1, 0)).unwrap();
        let sum = f.step(op(1, 8, 0, 4)).unwrap();
        assert_eq!(f.range(sum), Range::exact(i32::MIN));
        assert_eq!(Range::NON_NEGATIVE.binary(1, Range::exact(1)), Range::ANY);
    }

    #[test]
    fn induction_proof_tracks_values_not_instruction_positions() {
        let mut f = Flow::default();
        for op in [
            op(IMMEDIATE32, 8, 20, 0),
            op(IMMEDIATE32, 4, 1, 0),
            op(COPY32, 12, 0, 0),
            op(1, 0, 4, 12),
            op(37, 16, 0, 8),
        ] {
            f.step(op).unwrap();
        }
        assert_eq!(f.induction(16), Some((0, f.slots[&8])));
        f.step(op(COPY32, 0, 12, 0)).unwrap();
        assert_eq!(f.induction(16), None);
    }

    #[test]
    fn neutral_integer_operations_and_cancellation_preserve_value_identity() {
        let mut f = Flow::default();
        let x = f.operand(0).unwrap();
        let zero = f.intern(Expr::Const(0));
        let one = f.intern(Expr::Const(1));
        let ones = f.intern(Expr::Const(u32::MAX));
        for (code, k) in [(1, zero), (125, zero), (129, zero), (9, one), (121, ones)] {
            assert_eq!(f.combine(code, k, x), x);
            assert_eq!(f.combine(code, x, k), x);
        }
        assert_eq!(f.combine(5, x, zero), x);
        assert_ne!(f.combine(5, zero, x), x);
        assert_eq!(f.combine(5, x, x), zero);
    }

    #[test]
    fn only_a_store_free_path_back_to_the_call_can_warm_the_slot() {
        let block = |id, start, end| regions::RegionBlock {
            id,
            first_instruction: 0,
            start,
            end,
            cost: 1,
        };
        let mut plan = Plan {
            region: vec![block(0, 0, 2), block(1, 2, 4), block(2, 4, 5)],
            ops: vec![
                op(NOP, 0, 0, 0),
                op(BRANCH, 0, 1, 2),
                op(ARRAY_STORE + 1, 8, 0, 4),
                op(JUMP, 0, 0, 0),
                op(JUMP, 3, 0, 0),
            ],
            ..Plan::default()
        };
        assert!(!recurrent(&plan, 0));
        plan.ops[4].dst = 0;
        assert!(recurrent(&plan, 0));
        plan.region[0].first_instruction = 1;
        assert!(!recurrent(&plan, 0));
    }
}
