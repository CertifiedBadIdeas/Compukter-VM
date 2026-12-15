/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Same-function CFG plans and invocation-local deterministic accounting.
mod batch;
mod dispatch;
mod scalar;
mod shortcut;
use super::*;
use crate::execution::image::{ExecutionImage, ResolvedInstruction};
use cranelift_codegen::ir::Block;
use inline::SideExits;

#[derive(Clone, Default, PartialEq, Eq)]
struct Cost {
    attempts: i64,
    fixed: i64,
    blocks: i64,
}
impl Cost {
    fn add(&mut self, block: &RegionBlock) {
        self.attempts += (block.end - block.start) as i64;
        self.fixed += i64::from(block.cost);
        self.blocks += 1;
    }
}

const MAX_REGION_BLOCKS: usize = 16;

// A cold compilation choice, absent from the generated hot path.
#[cfg(feature = "guest-benchmark")]
static BLOCK_BUDGET: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

#[cfg(feature = "guest-benchmark")]
pub(in crate::execution) fn benchmark_block_budget(enabled: bool) {
    BLOCK_BUDGET.store(enabled, Ordering::Relaxed);
}

fn block_budget_enabled() -> bool {
    #[cfg(feature = "guest-benchmark")]
    {
        BLOCK_BUDGET.load(Ordering::Relaxed)
    }
    #[cfg(not(feature = "guest-benchmark"))]
    {
        true
    }
}

#[derive(Debug)]
pub(super) struct RegionBlock {
    pub(super) id: usize,
    pub(super) first_instruction: usize,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) cost: u32,
}

impl Plan {
    // Profitability only. Narrow array helpers never publish a full-width
    // span, so a group would keep trying the same cold guard on every lap.
    // Unknown layouts still need the same live span proof as all others.
    pub(super) fn note_packed_arrays(&mut self, image: &ExecutionImage, function: usize) {
        use crate::execution::layout::RuntimeTypeLayout;
        if !self.ops.iter().any(|op| matches!(op.opcode, 217 | 225)) {
            return;
        }
        let Some(f) = image.function(function) else {
            return;
        };
        for (reg, layout) in f.registers.iter().zip(&f.frame_layout.values) {
            let [component] = layout.components.as_ref() else {
                continue;
            };
            if matches!(reg.nominal.and_then(|key| image.type_layout(key)),
                Some(RuntimeTypeLayout::Array { element }) if element.bytes() < 4)
            {
                self.packed_arrays.push(component.offset);
            }
        }
    }

    #[cfg(any(test, feature = "guest-benchmark"))]
    pub(in super::super) fn region(image: &ExecutionImage, entry: usize) -> Option<Self> {
        Self::region_from(image, entry, 0)
    }

    pub(in super::super) fn region_from(
        image: &ExecutionImage,
        entry: usize,
        instruction: usize,
    ) -> Option<Self> {
        let mut plan = Self::select_region(image, entry, instruction)?;
        plan.note_layouts(image);
        Some(plan)
    }

    fn select_region(image: &ExecutionImage, entry: usize, instruction: usize) -> Option<Self> {
        let mut exits = Vec::new();
        let plan = Self::build_region(image, entry, instruction, SideExits::Discover(&mut exits))?;
        if exits.is_empty() {
            return Some(plan);
        }
        // A loop may already close around, but not through, a nested loop.
        // Retry at most once and publish only the winner to the JIT worker.
        let Some(alternative) =
            Self::build_region(image, entry, instruction, SideExits::Omit(&exits))
        else {
            return Some(plan);
        };
        if Self::cycle_coverage(&alternative.successors())
            > Self::cycle_coverage(&plan.successors())
        {
            return Some(alternative);
        }
        Some(plan)
    }

    // Every region block is reached from the entry. A block lies on a cycle
    // exactly when its non-empty transitive closure reaches itself.
    fn cycle_coverage(edges: &[Vec<Option<usize>>]) -> usize {
        const { assert!(MAX_REGION_BLOCKS <= u16::BITS as usize) };
        let mut reach = [0u16; MAX_REGION_BLOCKS];
        for (i, successors) in edges.iter().enumerate() {
            for j in successors.iter().flatten() {
                reach[i] |= 1 << j;
            }
        }
        for k in 0..edges.len() {
            for i in 0..edges.len() {
                if reach[i] & (1 << k) != 0 {
                    reach[i] |= reach[k];
                }
            }
        }
        (0..edges.len())
            .filter(|&i| reach[i] & (1 << i) != 0)
            .count()
    }

    // A promoted outer value stays live across every inlined target.
    // Count their blocks as well when estimating pressure at side exits.
    fn expanded_blocks(&self) -> usize {
        self.region.len()
            + self
                .calls
                .iter()
                .flat_map(inline::Call::targets)
                .map(|target| target.body.expanded_blocks())
                .sum::<usize>()
    }

    // Promotion needs a loop to amortize initial loads and exit stores.
    // A truncated graph may repeatedly pay both costs on each pass.
    pub(super) fn promote_across_helpers(&self) -> bool {
        self.expanded_blocks() < MAX_REGION_BLOCKS && Self::cycle_coverage(&self.successors()) != 0
    }

    fn build_region(
        image: &ExecutionImage,
        entry: usize,
        instruction: usize,
        mut exits: SideExits<'_>,
    ) -> Option<Self> {
        let function = image.block(entry)?.function;
        let mut result = Plan::default();
        let mut limits = inline::Expansion::default();
        let mut pending = vec![entry];
        let mut seen = Vec::new();
        while let Some(id) = pending.pop() {
            if seen.contains(&id) {
                continue;
            }
            // A continuation is entered only once. A backedge to this block
            // must compile and charge the full block, starting at PC zero.
            let first_instruction = if result.region.is_empty() {
                instruction
            } else {
                0
            };
            if first_instruction == 0 {
                seen.push(id);
            }
            if result.region.len() == MAX_REGION_BLOCKS
                || limits.blocks >= inline::MAX_EXPANDED_BLOCKS
                || limits.ops == inline::MAX_EXPANDED_OPS
                || result.ops.len() == MAX_OPS
            {
                break;
            }
            let block = image.block(id)?;
            if block.function != function {
                continue;
            }
            let mut prefix = match Self::prefix(
                image.code(),
                block.code_start + first_instruction,
                block
                    .instruction_count
                    .checked_sub(first_instruction)?
                    .min(MAX_OPS - result.ops.len())
                    .min(inline::MAX_EXPANDED_OPS - limits.ops),
            ) {
                Some(prefix) => prefix,
                // Only successors have an unpaid header for guards at PC zero.
                None if !result.region.is_empty()
                    && matches!(
                        image.instruction(id, 0),
                        Some(
                            ResolvedInstruction::PreparedCall {
                                resume_block: usize::MAX,
                                ..
                            } | ResolvedInstruction::PreparedDispatch { .. }
                                | ResolvedInstruction::CallVirtual { .. }
                                | ResolvedInstruction::CallInterface { .. }
                        )
                    ) =>
                {
                    Self::default()
                }
                None => continue,
            };
            if limits.copies + prefix.copies.len() > MAX_OPS {
                continue;
            }
            limits.copies += prefix.copies.len();
            limits.blocks += 1;
            limits.ops += prefix.ops.len();
            // The suffix can itself stop at another call in this block.
            // Charge each expansion and its new suffix exactly once.
            while let Some(mut call) = prefix.extend_call(
                image,
                id,
                first_instruction,
                result.ops.len(),
                &mut limits,
                &mut exits,
            ) {
                call.set_pc(call.pc + result.ops.len());
                result.calls.push(call);
            }

            if prefix.ops.is_empty() {
                // extend_call commits its expansion only on success.
                limits.blocks -= 1;
                continue;
            }
            for op in &mut prefix.ops {
                if op.opcode == COPIES {
                    op.dst += result.copies.len() as u32;
                    op.lhs += result.copies.len() as u32;
                }
            }
            let last = *prefix.ops.last()?;
            if last.opcode == JUMP {
                pending.push(last.dst as usize);
            }
            if last.opcode == BRANCH {
                let (yes, no) = (last.lhs as usize, last.rhs as usize);
                // The stack is LIFO. The Guest branch itself is unchanged.
                let swap = image
                    .code()
                    .jit
                    .get()
                    .is_some_and(|owner| owner.prefer_false(image, block.code_start, yes, no));
                pending.extend(if swap { [yes, no] } else { [no, yes] });
            }
            result.region.push(RegionBlock {
                id,
                first_instruction,
                start: result.ops.len(),
                end: result.ops.len() + prefix.ops.len(),
                cost: block.fixed_cost,
            });
            result.ops.extend(prefix.ops);
            result.copies.extend(prefix.copies);
            result.required_bytes = result.required_bytes.max(prefix.required_bytes);
            result.has_heap |= prefix.has_heap;
            #[cfg(test)]
            result.writes.extend(prefix.writes);
        }
        // Crossing a direct call removes two dispatcher transitions. Other
        // candidates still need a profitable connected control-flow graph.
        let connected = result.region.iter().any(|block| {
            let last = result.ops[block.end - 1];
            let targets = match last.opcode {
                JUMP => [last.dst, last.dst],
                BRANCH => [last.lhs, last.rhs],
                _ => return false,
            };
            targets.iter().any(|target| {
                result
                    .region
                    .iter()
                    .any(|b| b.first_instruction == 0 && b.id == *target as usize)
            })
        });
        result.note_packed_arrays(image, function);
        (result.region.first()?.id == entry
            && (!result.calls.is_empty() || (connected && result.worth_compiling())))
        .then_some(result)
    }
    pub(super) fn has_batch(&self) -> bool {
        self.region
            .iter()
            .any(|r| batch::Cycle::find(self, r).is_some() || batch::Graph::find(self, r).is_some())
    }

    pub(super) fn successors(&self) -> Vec<Vec<Option<usize>>> {
        let successors = |index: usize| {
            let last = self.ops[self.region[index].end - 1];
            let targets = match last.opcode {
                JUMP => vec![last.dst as usize],
                BRANCH => vec![last.lhs as usize, last.rhs as usize],
                _ => return vec![None],
            };
            targets
                .into_iter()
                .map(|target| {
                    self.region
                        .iter()
                        .position(|block| block.first_instruction == 0 && block.id == target)
                })
                .collect::<Vec<_>>()
        };
        (0..self.region.len()).map(successors).collect()
    }

    // Native region entry/accounting has a fixed cost. Avoid short acyclic
    // bridges before lifecycle operations: they add native invocations without
    // amortizing that cost. Cycles amortize across iterations; acyclic plans must
    // remove at least two dispatcher transitions on every path to an exit.
    fn worth_compiling(&self) -> bool {
        let edges = self.successors();
        if Self::cycle_coverage(&edges) != 0 {
            return true;
        }
        let mut distance = vec![usize::MAX; edges.len()];
        distance[0] = 0;
        let mut queue = std::collections::VecDeque::from([0]);
        while let Some(index) = queue.pop_front() {
            for &next in &edges[index] {
                match next {
                    None if distance[index] < 2 => return false,
                    Some(next) if distance[next] == usize::MAX => {
                        distance[next] = distance[index] + 1;
                        queue.push_back(next);
                    }
                    _ => {}
                }
            }
        }
        true
    }
}

/// Never persisted or cached: native code receives this stack borrow for one call.
/// Machine has paid the first block before constructing these counters.
#[repr(C)]
pub(in crate::execution) struct RunState {
    pub limit: u64,
    pub headroom: u64,
    pub remaining: u64,
    pub fixed: u64,
    pub blocks: u64,
    pub attempts: u64,
    pub block: u64,
    pub instruction: u64,
    #[cfg(test)]
    written: [u64; 2],
    #[cfg(test)]
    batched: u64,
    #[cfg(test)]
    deferred_nan: u64,
    #[cfg(test)]
    packed_stride: u64,
}
impl RunState {
    pub(in crate::execution) fn new(
        limit: u64,
        headroom: u64,
        remaining: u32,
        fixed: u64,
        blocks: u64,
    ) -> Self {
        Self {
            limit,
            headroom,
            remaining: remaining.into(),
            fixed,
            blocks,
            attempts: 0,
            block: 0,
            instruction: 0,
            #[cfg(test)]
            written: [0; 2],
            #[cfg(test)]
            batched: 0,
            #[cfg(test)]
            deferred_nan: 0,
            #[cfg(test)]
            packed_stride: 0,
        }
    }
}
pub(in crate::execution) struct RegionRun {
    pub state: RunState,
    pub exhausted: bool,
    pub failure: Option<InstructionFailure>,
}
// Compiler telemetry is consumed by JitState before the Machine dispatcher.
// Keep it outside RegionRun so prefix dispatch retains its original enum layout.
pub(in crate::execution) struct RegionExecution {
    pub run: RegionRun,
    pub native_attempts: u64,
    pub site: usize,
    needs_tail: bool,
}

impl RegionExecution {
    pub(in crate::execution) fn finish(
        mut self,
        frame: &mut PreparedFrame<'_>,
        heap: HeapAccess<'_>,
    ) -> RegionRun {
        if self.needs_tail {
            self.run.finish_tail(frame, heap);
        }
        self.run
    }
}

impl RegionRun {
    // Keep the rare short-budget continuation outside the native entry wrapper:
    // normal entry must not preserve frame/image/heap for an interpreter call.
    #[cold]
    #[inline(never)]
    fn finish_tail(&mut self, frame: &mut PreparedFrame<'_>, heap: HeapAccess<'_>) {
        let block = heap
            .image
            .block(self.state.block as usize)
            .expect("verified region exit");
        self.interpret_tail(
            heap.image.code(),
            frame,
            block.code_start,
            block.instruction_count,
            heap,
        );
    }

    // Native code has returned and materialized its frame. This block was
    // already paid; execute_run performs only its remaining instructions.
    fn interpret_tail(
        &mut self,
        code: &PreparedCode,
        frame: &mut PreparedFrame<'_>,
        code_start: usize,
        block_len: usize,
        heap: HeapAccess<'_>,
    ) {
        let run = crate::execution::prepared::execute_run(
            code,
            frame,
            code_start,
            self.state.instruction as usize,
            block_len,
            RunBudget {
                limit: self.state.limit - self.state.attempts,
                headroom: self.state.headroom - self.state.attempts,
            },
            |operation, frame| {
                crate::execution::machine::prepared_execution::execute_heap(
                    operation, frame, heap.image, heap.heap,
                )
            },
        );
        self.state.attempts += run.attempts;
        self.state.instruction = run.instruction as u64;
        match run.end {
            RunEnd::Boundary => {
                self.exhausted = self.state.attempts == self.state.limit
                    && self.state.instruction < block_len as u64;
            }
            RunEnd::Branch(target) => {
                self.state.block = target as u64;
                self.state.instruction = 0;
                self.exhausted = self.state.attempts == self.state.limit;
            }
            RunEnd::Failure(failure) => self.failure = Some(failure),
        }
    }
}

impl CompiledRun {
    #[cfg(test)]
    pub(in super::super) fn execute_region(
        &self,
        frame: &mut PreparedFrame<'_>,
        heap: HeapAccess<'_>,
        state: RunState,
    ) -> RegionExecution {
        self.execute_with_spare(frame, heap, state, None)
    }

    pub(in super::super) fn execute_with_spare(
        &self,
        frame: &mut PreparedFrame<'_>,
        heap: HeapAccess<'_>,
        mut state: RunState,
        spare: Option<PreparedFrame<'_>>,
    ) -> RegionExecution {
        assert!(self.region && frame.jit_bytes().len() >= self.required_bytes as usize);
        let (status, failure) = self.invoke(
            frame,
            Some(heap),
            (&mut state as *mut RunState).cast(),
            spare,
        );
        let reason = status >> 32;
        #[cfg(test)]
        for (pc, ranges) in self.writes.iter().enumerate() {
            if state.written[pc / 64] & (1 << (pc % 64)) != 0 {
                frame.jit_mark_writes(ranges);
            }
        }
        let failure = match reason {
            0 | 5 | 7 => None,
            2 => Some(InstructionFailure::Fault(VmFault::InvalidValueType)),
            3 => Some(InstructionFailure::Trap(GuestTrap::DivisionByZero)),
            4 => Some(failure.expect("checked callout failure")),
            6 => Some(InstructionFailure::Fault(VmFault::AccountingOverflow)),
            _ => unreachable!("private region status"),
        };
        RegionExecution {
            native_attempts: state.attempts,
            site: (status as u32 >> 16) as usize,
            needs_tail: reason == 7,
            run: RegionRun {
                state,
                exhausted: reason == 5,
                failure,
            },
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Exit {
    counts: [Value; 4], // attempted delta, remaining, fixed absolute, entered absolute
    block: usize,
    instruction: usize,
    publish: Block,
    site: usize,
}
impl Exit {
    pub(super) fn return_status(self, b: &mut FunctionBuilder<'_>, status: Value) {
        // The prefix detail occupies the low 16 bits at most (MAX_OPS).
        // A nonzero site selects immutable frame metadata for deoptimization.
        let status = if self.site == 0 {
            status
        } else {
            b.ins().bor_imm_s(status, (self.site as i64) << 16)
        };
        let block = b.ins().iconst(types::I64, self.block as i64);
        let instruction = b.ins().iconst(types::I64, self.instruction as i64);
        let [attempts, remaining, fixed, entered] = self.counts;
        let values = [
            status,
            attempts,
            remaining,
            fixed,
            entered,
            block,
            instruction,
        ];
        b.ins().jump(self.publish, &values.map(Into::into));
    }
    fn finish(self, b: &mut FunctionBuilder<'_>) {
        let status = b.ins().iconst(types::I64, 0);
        self.return_status(b, status);
    }
    fn charge_scalar(
        &mut self,
        b: &mut FunctionBuilder<'_>,
        total: Cost,
        safe_limit: Value,
        remaining: i64,
        block_budget: bool,
    ) {
        // Leave before the call if either quota would split the
        // callee. The ordinary executor can then suspend inside it.
        let extra = total.attempts;
        let needed = extra + if block_budget { remaining } else { 1 };
        let left = b.ins().isub(safe_limit, self.counts[0]);
        let short = b.ins().icmp_imm_s(IntCC::UnsignedLessThan, left, needed);
        self.check(b, short, 0);
        let cost = total.fixed;
        let short = b
            .ins()
            .icmp_imm_s(IntCC::UnsignedLessThan, self.counts[1], cost);
        self.check(b, short, 0);
        let overflow = b
            .ins()
            .icmp_imm_s(IntCC::UnsignedGreaterThan, self.counts[2], -1 - cost);
        self.check(b, overflow, 0);
        let overflow = b.ins().icmp_imm_s(
            IntCC::UnsignedGreaterThan,
            self.counts[3],
            -1 - total.blocks,
        );
        self.check(b, overflow, 0);
        self.counts[0] = b.ins().iadd_imm_s(self.counts[0], extra);
        self.counts[1] = b.ins().iadd_imm_s(self.counts[1], -cost);
        self.counts[2] = b.ins().iadd_imm_s(self.counts[2], cost);
        self.counts[3] = b.ins().iadd_imm_s(self.counts[3], total.blocks);
    }
    fn check(self, b: &mut FunctionBuilder<'_>, bad: Value, reason: u64) {
        guard(b, bad, reason, 0, Some(self));
    }
}

fn arguments(counts: [Value; 4]) -> [cranelift_codegen::ir::BlockArg; 4] {
    counts.map(Into::into)
}

fn edge(
    b: &mut FunctionBuilder<'_>,
    target: usize,
    exit: Exit,
    blocks: &[(usize, Block)],
    outside: &mut Vec<(Block, Exit)>,
) -> Block {
    if let Some((_, block)) = blocks.iter().find(|(id, _)| *id == target) {
        return *block;
    }
    let block = b.create_block();
    for _ in 0..4 {
        b.append_block_param(block, types::I64);
    }
    outside.push((
        block,
        Exit {
            block: target,
            instruction: 0,
            ..exit
        },
    ));
    block
}

pub(super) fn emit(b: &mut FunctionBuilder<'_>, emitter: &mut Emitter<'_>, state: Value) {
    // Status, four counters and the exact Guest block/instruction are published
    // once after every side exit, before the shared frame epilogue.
    let publish = b.create_block();
    for _ in 0..7 {
        b.append_block_param(publish, types::I64);
    }
    let limit = load(
        b,
        state,
        types::I64,
        std::mem::offset_of!(RunState, limit) as u32,
    );
    let headroom = load(
        b,
        state,
        types::I64,
        std::mem::offset_of!(RunState, headroom) as u32,
    );
    let safe_limit = b.ins().umin(limit, headroom);
    let initial = [
        std::mem::offset_of!(RunState, attempts),
        std::mem::offset_of!(RunState, remaining),
        std::mem::offset_of!(RunState, fixed),
        std::mem::offset_of!(RunState, blocks),
    ]
    .map(|offset| load(b, state, types::I64, offset as u32));
    let control = Control {
        state,
        publish,
        limit,
        headroom,
        safe_limit,
        block_budget: block_budget_enabled(),
    };
    emit_graph(b, emitter, control, initial, None);
    b.switch_to_block(publish);
    let values: [Value; 7] = std::array::from_fn(|i| b.block_params(publish)[i]);
    for (offset, value) in [
        std::mem::offset_of!(RunState, attempts),
        std::mem::offset_of!(RunState, remaining),
        std::mem::offset_of!(RunState, fixed),
        std::mem::offset_of!(RunState, blocks),
        std::mem::offset_of!(RunState, block),
        std::mem::offset_of!(RunState, instruction),
    ]
    .into_iter()
    .zip(&values[1..])
    {
        store(b, state, offset as u32, *value);
    }
    if let Some(cache) = &emitter.values {
        b.ins().jump(cache.exit, &[values[0].into()]);
    } else {
        b.ins().return_(&[values[0]]);
    }
}

#[derive(Clone, Copy)]
struct Control {
    state: Value,
    publish: Block,
    limit: Value,
    headroom: Value,
    safe_limit: Value,
    block_budget: bool,
}

struct Continuation<'a> {
    call: &'a inline::Call,
    caller: slots::Operands<'a>,
    header: Value,
    resume: Block,
}

fn guard_receiver(
    b: &mut FunctionBuilder<'_>,
    emitter: &mut Emitter<'_>,
    exit: Exit,
    src: u32,
    expected: u32,
) {
    let guard_function = emitter
        .module
        .declare_func_in_func(emitter.helpers[&RECEIVER_GUARD], b.func);
    let receiver = emitter.operands().read(b, types::I32, src);
    let proof = reads::TypeGuard::probe(b, emitter.opaque, emitter.next_slot, receiver, None);
    let expected = b.ins().iconst(types::I32, i64::from(expected));
    let zero = b.ins().iconst(types::I32, 0);
    let check = b.ins().call(
        guard_function,
        &[emitter.opaque, receiver, expected, zero, zero, zero],
    );
    let miss = b.inst_results(check)[0];
    exit.check(b, miss, 0);
    if let Some(proof) = proof {
        proof.accept(b, emitter.opaque);
    }
}

fn emit_call(
    b: &mut FunctionBuilder<'_>,
    emitter: &mut Emitter<'_>,
    control: Control,
    exit: &mut Exit,
    call: &inline::Call,
    remaining: usize,
) {
    let caller = slots::Operands {
        base: emitter.base,
        cache: emitter.values.as_ref(),
    };
    for arg in &call.args {
        if matches!(arg.kind, 5 | 6) {
            let bits = caller.read(b, types::I32, arg.src);
            let max = if arg.kind == 5 { 1 } else { 65535 };
            let invalid = b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, bits, max);
            let mut failed = *exit;
            failed.counts[0] = b.ins().iadd_imm_s(failed.counts[0], 1);
            failed.check(b, invalid, 2);
        }
    }
    if exit.site == 0 && exit.instruction != 0 {
        if let Some(chain) = scalar::Chain::find(call) {
            chain.emit(b, emitter, exit, control, remaining);
            return;
        }
    }
    let fast = exit.site == 0 && call.fast();
    if fast {
        let mut total = Cost::default();
        total.add(&call.body.region[0]);
        exit.charge_scalar(
            b,
            total,
            control.safe_limit,
            remaining as i64,
            control.block_budget,
        );
    }
    let shortcut = if !fast
        && control.block_budget
        && shortcut::eligible(call)
        && (read_only(emitter.helpers) || flow::recurrent(emitter.plan, call.pc))
    {
        let probe = b.create_block();
        let fallback = b.create_block();
        b.ins().jump(probe, &[]);
        b.switch_to_block(fallback);
        Some((probe, fallback, exit.counts))
    } else {
        None
    };
    let (base, header) = call.enter(b, caller, emitter.spare);
    let mut child = Emitter {
        base,
        opaque: emitter.opaque,
        spare: emitter.spare,
        window: call.frame.base + 1,
        plan: &call.body,
        memo: emitter.memo,
        assignments: emitter.assignments,
        span_sites: Vec::new(),
        payloads: Default::default(),
        next_slot: emitter.next_slot,
        module: emitter.module,
        helpers: emitter.helpers,
        values: None,
    };
    if fast {
        for &op in &call.body.ops {
            assert!(!child.operation(b, op, 0, None));
        }
        inline::leave(b, base, caller, header, call.returns[0].1.as_ref());
    } else {
        // Charge the call before entering the callee. A failed quota check
        // there must leave a live frame just like a suspended ordinary call.
        exit.counts[0] = b.ins().iadd_imm_s(exit.counts[0], 1);
        let resume = b.create_block();
        for _ in 0..4 {
            b.append_block_param(resume, types::I64);
        }
        emit_graph(
            b,
            &mut child,
            control,
            exit.counts,
            Some(Continuation {
                call,
                caller,
                header,
                resume,
            }),
        );
        if let Some((probe, fallback, counts)) = shortcut {
            b.switch_to_block(probe);
            let path = shortcut::Path {
                call,
                caller,
                control,
                counts,
                fallback,
                resume,
            };
            if path.emit(b, &child).is_none() {
                b.ins().jump(fallback, &[]);
            }
        }
        b.switch_to_block(resume);
        exit.counts = std::array::from_fn(|i| b.block_params(resume)[i]);
    }
    if fast {
        exit.counts[0] = b.ins().iadd_imm_s(exit.counts[0], 1);
    }
}

#[cfg(test)]
fn mark_write(b: &mut FunctionBuilder<'_>, state: Value, pc: usize) {
    let offset = (std::mem::offset_of!(RunState, written) + (pc / 64) * 8) as u32;
    let value = load(b, state, types::I64, offset);
    let value = b.ins().bor_imm_s(value, (1_u64 << (pc % 64)) as i64);
    store(b, state, offset, value);
}

fn emit_graph(
    b: &mut FunctionBuilder<'_>,
    emitter: &mut Emitter<'_>,
    control: Control,
    initial: [Value; 4],
    continuation: Option<Continuation<'_>>,
) {
    let Control {
        state,
        publish,
        limit,
        headroom,
        safe_limit,
        block_budget,
    } = control;
    #[cfg(not(test))]
    let _ = state;
    let plan = emitter.plan;
    let site = continuation.as_ref().map_or(0, |c| c.call.site);
    let blocks: Vec<_> = plan
        .region
        .iter()
        .map(|region| {
            let block = b.create_block();
            for _ in 0..4 {
                b.append_block_param(block, types::I64);
            }
            (region.id, block)
        })
        .collect();
    let targets = &blocks[usize::from(plan.region[0].first_instruction != 0)..];
    let mut outside = Vec::new();
    let bodies: Vec<_> = plan
        .region
        .iter()
        .map(|_| {
            let block = b.create_block();
            for _ in 0..4 {
                b.append_block_param(block, types::I64);
            }
            block
        })
        .collect();
    // Machine has already paid this entry block. Backedges use its normal
    // header, so every later entry still checks and pays the original cost.
    b.ins().jump(
        if site == 0 { bodies[0] } else { blocks[0].1 },
        &arguments(initial),
    );
    for ((region, &(_, block)), &body) in plan.region.iter().zip(&blocks).zip(&bodies) {
        b.switch_to_block(block);
        let mut exit = Exit {
            counts: std::array::from_fn(|i| b.block_params(block)[i]),
            block: region.id,
            instruction: 0,
            publish,
            site,
        };
        if block_budget {
            if let Some(cycle) = batch::Cycle::find(plan, region) {
                cycle.emit(b, emitter, control, &mut exit, targets, &mut outside);
            } else if let Some(graph) = batch::Graph::find(plan, region) {
                graph.emit(b, emitter, control, &mut exit, targets, &mut outside);
            }
        }
        let stopped = b
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, exit.counts[0], limit);
        exit.check(b, stopped, 5);
        // PC zero denotes an unpaid block. Check short callees and call-first
        // successors before payment so fallback can safely re-enter them.
        let first = plan
            .calls
            .iter()
            .find(|call| call.pc == region.start && region.first_instruction == 0);
        let call_first = first.is_some();
        // A miss must resume before payment, including at a child entry.
        let first_choice = first.and_then(|call| {
            debug_assert!(site != 0 || region.start != 0);
            dispatch::guard(b, emitter, exit, call)
        });
        let entry_chain = first
            .filter(|call| {
                site == 0 && region.start != 0 && block_budget && call.alternatives.is_empty()
            })
            .and_then(scalar::Chain::find);
        let mut start = region.start;
        if let Some(mut chain) = entry_chain {
            chain.include_entry(region);
            chain.emit(b, emitter, &mut exit, control, region.end - start);
            start += 1;
        } else {
            if (site != 0 || call_first) && block_budget {
                let left = b.ins().isub(safe_limit, exit.counts[0]);
                let short = b.ins().icmp_imm_s(
                    IntCC::UnsignedLessThan,
                    left,
                    (region.end - region.start) as i64,
                );
                exit.check(b, short, 0);
            }
            let insufficient =
                b.ins()
                    .icmp_imm_s(IntCC::UnsignedLessThan, exit.counts[1], region.cost as i64);
            exit.check(b, insufficient, 5);
            let overflow = b.ins().icmp_imm_s(
                IntCC::UnsignedGreaterThan,
                exit.counts[2],
                (u64::MAX - region.cost as u64) as i64,
            );
            exit.check(b, overflow, 6);
            let overflow = b.ins().icmp_imm_s(IntCC::Equal, exit.counts[3], -1);
            exit.check(b, overflow, 6);
            exit.counts[1] = b.ins().iadd_imm_s(exit.counts[1], -(region.cost as i64));
            exit.counts[2] = b.ins().iadd_imm_s(exit.counts[2], region.cost as i64);
            exit.counts[3] = b.ins().iadd_imm_s(exit.counts[3], 1);
        }
        b.ins().jump(body, &arguments(exit.counts));
        b.switch_to_block(body);
        exit.counts = std::array::from_fn(|i| b.block_params(body)[i]);
        exit.instruction = region.first_instruction;
        if block_budget && site == 0 && !call_first {
            // attempts never exceeds either bound: entry starts at zero and
            // each preceding block proved its complete segment fits.
            let left = b.ins().isub(safe_limit, exit.counts[0]);
            let length = (region.end - region.start) as i64;
            let short = b.ins().icmp_imm_s(IntCC::UnsignedLessThan, left, length);
            exit.check(b, short, 7);
        }
        let mut terminated = false;
        for pc in start..region.end {
            exit.instruction = region.first_instruction + pc - region.start;
            if !block_budget {
                let stopped =
                    b.ins()
                        .icmp(IntCC::UnsignedGreaterThanOrEqual, exit.counts[0], limit);
                exit.check(b, stopped, 5);
                let overflow =
                    b.ins()
                        .icmp(IntCC::UnsignedGreaterThanOrEqual, exit.counts[0], headroom);
                exit.check(b, overflow, 6);
            }
            let call = plan.calls.iter().find(|call| call.pc == pc);
            if let Some(call) = call {
                let choice = if exit.instruction == 0 {
                    first_choice
                } else {
                    dispatch::guard(b, emitter, exit, call)
                };
                if let Some(choice) = choice {
                    dispatch::split(
                        b,
                        &mut exit,
                        choice,
                        1 + call.alternatives.len(),
                        |b, arm, i| {
                            let target = if i == 0 {
                                call
                            } else {
                                &call.alternatives[i - 1]
                            };
                            emit_call(b, emitter, control, arm, target, region.end - pc);
                        },
                    );
                } else {
                    emit_call(b, emitter, control, &mut exit, call, region.end - pc);
                }
            } else {
                exit.counts[0] = b.ins().iadd_imm_s(exit.counts[0], 1);
            }
            if let Some(c) = &continuation {
                if let Some((_, result)) = c.call.returns.iter().find(|(index, _)| *index == pc) {
                    inline::leave(b, emitter.base, c.caller, c.header, result.as_ref());
                    b.ins().jump(c.resume, &arguments(exit.counts));
                    terminated = true;
                    break;
                }
            }
            let op = plan.ops[pc];
            if matches!(op.opcode, JUMP | BRANCH) {
                if op.opcode == JUMP {
                    let target = edge(b, op.dst as usize, exit, targets, &mut outside);
                    b.ins().jump(target, &arguments(exit.counts));
                } else {
                    let condition =
                        slots::read(b, emitter.base, emitter.values.as_ref(), types::I32, op.dst);
                    let bad = b.ins().icmp_imm_s(IntCC::UnsignedGreaterThan, condition, 1);
                    guard(b, bad, 2, pc, Some(exit));
                    let yes = edge(b, op.lhs as usize, exit, targets, &mut outside);
                    let no = edge(b, op.rhs as usize, exit, targets, &mut outside);
                    b.ins().brif(
                        condition,
                        yes,
                        &arguments(exit.counts),
                        no,
                        &arguments(exit.counts),
                    );
                }
                terminated = true;
                break;
            }
            assert!(!emitter.operation(b, op, pc, Some(exit)));
            #[cfg(test)]
            if site == 0 {
                mark_write(b, state, pc);
            }
            // A variable-length call invalidates the segment budget proof.
            // Resume after the call if the remaining suffix no longer fits.
            if block_budget
                && call.is_some_and(|c| site != 0 || !c.alternatives.is_empty() || !c.fast())
                && pc + 1 < region.end
            {
                let left = b.ins().isub(safe_limit, exit.counts[0]);
                let short =
                    b.ins()
                        .icmp_imm_s(IntCC::UnsignedLessThan, left, (region.end - pc - 1) as i64);
                exit.instruction += 1;
                exit.check(b, short, 0);
            }
        }
        if !terminated {
            exit.instruction = region.first_instruction + region.end - region.start;
            exit.finish(b);
        }
    }
    for (block, mut exit) in outside {
        b.switch_to_block(block);
        exit.counts = std::array::from_fn(|i| b.block_params(block)[i]);
        exit.finish(b);
    }
}

#[cfg(test)]
mod tests {
    mod layouts;
    mod reference_stores;
    mod stores;
    use super::*;
    use crate::execution::{
        fixtures, frame::FrameReservation, heap::Heap, prepared::tests::backed_arena,
    };

    #[test]
    fn conditional_callee_admits_pure_diamonds_but_not_trapping_alternatives() {
        for early in [false, true] {
            for divide in [true, false] {
                let image = ExecutionImage::admit(
                    fixtures::jit_conditional_callee(7, early, divide),
                    fixtures::profile(),
                )
                .unwrap();
                let plan = Plan::region(&image, 1).unwrap();
                assert_eq!(scalar::Chain::find(&plan.calls[0]).is_some(), !divide);
            }
        }
    }

    fn linear(code: &PreparedCode, len: usize) -> CompiledRun {
        let mut plan = Plan::prefix(code, 0, len).unwrap();
        assert_eq!(plan.ops.len(), len);
        plan.region.push(RegionBlock {
            id: 0,
            first_instruction: 0,
            start: 0,
            end: len,
            cost: 1,
        });
        compile(plan, Reservation::acquire().unwrap()).unwrap()
    }

    #[test]
    fn guarded_array_reads_recheck_bounds_and_non_null_elements_on_hits() {
        use crate::execution::{
            heap::AllocationRequest, layout::RuntimeTypeLayout, prepared::tests::simple_code,
        };
        let primitives = fixtures::primitive_array_roundtrip_cases();
        for (artifact, kind, width) in [
            (primitives[0].0.clone(), 1, 4),
            (primitives[1].0.clone(), 2, 8),
            (fixtures::reference_array_roundtrip_artifact(), 7, 4),
        ] {
            let image = ExecutionImage::admit(artifact, fixtures::profile()).unwrap();
            let array_type = (0..image.type_count())
                .find(|&id| {
                    matches!(
                        image.type_layout(image.type_key(id).unwrap()),
                        Some(RuntimeTypeLayout::Array { .. })
                    )
                })
                .unwrap();
            let mut heap = Heap::new(&image.storage_plan()).unwrap();
            let reservation = heap
                .reserve(AllocationRequest {
                    block_bytes: 64,
                    type_id: array_type as u32,
                })
                .unwrap()
                .unwrap();
            let array = heap.commit(reservation).unwrap();
            heap.write_payload(array, 0, &3_i32.to_le_bytes()).unwrap();
            let mut values = [0u64; 3];
            for index in 0..2 {
                let v = if kind == 7 {
                    let r = heap
                        .reserve(AllocationRequest {
                            block_bytes: 64,
                            type_id: 2,
                        })
                        .unwrap()
                        .unwrap();
                    u64::from(heap.commit(r).unwrap().to_bits())
                } else {
                    0x1122_3344_5500_0000u64 + index as u64
                };
                heap.write_payload(array, 8 + index * width, &v.to_le_bytes()[..width as usize])
                    .unwrap();
                values[index as usize] = v;
            }
            let opcode = if kind == 7 {
                (ARRAY_LOAD + 7) | NON_NULL
            } else {
                ARRAY_LOAD + kind
            };
            let ops = [
                Operation {
                    opcode: ARRAY_LENGTH,
                    dst: 12,
                    lhs: 0,
                    rhs: 0,
                },
                Operation {
                    opcode,
                    dst: 16,
                    lhs: 0,
                    rhs: 4,
                },
                Operation {
                    opcode: 1,
                    dst: 4,
                    lhs: 4,
                    rhs: 8,
                },
                Operation {
                    opcode: JUMP,
                    dst: 0,
                    lhs: 0,
                    rhs: 0,
                },
            ];
            let compiled = linear(&simple_code(&ops), ops.len());
            for step in [1i32, -1] {
                let mut arena = backed_arena(32);
                let mut frame = arena
                    .prepared_frame(FrameReservation {
                        base: 0,
                        byte_len: 32,
                    })
                    .unwrap();
                frame.jit_bytes().fill(0);
                frame.write(0, array.to_bits().to_le_bytes()).unwrap();
                frame
                    .write(4, if step < 0 { 1_i32 } else { 0 }.to_le_bytes())
                    .unwrap();
                frame.write(8, step.to_le_bytes()).unwrap();
                super::super::HEAP_CALLS.set(0);
                let result = compiled.execute_region(
                    &mut frame,
                    HeapAccess {
                        image: &image,
                        heap: &mut heap,
                    },
                    RunState::new(100, 100, 1000, 0, 0),
                );
                assert!(result.run.failure.is_some());
                assert_eq!(result.run.state.instruction, 1);
                let stopped: i32 = if step < 0 {
                    -1
                } else if kind == 7 {
                    2
                } else {
                    3
                };
                assert_eq!(frame.read::<4>(4).unwrap(), stopped.to_le_bytes());
                assert_eq!(frame.read::<4>(12).unwrap(), 3_i32.to_le_bytes());
                let expected = values[(stopped - step) as usize].to_le_bytes();
                assert_eq!(
                    &frame.jit_bytes()[16..16 + width as usize],
                    &expected[..width as usize]
                );
                // First length and load, then the fault. The second successful
                // iteration must bypass both helpers. Each invocation starts cold.
                if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
                    assert_eq!(super::super::HEAP_CALLS.get(), 3);
                }
            }
        }
    }

    #[test]
    fn guarded_field_follows_receiver_and_never_reuses_previous_heap() {
        use crate::execution::{heap::AllocationRequest, prepared::tests::simple_code};
        let image = ExecutionImage::admit(
            fixtures::primitive_field_roundtrip_cases().remove(0),
            fixtures::profile(),
        )
        .unwrap();
        let field = &image.code().fields[0];
        let ops = [
            Operation {
                opcode: FIELD_GET + 1,
                dst: 8,
                lhs: 0,
                rhs: 0,
            },
            Operation {
                opcode: COPY32,
                dst: 0,
                lhs: 4,
                rhs: 0,
            },
            Operation {
                opcode: JUMP,
                dst: 0,
                lhs: 0,
                rhs: 0,
            },
        ];
        let compiled = linear(&simple_code(&ops), ops.len());
        // A -> B -> B in each invocation. The same managed offsets must
        // resolve to the current allocation even across heap replacement.
        for value in [19_i32, -53] {
            let mut heap = Heap::new(&image.storage_plan()).unwrap();
            let mut arena = backed_arena(32);
            let mut frame = arena
                .prepared_frame(FrameReservation {
                    base: 0,
                    byte_len: 32,
                })
                .unwrap();
            frame.jit_bytes().fill(0);
            for (dst, number) in [(0, 1), (4, value)] {
                let reservation = heap
                    .reserve(AllocationRequest {
                        block_bytes: 64,
                        type_id: image.type_id(field.owner).unwrap(),
                    })
                    .unwrap()
                    .unwrap();
                let object = heap.commit(reservation).unwrap();
                heap.write_payload(object, field.offset.unwrap(), &number.to_le_bytes())
                    .unwrap();
                frame.write(dst, object.to_bits().to_le_bytes()).unwrap();
            }
            super::super::HEAP_CALLS.set(0);
            let result = compiled.execute_region(
                &mut frame,
                HeapAccess {
                    image: &image,
                    heap: &mut heap,
                },
                RunState::new(9, 9, 1000, 0, 0),
            );
            assert!(result.run.failure.is_none());
            assert_eq!(frame.read::<4>(8).unwrap(), value.to_le_bytes());
            if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
                assert_eq!(super::super::HEAP_CALLS.get(), 2);
            }
        }
    }

    #[test]
    fn memo_requires_non_null_identity_and_respects_stores() {
        use crate::execution::{heap::AllocationRequest, prepared::tests::simple_code};
        let image = ExecutionImage::admit(
            fixtures::primitive_field_roundtrip_cases().remove(0),
            fixtures::profile(),
        )
        .unwrap();
        let field = &image.code().fields[0];
        let ty = image.type_id(field.owner).unwrap();
        let cast = Operation {
            opcode: CAST,
            dst: 8,
            lhs: 0,
            rhs: ty,
        };
        let strict = Operation {
            opcode: CAST_NONNULL,
            ..cast
        };
        let get = Operation {
            opcode: FIELD_GET + 1,
            dst: 12,
            lhs: 8,
            rhs: 0,
        };
        let set = Operation {
            opcode: FIELD_SET + 1,
            dst: 4,
            lhs: 8,
            rhs: 0,
        };
        for (write, repeats) in [(false, true), (true, true), (false, false)] {
            let mut ops = vec![
                cast,
                strict,
                get,
                if write { set } else { strict },
                Operation { dst: 16, ..get },
            ];
            if repeats {
                ops.push(Operation {
                    opcode: JUMP,
                    dst: 0,
                    lhs: 0,
                    rhs: 0,
                });
            }
            let compiled = linear(&simple_code(&ops), ops.len());
            for value in [19_i32, -53, 0] {
                let mut heap = Heap::new(&image.storage_plan()).unwrap();
                let mut arena = backed_arena(32);
                let mut frame = arena
                    .prepared_frame(FrameReservation {
                        base: 0,
                        byte_len: 32,
                    })
                    .unwrap();
                frame.jit_bytes().fill(0);
                if value != 0 {
                    let reserved = heap
                        .reserve(AllocationRequest {
                            block_bytes: 64,
                            type_id: ty,
                        })
                        .unwrap()
                        .unwrap();
                    let object = heap.commit(reserved).unwrap();
                    heap.write_payload(object, field.offset.unwrap(), &value.to_le_bytes())
                        .unwrap();
                    frame.write(0, object.to_bits().to_le_bytes()).unwrap();
                    frame.write(4, 99_i32.to_le_bytes()).unwrap();
                }
                super::super::HEAP_CALLS.set(0);
                let run = compiled
                    .execute_region(
                        &mut frame,
                        HeapAccess {
                            image: &image,
                            heap: &mut heap,
                        },
                        RunState::new(6, 6, 1000, 0, 0),
                    )
                    .run;
                if value == 0 {
                    assert!(run.failure.is_some());
                    assert_eq!(run.state.instruction, 1);
                } else {
                    assert!(run.failure.is_none());
                    assert_eq!(frame.read::<4>(12).unwrap(), value.to_le_bytes());
                    assert_eq!(
                        frame.read::<4>(16).unwrap(),
                        if write { 99 } else { value }.to_le_bytes()
                    );
                    if cfg!(all(target_endian = "little", target_pointer_width = "64")) {
                        assert_eq!(
                            super::super::HEAP_CALLS.get(),
                            // Repeated sites share cast proofs and numeric field
                            // locations. Straight-line code checks both casts.
                            if repeats { 2 } else { 3 }
                        );
                    }
                }
            }
        }
    }

    fn failure_signature(failure: &InstructionFailure) -> String {
        match failure {
            InstructionFailure::Fault(fault) => format!("fault:{fault:?}"),
            InstructionFailure::Trap(trap) => format!("trap:{trap:?}"),
        }
    }

    fn compare_linear(
        code: &PreparedCode,
        compiled: &CompiledRun,
        image: &ExecutionImage,
        input: &[u8],
        limit: u64,
        headroom: u64,
    ) {
        let mut a = backed_arena(input.len() as u32);
        let mut b = backed_arena(input.len() as u32);
        let reservation = FrameReservation {
            base: 0,
            byte_len: input.len() as u32,
        };
        let mut reference = a.prepared_frame(reservation).unwrap();
        let mut candidate = b.prepared_frame(reservation).unwrap();
        reference.jit_bytes().copy_from_slice(input);
        candidate.jit_bytes().copy_from_slice(input);
        let expected = execute_run(
            code,
            &mut reference,
            0,
            0,
            compiled.len,
            RunBudget { limit, headroom },
            |_, _| unreachable!(),
        );
        let mut heap = Heap::new(&image.storage_plan()).unwrap();
        let mut execution = compiled.execute_region(
            &mut candidate,
            HeapAccess {
                image,
                heap: &mut heap,
            },
            RunState::new(limit, headroom, 999, 11, 3),
        );
        let actual = &mut execution.run;
        if execution.needs_tail {
            assert_eq!(execution.native_attempts, 0);
            actual.interpret_tail(
                code,
                &mut candidate,
                0,
                compiled.len,
                HeapAccess {
                    image,
                    heap: &mut heap,
                },
            );
        } else {
            assert_eq!(execution.native_attempts, actual.state.attempts);
        }
        let failure = match &expected.end {
            RunEnd::Failure(failure) => Some(failure_signature(failure)),
            RunEnd::Boundary => None,
            _ => unreachable!(),
        };
        assert_eq!(actual.failure.as_ref().map(failure_signature), failure);
        assert_eq!(actual.state.attempts, expected.attempts);
        assert_eq!(actual.state.instruction, expected.instruction as u64);
        assert_eq!(
            (
                actual.state.remaining,
                actual.state.fixed,
                actual.state.blocks
            ),
            (999, 11, 3)
        );
        assert_eq!(
            actual.exhausted,
            failure.is_none() && expected.instruction < compiled.len && expected.attempts == limit
        );
        assert_eq!(reference.jit_bytes(), candidate.jit_bytes());
    }

    #[test]
    fn scalar_regions_materialize_float_bits_and_dead_writes_at_every_exit() {
        let image =
            ExecutionImage::admit(fixtures::jit_numeric_loop_artifact(), fixtures::profile())
                .unwrap();
        let values = [
            0_u64,
            1,
            u64::MAX,
            0x8000_0000,
            0x8000_0000_0000_0000,
            0xffff_ffff,
            0x7f80_0000,
            0x7fc0_1234,
            0x7ff0_0000_0000_0000,
            0x7ff0_1234_5678_1234,
        ];
        for opcode in (1..=142).filter(|&op| numeric_type(op).is_some()) {
            let code = crate::execution::prepared::tests::simple_code(
                &(0..4)
                    .map(|i| Operation {
                        opcode,
                        dst: 16 + i * 8,
                        lhs: 0,
                        rhs: 8,
                    })
                    .collect::<Vec<_>>(),
            );
            let compiled = linear(&code, 4);
            for &lhs in &values {
                for &rhs in &values {
                    let mut input = [0xa5; 64];
                    input[..8].copy_from_slice(&lhs.to_le_bytes());
                    input[8..16].copy_from_slice(&rhs.to_le_bytes());
                    for cut in 0..=4 {
                        compare_linear(&code, &compiled, &image, &input, cut, u64::MAX);
                        compare_linear(&code, &compiled, &image, &input, u64::MAX, cut);
                    }
                }
            }
        }
    }

    #[test]
    fn typed_aliases_unaligned_overlaps_and_sequential_copies_match_at_all_cuts() {
        let image =
            ExecutionImage::admit(fixtures::jit_numeric_loop_artifact(), fixtures::profile())
                .unwrap();
        for valid_bool in [false, true] {
            let ops = [
                Operation {
                    opcode: IMMEDIATE64,
                    dst: 1,
                    lhs: 0x1234,
                    rhs: 0x7ff00000,
                },
                Operation {
                    opcode: IMMEDIATE32,
                    dst: 5,
                    lhs: 0xffffffff,
                    rhs: 0,
                },
                Operation {
                    opcode: COPIES,
                    dst: 0,
                    lhs: 2,
                    rhs: 0,
                },
                Operation {
                    opcode: COPY64,
                    dst: 17,
                    lhs: 1,
                    rhs: 0,
                },
                Operation {
                    opcode: IMMEDIATE64,
                    dst: 33,
                    lhs: 0,
                    rhs: 0x3ff00000,
                },
                Operation {
                    opcode: 4,
                    dst: 25,
                    lhs: 17,
                    rhs: 33,
                },
                Operation {
                    opcode: COPY64,
                    dst: 41,
                    lhs: 25,
                    rhs: 0,
                },
                Operation {
                    opcode: IMMEDIATE32,
                    dst: 57,
                    lhs: if valid_bool { 1 } else { 7 },
                    rhs: 0,
                },
                Operation {
                    opcode: COPY_BOOL,
                    dst: 61,
                    lhs: 57,
                    rhs: 0,
                },
                Operation {
                    opcode: COPY_CHAR,
                    dst: 69,
                    lhs: 65,
                    rhs: 0,
                },
            ];
            let mut code = crate::execution::prepared::tests::simple_code(&ops);
            code.copies = vec![
                Copy {
                    src: 1,
                    dst: 3,
                    width: 4,
                },
                Copy {
                    src: 3,
                    dst: 5,
                    width: 8,
                },
            ]
            .into_boxed_slice();
            let compiled = linear(&code, ops.len());
            for cut in 0..=ops.len() as u64 + 1 {
                compare_linear(&code, &compiled, &image, &[0xa5; 96], cut, u64::MAX);
                compare_linear(&code, &compiled, &image, &[0xa5; 96], u64::MAX, cut);
            }
        }
    }

    #[test]
    fn short_entry_tail_preserves_paid_counters_and_native_attempt_telemetry() {
        let image = ExecutionImage::admit(
            fixtures::jit_connected_loop_artifact(false),
            fixtures::profile(),
        )
        .unwrap();
        let block = image.block(0).unwrap();
        let compiled = compile(
            Plan::region(&image, 0).unwrap(),
            Reservation::acquire().unwrap(),
        )
        .unwrap();
        for limit in 1..block.instruction_count as u64 {
            for headroom in 0..block.instruction_count as u64 {
                let mut a = backed_arena(128);
                let mut b = backed_arena(128);
                let reservation = FrameReservation {
                    base: 0,
                    byte_len: 128,
                };
                let mut reference = a.prepared_frame(reservation).unwrap();
                let mut candidate = b.prepared_frame(reservation).unwrap();
                let expected = execute_run(
                    image.code(),
                    &mut reference,
                    block.code_start,
                    0,
                    block.instruction_count,
                    RunBudget { limit, headroom },
                    |_, _| unreachable!(),
                );
                let mut heap = Heap::new(&image.storage_plan()).unwrap();
                let execution = compiled.execute_region(
                    &mut candidate,
                    HeapAccess {
                        image: &image,
                        heap: &mut heap,
                    },
                    RunState::new(limit, headroom, 999, 11, 3),
                );
                assert_eq!(
                    execution.native_attempts, 0,
                    "short entry is interpreted after native return"
                );
                let actual = execution.finish(
                    &mut candidate,
                    HeapAccess {
                        image: &image,
                        heap: &mut heap,
                    },
                );
                assert_eq!(actual.state.attempts, expected.attempts);
                assert_eq!(actual.state.instruction, expected.instruction as u64);
                assert_eq!(
                    (
                        actual.state.remaining,
                        actual.state.fixed,
                        actual.state.blocks
                    ),
                    (999, 11, 3)
                );
                let failure = match &expected.end {
                    RunEnd::Failure(failure) => Some(failure_signature(failure)),
                    RunEnd::Boundary => None,
                    _ => unreachable!(),
                };
                assert_eq!(actual.failure.as_ref().map(failure_signature), failure);
                assert_eq!(
                    actual.exhausted,
                    failure.is_none() && expected.attempts == limit
                );
                assert_eq!(reference.jit_bytes(), candidate.jit_bytes());
            }
        }
    }

    #[test]
    fn loop_coverage_counts_both_arms_but_not_approach_or_exit() {
        // Entry -> header -> outer latch -> header, with an optional inner loop.
        let mut edges = vec![
            vec![Some(1)],
            vec![Some(2), Some(3)],
            vec![Some(1), Some(5)],
            vec![Some(4)],
            vec![None],
            vec![None],
        ];
        assert_eq!(Plan::cycle_coverage(&edges), 2);
        edges[4] = vec![Some(3), Some(2)];
        assert_eq!(Plan::cycle_coverage(&edges), 4);
    }

    #[test]
    fn skewed_warmup_prioritizes_the_frequent_branch_without_claiming_slots() {
        let image = ExecutionImage::admit(
            fixtures::jit_checked_index_artifact(true),
            fixtures::profile(),
        )
        .unwrap();
        let owner = image
            .code()
            .jit
            .get_or_init(|| Arc::new(JitState::default()));
        let first = || Plan::region(&image, 4).unwrap().region[1].id;
        assert_eq!(first(), 5);
        assert!(owner
            .slots
            .iter()
            .all(|slot| slot.key.load(Ordering::Relaxed) == EMPTY));
        let set = |block, visits: u32| {
            let key = image.block(block).unwrap().code_start;
            let index = owner.claim(key).unwrap();
            owner.slots[index]
                .progress
                .store(u64::from(visits) << 32, Ordering::Relaxed);
        };
        set(5, 1);
        set(6, 2);
        assert_eq!(first(), 5);
        set(6, HOT - 1);
        assert_eq!(first(), 6);
        let slot = owner.claim(image.block(4).unwrap().code_start).unwrap();
        owner.remember_branch_order(&image, 4, slot);
        // The second plan must retain the first order after tier changes.
        set(5, HOT - 1);
        set(6, 0);
        owner.remember_branch_order(&image, 4, slot);
        assert_eq!(first(), 6);
    }

    #[test]
    fn later_expansion_failure_keeps_the_earlier_return_path() {
        let image =
            ExecutionImage::admit(fixtures::jit_validation_artifact(2, 6), fixtures::profile())
                .unwrap();
        let plan = Plan::region(&image, 1).unwrap();
        assert_eq!(Plan::cycle_coverage(&plan.successors()), 1);
        assert_eq!(plan.calls.len(), 2);
        assert_eq!(plan.calls[0].body.calls.len(), 6);
        assert!(!plan.calls[0].returns.is_empty());
        assert!(plan.calls[1].body.calls.is_empty());
    }

    #[test]
    fn promotion_budget_includes_inlined_control_flow() {
        for calls in [7, 8] {
            let image = ExecutionImage::admit(
                fixtures::jit_validation_artifact(calls, 0),
                fixtures::profile(),
            )
            .unwrap();
            let plan = Plan::region(&image, 1).unwrap();
            assert_eq!(plan.region.len(), 1);
            assert_eq!(Plan::cycle_coverage(&plan.successors()), 1);
            assert_eq!(plan.calls.len(), calls);
            assert!(plan.calls.iter().all(|c| c.body.region.len() == 2));
            assert_eq!(plan.promote_across_helpers(), calls == 7);
        }
    }

    #[test]
    fn nested_exits_are_deferred_only_when_they_recover_a_cycle() {
        for calls in [1, 7] {
            let image = ExecutionImage::admit(
                fixtures::jit_validation_artifact(calls, 0),
                fixtures::profile(),
            )
            .unwrap();
            let mut candidates = Vec::new();
            let original =
                Plan::build_region(&image, 1, 0, SideExits::Discover(&mut candidates)).unwrap();
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].block, 4);
            assert_eq!(
                Plan::cycle_coverage(&original.successors()),
                usize::from(calls == 1)
            );
            let plan = Plan::region(&image, 1).unwrap();
            assert_eq!(Plan::cycle_coverage(&plan.successors()), 1);
            assert_eq!(plan.calls.len(), calls);
            for call in &plan.calls {
                assert_eq!(call.body.region.iter().any(|b| b.id == 4), calls == 1);
            }
        }
    }

    #[test]
    fn short_acyclic_bridges_keep_prefixes_while_long_chains_and_cycles_compile() {
        let image = ExecutionImage::admit(
            fixtures::jit_large_region_artifact(false),
            fixtures::profile(),
        )
        .unwrap();
        assert!(Plan::region(&image, 22).is_none());
        assert!(Plan::region(&image, 21).is_some());
        let image =
            ExecutionImage::admit(fixtures::jit_numeric_loop_artifact(), fixtures::profile())
                .unwrap();
        assert!(Plan::region(&image, 0).is_some());
    }

    #[test]
    fn bounded_regions_resume_at_original_pc_when_graph_or_operation_cap_is_reached() {
        for wide in [false, true] {
            let image = ExecutionImage::admit(
                fixtures::jit_large_region_artifact(wide),
                fixtures::profile(),
            )
            .unwrap();
            let plan = Plan::region(&image, 0).unwrap();
            assert!(plan.region.len() <= 16 && plan.ops.len() <= MAX_OPS);
            if wide {
                assert_eq!(plan.ops.len(), MAX_OPS);
            } else {
                assert_eq!(plan.region.len(), 16);
            }
            let last = plan.region.last().unwrap();
            let op = plan.ops[last.end - 1];
            let expected = if op.opcode == JUMP {
                (op.dst as u64, 0)
            } else {
                (last.id as u64, (last.end - last.start) as u64)
            };
            let compiled = compile(plan, Reservation::acquire().unwrap()).unwrap();
            let mut arena = backed_arena(128);
            let mut frame = arena
                .prepared_frame(FrameReservation {
                    base: 0,
                    byte_len: 128,
                })
                .unwrap();
            let mut heap = Heap::new(&image.storage_plan()).unwrap();
            let result = compiled
                .execute_region(
                    &mut frame,
                    HeapAccess {
                        image: &image,
                        heap: &mut heap,
                    },
                    RunState::new(1000, 1000, 10000, 0, 0),
                )
                .finish(
                    &mut frame,
                    HeapAccess {
                        image: &image,
                        heap: &mut heap,
                    },
                );
            assert!(!result.exhausted && result.failure.is_none());
            assert_eq!((result.state.block, result.state.instruction), expected);
            assert_eq!(result.state.attempts, compiled.len as u64);
        }
    }

    #[test]
    fn self_loop_never_precharges_the_paid_entry_or_an_overflowing_batch() {
        let image =
            ExecutionImage::admit(fixtures::jit_numeric_loop_artifact(), fixtures::profile())
                .unwrap();
        let compiled = compile(
            Plan::region(&image, 0).unwrap(),
            Reservation::acquire().unwrap(),
        )
        .unwrap();
        let block = image.block(0).unwrap();
        let ops = block.instruction_count as u64;
        let cost = block.fixed_cost as u64;
        let rounds = batch::BATCH as u64;
        let required = cost * rounds;
        for delta in [-1, 0, 1] {
            let credit = required.checked_add_signed(delta).unwrap();
            let mut arena = backed_arena(32);
            let mut frame = arena
                .prepared_frame(FrameReservation {
                    base: 0,
                    byte_len: 32,
                })
                .unwrap();
            let mut heap = Heap::new(&image.storage_plan()).unwrap();
            let result = compiled.execute_region(
                &mut frame,
                HeapAccess {
                    image: &image,
                    heap: &mut heap,
                },
                RunState::new(
                    (rounds + 1) * ops,
                    (rounds + 1) * ops,
                    credit as u32,
                    u64::MAX - required,
                    u64::MAX - rounds,
                ),
            );
            let state = result.run.state;
            let completed = (credit / cost).min(rounds);
            assert!(result.run.exhausted && result.run.failure.is_none());
            assert_eq!(state.attempts, (completed + 1) * ops);
            assert_eq!(state.blocks, u64::MAX - (rounds - completed));
            assert_eq!(state.remaining, credit - completed * cost);
            assert_eq!(state.fixed, u64::MAX - (rounds - completed) * cost);
            assert_eq!(state.batched, if delta < 0 { 0 } else { rounds });
        }
    }

    #[test]
    fn floating_cycles_preserve_raw_copies_and_arithmetic_bits() {
        let image =
            ExecutionImage::admit(fixtures::jit_numeric_loop_artifact(), fixtures::profile())
                .unwrap();
        let op = |opcode, dst, lhs, rhs| Operation {
            opcode,
            dst,
            lhs,
            rhs,
        };
        let jump = op(JUMP, 0, 0, 0);
        let add = op(4, 16, 0, 8);
        let copy = op(COPY64, 24, 16, 0);
        let packed = |math| {
            vec![
                op(IMMEDIATE32, 16, 0x3f80_0001, 0),
                op(math, 20, 0, 16),
                op(27, 0, 20, 20),
                op(IMMEDIATE32, 16, 0x8000_0000, 0),
                op(math, 20, 8, 16),
                op(27, 8, 20, 20),
                jump,
            ]
        };
        for (deferred, ops) in [
            (true, packed(3)),
            (true, packed(7)),
            (true, packed(11)),
            (
                true,
                vec![
                    add,
                    copy,
                    op(24, 32, 24, 0),
                    op(28, 40, 0, 0),
                    op(16, 48, 32, 8),
                    op(3, 56, 0, 8),
                    op(23, 60, 56, 0),
                    jump,
                ],
            ),
            // Integer use, partial overlap and changing
            // loop-carried provenance must take the conservative path.
            (false, vec![add, op(2, 24, 16, 8), jump]),
            (false, vec![add, op(COPY32, 24, 20, 0), jump]),
            (false, vec![copy, add, op(28, 32, 24, 0), jump]),
        ] {
            let code = crate::execution::prepared::tests::simple_code(&ops);
            let compiled = linear(&code, ops.len());
            for bits in [
                0_u64,
                1,
                0x3ff0_0000_3f80_0000,
                0x8000_0000_0000_0000,
                0x7ff0_0000_0000_0000,
                0xfff0_1234_5678_1234,
                0xfff8_0000_7f80_1234,
            ] {
                for rounds in [9, 17, 18] {
                    let mut a = backed_arena(64);
                    let mut b = backed_arena(64);
                    let reservation = FrameReservation {
                        base: 0,
                        byte_len: 64,
                    };
                    let mut reference = a.prepared_frame(reservation).unwrap();
                    let mut candidate = b.prepared_frame(reservation).unwrap();
                    for chunk in reference.jit_bytes().as_chunks_mut::<8>().0 {
                        chunk.copy_from_slice(&bits.to_le_bytes());
                    }
                    candidate.jit_bytes().copy_from_slice(reference.jit_bytes());
                    for _ in 0..rounds {
                        let run = execute_run(
                            &code,
                            &mut reference,
                            0,
                            0,
                            ops.len(),
                            RunBudget {
                                limit: 100,
                                headroom: 100,
                            },
                            |_, _| unreachable!(),
                        );
                        assert!(matches!(run.end, RunEnd::Branch(0)));
                    }
                    let mut heap = Heap::new(&image.storage_plan()).unwrap();
                    let limit = rounds * ops.len() as u64;
                    let result = compiled.execute_region(
                        &mut candidate,
                        HeapAccess {
                            image: &image,
                            heap: &mut heap,
                        },
                        RunState::new(limit, limit, 999, 0, 0),
                    );
                    assert_eq!(result.run.state.attempts, limit);
                    assert!(result.run.state.batched >= batch::BATCH as u64);
                    assert_eq!(result.run.state.deferred_nan != 0, deferred);
                    assert_eq!(candidate.jit_bytes(), reference.jit_bytes());
                }
            }
        }
    }

    #[test]
    #[cfg(all(
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    fn packed_updates_require_independent_lanes_and_a_full_counted_group() {
        for (form, lanes, bound, dependent, expected) in [
            (3, 3, 7, false, 0),
            (3, 3, 8, false, 8),
            (3, 5, 19, false, 8),
            (4, 2, 16, false, 8),
            (3, 3, 16, true, 0),
        ] {
            let image = ExecutionImage::admit(
                fixtures::jit_packed_loop_artifact(form, lanes, bound, dependent),
                fixtures::profile(),
            )
            .unwrap();
            let plan = Plan::region(&image, 0).unwrap();
            let compiled = compile(plan, Reservation::acquire().unwrap()).unwrap();
            let mut arena = backed_arena(128);
            let mut frame = arena
                .prepared_frame(FrameReservation {
                    base: 0,
                    byte_len: 128,
                })
                .unwrap();
            let mut heap = Heap::new(&image.storage_plan()).unwrap();
            let result = compiled.execute_region(
                &mut frame,
                HeapAccess {
                    image: &image,
                    heap: &mut heap,
                },
                RunState::new(4096, 4096, 4096, 0, 0),
            );
            assert_eq!(
                result.run.state.packed_stride, expected,
                "form={form} lanes={lanes} bound={bound} dependent={dependent}"
            );
        }
    }

    #[test]
    #[cfg(all(
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    fn int_array_groups_only_read_complete_windows_and_keep_the_final_frame() {
        use crate::execution::heap::AllocationRequest;
        let image = ExecutionImage::admit(
            fixtures::jit_integer_reduction_artifact(true, false),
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
        let data = [
            i32::MAX,
            1,
            -3,
            5,
            37,
            71,
            2,
            i32::MIN,
            91,
            77,
            41,
            5,
            -8,
            201,
            202,
            7,
            45,
            -1,
            0,
        ];
        let length = data.len() as i32;
        heap.write_payload(array, 0, &length.to_le_bytes()).unwrap();
        for (i, x) in data.iter().enumerate() {
            heap.write_payload(array, 8 + i as u32 * 4, &x.to_le_bytes())
                .unwrap();
        }
        for (opcode, swap) in [
            (1, false),
            (5, false),
            (121, false),
            (125, false),
            (129, false),
            (1, true),
            (129, true),
        ] {
            let mut plan = Plan::region(&image, 3).unwrap();
            let body = &plan.region[0];
            let test = plan.region.iter().find(|r| r.id == 2).unwrap();
            let index = plan.ops[test.start].lhs;
            let receiver = plan.ops[test.start + 1].lhs;
            let acc = plan.ops[body.start + 2].lhs;
            let combine = &mut plan.ops[body.start + 2];
            combine.opcode = opcode;
            if swap {
                std::mem::swap(&mut combine.lhs, &mut combine.rhs);
            }
            let compiled = compile(plan, Reservation::acquire().unwrap()).unwrap();
            for start in [-1, 0, 1, 2, 3, 10, 11, 18, 19, i32::MAX] {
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
                frame.write(index, start.to_le_bytes()).unwrap();
                frame.write(acc, 11_i32.to_le_bytes()).unwrap();
                let result = compiled.execute_region(
                    &mut frame,
                    HeapAccess {
                        image: &image,
                        heap: &mut heap,
                    },
                    RunState::new(4096, 4096, 4096, 0, 0),
                );
                if !(0..length).contains(&start) {
                    assert!(result.run.failure.is_some());
                    assert_eq!(result.run.state.attempts, 2);
                    assert_eq!(result.run.state.batched, 0);
                    continue;
                }
                // Entry is already paid. The first scalar load validates
                // the span; only subsequent full groups can use it.
                assert!(result.run.failure.is_none());
                assert_eq!(
                    result.run.state.batched,
                    ((length - start - 1) / 8 * 8) as u64
                );
                let expected = data[start as usize..]
                    .iter()
                    .fold(11_i32, |a, &x| match opcode {
                        1 => a.wrapping_add(x),
                        5 => a.wrapping_sub(x),
                        121 => a & x,
                        125 => a | x,
                        129 => a ^ x,
                        _ => unreachable!(),
                    });
                assert_eq!(frame.read::<4>(acc).unwrap(), expected.to_le_bytes());
                assert_eq!(frame.read::<4>(index).unwrap(), length.to_le_bytes());
            }
        }
    }

    #[test]
    #[cfg(all(
        target_endian = "little",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    fn invariant_limit_checks_logical_and_physical_windows_separately() {
        use crate::execution::heap::AllocationRequest;
        let image = ExecutionImage::admit(
            fixtures::jit_bounded_reduction_artifact(true, false, Some(17)),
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
        for i in 0..19 {
            heap.write_payload(array, 8 + 4 * i, &1_i32.to_le_bytes())
                .unwrap();
        }
        let mut plan = Plan::region(&image, 3).unwrap();
        let body = &plan.region[0];
        let test = plan.region.iter().find(|r| r.id == 2).unwrap();
        let index = plan.ops[test.start].lhs;
        let limit = plan.ops[test.start + 1].lhs;
        let receiver = plan.ops[body.start + 1].lhs;
        let acc = plan.ops[body.start + 2].lhs;
        // A changing bound forbids an unconditional reduction. A guarded
        // memory group still evaluates the branch after every iteration.
        plan.ops[test.start + 1].lhs = acc;
        let changing = compile(plan, Reservation::acquire().unwrap()).unwrap();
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
        frame.write(acc, 1_i32.to_le_bytes()).unwrap();
        // The accumulator stays one ahead until the fifth load returns zero.
        heap.write_payload(array, 24, &0_i32.to_le_bytes()).unwrap();
        let result = changing.execute_region(
            &mut frame,
            HeapAccess {
                image: &image,
                heap: &mut heap,
            },
            RunState::new(4096, 4096, 4096, 0, 0),
        );
        assert!(result.run.failure.is_none());
        assert_eq!(result.run.state.batched, 4);
        for slot in [index, acc] {
            assert_eq!(frame.read::<4>(slot).unwrap(), 5_i32.to_le_bytes());
        }
        heap.write_payload(array, 24, &1_i32.to_le_bytes()).unwrap();

        for n in [i32::MIN, 1, 8, 9, 10, 16, 17, 19, 20, i32::MAX] {
            for folded in [false, true] {
                let mut plan = Plan::region(&image, 3).unwrap();
                let test = plan.region.iter().find(|r| r.id == 2).unwrap();
                let bound = &mut plan.ops[test.start + 1];
                let scratch = bound.dst;
                if folded {
                    // The linker may replace a known length by a signed constant.
                    bound.opcode = IMMEDIATE32;
                    bound.lhs = n as u32;
                }
                let compiled = compile(plan, Reservation::acquire().unwrap()).unwrap();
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
                let incoming = if folded { -123 } else { n };
                frame.write(limit, incoming.to_le_bytes()).unwrap();
                let result = compiled.execute_region(
                    &mut frame,
                    HeapAccess {
                        image: &image,
                        heap: &mut heap,
                    },
                    RunState::new(4096, 4096, 4096, 0, 0),
                );
                // Enter the body directly. One paid lap executes even for a negative limit.
                let count = n.clamp(1, 19);
                assert_eq!(result.run.failure.is_some(), n > 19);
                assert_eq!(result.run.state.batched, ((count - 1) / 8 * 8) as u64);
                for (slot, expected) in [
                    (index, count),
                    (acc, count),
                    (limit, incoming),
                    (scratch, n),
                ] {
                    assert_eq!(frame.read::<4>(slot).unwrap(), expected.to_le_bytes());
                }
            }
        }
    }

    #[test]
    fn fallible_arithmetic_stays_on_precise_path() {
        let image = ExecutionImage::admit(
            fixtures::jit_connected_loop_artifact(true),
            fixtures::profile(),
        )
        .unwrap();
        let plan = Plan::region(&image, 0).unwrap();
        assert!(plan
            .region
            .iter()
            .all(|body| batch::Cycle::find(&plan, body).is_none()));
    }

    #[test]
    fn connected_accounting_overflow_and_headroom_precede_guest_effects() {
        let image = ExecutionImage::admit(
            fixtures::jit_counted_loop_artifact(false, 98),
            fixtures::profile(),
        )
        .unwrap();
        let compiled = compile(
            Plan::region(&image, 0).unwrap(),
            Reservation::acquire().unwrap(),
        )
        .unwrap();
        let mut saw_native_then_tail = false;
        // Five setup instructions and three for the initial condition.
        // Each rotation then executes two body ops and three condition ops.
        let first = 8 + 5 * batch::BATCH as u64;
        let last = 8 + 5 * 97;
        let cuts = || {
            (0..=24)
                .chain(first - 2..=first + 2)
                .chain(last - 4..=last + 2)
                .chain([1000])
        };
        let mut most_batched = 0;
        for (fixed, blocks) in [
            (0, 0),
            (u64::MAX, 0),
            (u64::MAX - 8, 0),
            (0, u64::MAX),
            (0, u64::MAX - 2),
            (0, u64::MAX - 65),
            (u64::MAX - 200, 0),
        ] {
            for limit in cuts() {
                for headroom in cuts() {
                    let mut arena = backed_arena(128);
                    let mut frame = arena
                        .prepared_frame(FrameReservation {
                            base: 0,
                            byte_len: 128,
                        })
                        .unwrap();
                    let mut heap = Heap::new(&image.storage_plan()).unwrap();
                    let mut expected_arena = backed_arena(128);
                    let mut expected_frame = expected_arena
                        .prepared_frame(FrameReservation {
                            base: 0,
                            byte_len: 128,
                        })
                        .unwrap();
                    let mut expected = RunState::new(limit, headroom, 1000, fixed, blocks);
                    let mut expected_reason = 0;
                    let mut paid_entry = true;
                    loop {
                        let block = image.block(expected.block as usize).unwrap();
                        if expected.attempts >= limit {
                            expected_reason = 5;
                            break;
                        }
                        if expected.instruction == 0 && !paid_entry {
                            if expected.remaining < u64::from(block.fixed_cost) {
                                expected_reason = 5;
                                break;
                            }
                            let Some(fixed) = expected.fixed.checked_add(block.fixed_cost.into())
                            else {
                                expected_reason = 6;
                                break;
                            };
                            let Some(blocks) = expected.blocks.checked_add(1) else {
                                expected_reason = 6;
                                break;
                            };
                            expected.remaining -= u64::from(block.fixed_cost);
                            expected.fixed = fixed;
                            expected.blocks = blocks;
                        }
                        paid_entry = false;
                        let run = execute_run(
                            image.code(),
                            &mut expected_frame,
                            block.code_start,
                            expected.instruction as usize,
                            block.instruction_count,
                            RunBudget {
                                limit: limit - expected.attempts,
                                headroom: headroom - expected.attempts,
                            },
                            |_, _| unreachable!(),
                        );
                        expected.attempts += run.attempts;
                        expected.instruction = run.instruction as u64;
                        match run.end {
                            RunEnd::Branch(target) => {
                                expected.block = target as u64;
                                expected.instruction = 0;
                            }
                            RunEnd::Failure(InstructionFailure::Fault(
                                VmFault::AccountingOverflow,
                            )) => {
                                expected_reason = 6;
                                break;
                            }
                            RunEnd::Boundary => {
                                if expected.attempts == limit {
                                    expected_reason = 5;
                                }
                                break;
                            }
                            _ => unreachable!(),
                        }
                        if expected.block == 3 {
                            break;
                        }
                    }
                    let execution = compiled.execute_region(
                        &mut frame,
                        HeapAccess {
                            image: &image,
                            heap: &mut heap,
                        },
                        RunState::new(limit, headroom, 1000, fixed, blocks),
                    );
                    let native_attempts = execution.native_attempts;
                    let actual = execution.finish(
                        &mut frame,
                        HeapAccess {
                            image: &image,
                            heap: &mut heap,
                        },
                    );
                    most_batched = most_batched.max(actual.state.batched);
                    assert!(native_attempts <= actual.state.attempts);
                    saw_native_then_tail |=
                        native_attempts > 0 && native_attempts < actual.state.attempts;
                    assert_eq!(actual.exhausted, expected_reason == 5);
                    assert_eq!(actual.failure.is_some(), expected_reason == 6);
                    if let Some(failure) = actual.failure {
                        assert!(matches!(
                            failure,
                            InstructionFailure::Fault(VmFault::AccountingOverflow)
                        ));
                    }
                    let fields = |s: &RunState| {
                        [
                            s.remaining,
                            s.fixed,
                            s.blocks,
                            s.attempts,
                            s.block,
                            s.instruction,
                        ]
                    };
                    assert_eq!(
                        fields(&actual.state),
                        fields(&expected),
                        "limit={limit} headroom={headroom} fixed={fixed} blocks={blocks}"
                    );
                    assert_eq!(frame.jit_bytes(), expected_frame.jit_bytes());
                }
            }
        }
        assert_eq!(
            most_batched, 97,
            "all complete rotations, including the final partial batch"
        );
        assert!(
            saw_native_then_tail,
            "cuts must exercise materialization before an interpreted tail"
        );
    }
}
