/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! Bounded call graphs. Unsupported branches exit before paying the target block.
//! Each side exit identifies a static chain of logical frames in the module.
use super::*;
use crate::execution::{
    image::{ExecutionImage, ResolvedInstruction},
    machine::Frame,
};

const MAX_GRAPH_DEPTH: usize = 4;
// Permit deeper straight-line wrappers under the same global expansion limits.
const MAX_DEPTH: usize = 8;
const MAX_CALLS: usize = 12;
const MAX_FRAME: u32 = 96;
const MAX_BODY: usize = 64;
type Visited = u16;
// Keep the outer operation limit independent of inlined bodies.
pub(super) const MAX_EXPANDED_BLOCKS: usize = 48;
pub(super) const MAX_EXPANDED_OPS: usize = 192;

pub(super) struct Call {
    pub pc: usize,
    pub frame: Frame,
    pub args: Vec<ArgumentTransfer>,
    pub receiver_type: Option<u32>,
    pub alternatives: Vec<Call>,
    pub body: Plan,
    pub returns: Vec<(usize, Option<Copy>)>,
    pub site: usize,
}

// A code offset identifies a call instruction, including repeated calls in
// the same block. Keep the bounded path on the stack while exploring targets.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct CallPath {
    sites: [usize; MAX_DEPTH],
    depth: usize,
}

impl CallPath {
    fn enter(mut self, site: usize) -> Option<Self> {
        *self.sites.get_mut(self.depth)? = site;
        self.depth += 1;
        Some(self)
    }
}

// A declined expansion depends on the budget remaining along this chain
// of call sites. Another invocation of the same block may have succeeded.
pub(super) struct ExitHint {
    pub block: usize,
    // Only a child without a native return in any target can share its exit.
    path: Option<CallPath>,
}

impl ExitHint {
    fn matches(&self, block: usize, path: Option<CallPath>) -> bool {
        self.block == block && (self.path.is_none() || self.path == path)
    }
}

// Hints survive a declined expansion; its instructions and costs never do.
// Only the second pass can turn these hints into unpaid side exits.
pub(super) enum SideExits<'a> {
    Discover(&'a mut Vec<ExitHint>),
    Omit(&'a [ExitHint]),
}

impl SideExits<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Discover(hints) => hints.len(),
            Self::Omit(hints) => hints.len(),
        }
    }

    fn observe(&mut self, block: usize, path: CallPath, prior: usize, child: Option<&Call>) {
        let Self::Discover(hints) = self else { return };
        // Keep the innermost useful exit when a failed call propagates.
        if hints.len() != prior || prior >= MAX_CALLS {
            return;
        }
        let path = match child {
            Some(call) if call.targets().any(|target| !target.returns.is_empty()) => return,
            Some(_) => None,
            None => Some(path),
        };
        if !hints.iter().any(|hint| hint.matches(block, path)) {
            hints.push(ExitHint { block, path });
        }
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Expansion {
    pub ops: usize,
    pub blocks: usize,
    pub calls: usize,
    pub copies: usize,
    // Failed alternatives must not cause exponential replanning.
    probes: usize,
}

impl Plan {
    /// Extend a supported prefix or start an unpaid successor with a direct
    /// call. Commit expansion costs only once the suffix is supported.
    pub(super) fn extend_call(
        &mut self,
        image: &ExecutionImage,
        id: usize,
        first: usize,
        outer: usize,
        limits: &mut Expansion,
        exits: &mut SideExits<'_>,
    ) -> Option<Call> {
        let pc = first + self.ops.len();
        let block = image.block(id)?;
        let room = MAX_OPS.checked_sub(outer + self.ops.len() + 1)?;
        if pc >= block.instruction_count || limits.ops >= MAX_EXPANDED_OPS || room == 0 {
            return None;
        }
        let mut next = *limits;
        next.ops += 1;
        let candidate = Call::read(image, id, pc, CallPath::default(), &mut next, exits);
        limits.probes = next.probes;
        let mut call = candidate?;
        // Another call may follow immediately. Its marker is a valid
        // paid continuation even if the next expansion is declined.
        let suffix = if pc + 1 < block.instruction_count
            && matches!(
                image.instruction(id, pc + 1),
                Some(
                    ResolvedInstruction::PreparedCall { .. }
                        | ResolvedInstruction::PreparedDispatch { .. }
                        | ResolvedInstruction::CallVirtual { .. }
                        | ResolvedInstruction::CallInterface { .. }
                )
            ) {
            Self::default()
        } else {
            Self::prefix(
                image.code(),
                block.code_start + pc + 1,
                (block.instruction_count - pc - 1)
                    .min(room)
                    .min(MAX_EXPANDED_OPS.checked_sub(next.ops)?),
            )?
        };
        if !suffix.copies.is_empty() {
            return None;
        }
        next.ops += suffix.ops.len();
        call.set_pc(self.ops.len());
        self.required_bytes = self.required_bytes.max(suffix.required_bytes);
        self.has_heap |= suffix.has_heap || call.body.has_heap;
        self.call_marker(&call);
        self.ops.extend(suffix.ops);
        #[cfg(test)]
        self.writes.extend(suffix.writes);
        *limits = next;
        Some(call)
    }

    fn call_marker(&mut self, call: &Call) {
        for a in &call.args {
            self.required_bytes = self.required_bytes.max(a.src + u32::from(a.width));
        }
        let result = call
            .targets()
            .flat_map(|target| &target.returns)
            .find_map(|(_, copy)| copy.as_ref());
        if let Some(copy) = result {
            self.required_bytes = self.required_bytes.max(copy.dst + copy.width);
        }
        self.ops.push(Operation {
            opcode: NOP,
            ..Default::default()
        });
        #[cfg(test)]
        self.writes.push(
            result
                .map(|copy| vec![(copy.dst, copy.width)])
                .unwrap_or_default(),
        );
    }

    pub(super) fn register_sites(&mut self, stack: &mut Vec<Frame>, sites: &mut Vec<Box<[Frame]>>) {
        for primary in &mut self.calls {
            primary.register_site(stack, sites);
            for call in &mut primary.alternatives {
                call.register_site(stack, sites);
            }
        }
    }

    pub(super) fn heap_opcodes(&self, out: &mut std::collections::BTreeMap<u32, String>) {
        for op in &self.ops {
            if heap_kind(op.opcode).is_some() {
                out.entry(op.opcode)
                    .or_insert_with(|| format!("checked_heap_{}", op.opcode));
            }
        }
        for call in self.calls.iter().flat_map(Call::targets) {
            if call.receiver_type.is_some() {
                out.entry(RECEIVER_GUARD)
                    .or_insert_with(|| "check_call_receiver".into());
            }
            call.body.heap_opcodes(out);
        }
    }
}

fn dispatch_transfers(
    caller: &crate::execution::image::ResolvedFunction,
    callee: &crate::execution::image::ResolvedFunction,
    args: &[u16],
) -> Option<Vec<ArgumentTransfer>> {
    if callee.parameter_count != args.len() {
        return None;
    }
    let mut transfers = Vec::with_capacity(args.len());
    for (i, &src) in args.iter().enumerate() {
        let src = src as usize;
        let kind = caller.registers.get(src)?.kind;
        if !(1..=7).contains(&kind) || callee.registers.get(i)?.kind != kind {
            return None;
        }
        let [from] = caller.frame_layout.values.get(src)?.components.as_ref() else {
            return None;
        };
        let [to] = callee.frame_layout.values.get(i)?.components.as_ref() else {
            return None;
        };
        if from.atom != to.atom {
            return None;
        }
        transfers.push(ArgumentTransfer {
            src: from.offset,
            dst: to.offset,
            kind,
            width: from.atom.byte_size() as u8,
        });
    }
    Some(transfers)
}

impl Call {
    fn register_site(&mut self, stack: &mut Vec<Frame>, sites: &mut Vec<Box<[Frame]>>) {
        self.frame.base = stack.last().map_or(0, |f| f.base + f.byte_len);
        stack.push(self.frame);
        sites.push(stack.clone().into_boxed_slice());
        self.site = sites.len();
        self.body.register_sites(stack, sites);
        stack.pop();
    }

    pub fn targets(&self) -> impl Iterator<Item = &Self> {
        std::iter::once(self).chain(&self.alternatives)
    }

    pub fn set_pc(&mut self, pc: usize) {
        self.pc = pc;
        for alternative in &mut self.alternatives {
            alternative.pc = pc;
        }
    }

    fn read(
        image: &ExecutionImage,
        id: usize,
        instruction: usize,
        path: CallPath,
        limits: &mut Expansion,
        exits: &mut SideExits<'_>,
    ) -> Option<Self> {
        let op = image.instruction(id, instruction)?;
        let key = image.block(id)?.code_start + instruction;
        let hints = match op {
            ResolvedInstruction::PreparedDispatch { .. }
            | ResolvedInstruction::CallVirtual { .. }
            | ResolvedInstruction::CallInterface { .. } => image
                .code()
                .jit
                .get()
                .map_or([None; 3], |state| state.receiver_hints(key)),
            _ => [None; 3],
        };
        // Build alternatives transactionally. An unsupported target must not
        // consume expansion budget or prevent another target from inlining.
        let path = path.enter(key)?;
        let mut primary: Option<Call> = None;
        // An empty profile still gets one attempt using the image's static target.
        for (index, hint) in hints.into_iter().enumerate() {
            if index != 0 && hint.is_none() {
                break;
            }
            if limits.probes >= MAX_CALLS * 3 {
                break;
            }
            limits.probes += 1;
            let mut next = *limits;
            let candidate = Self::read_target(image, id, instruction, path, &mut next, exits, hint);
            limits.probes = next.probes;
            if let Some(target) = candidate {
                *limits = next;
                if let Some(call) = &mut primary {
                    call.alternatives.push(target);
                } else {
                    primary = Some(target);
                }
            }
        }
        primary
    }

    fn read_target(
        image: &ExecutionImage,
        id: usize,
        instruction: usize,
        path: CallPath,
        limits: &mut Expansion,
        exits: &mut SideExits<'_>,
        hint: Option<u32>,
    ) -> Option<Self> {
        if limits.calls >= MAX_CALLS {
            return None;
        }
        let block = image.block(id)?;
        let caller = image.function(block.function)?;
        let op = image.instruction(id, instruction)?;
        let (dst, target, args, receiver_type) = match *op {
            ResolvedInstruction::PreparedCall {
                dst,
                target,
                transfers_start,
                transfers_count,
                resume_block: usize::MAX,
            } if transfers_count <= 8 => (
                dst,
                target,
                image
                    .code()
                    .transfers(transfers_start, transfers_count)?
                    .to_vec(),
                None,
            ),
            ResolvedInstruction::PreparedDispatch {
                dst,
                declaration,
                ref args,
                ..
            }
            | ResolvedInstruction::CallVirtual {
                dst,
                declaration,
                ref args,
            }
            | ResolvedInstruction::CallInterface {
                dst,
                declaration,
                ref args,
            } if args.len() <= 8 => {
                let ty = match (hint, op) {
                    (Some(actual), _) => actual,
                    (None, ResolvedInstruction::PreparedDispatch { expected, .. }) => {
                        image.type_id(*expected)?
                    }
                    _ => return None,
                };
                // A hint only selects a candidate. Resolve the actual method
                // again and derive transfers from its own frame layout.
                let target = image.dispatch_target(image.type_key(ty as usize)?, declaration)?;
                let transfers = dispatch_transfers(caller, image.function(target)?, args)?;
                (dst, target, transfers, Some(ty))
            }
            _ => return None,
        };
        let callee = image.function(target)?;
        if (path.depth > MAX_GRAPH_DEPTH && callee.block_count != 1)
            || callee.static_owner.is_some()
            || !callee.handlers.is_empty()
            || callee.block_count > Visited::BITS as usize
            || !matches!(callee.result.kind, 0..=4 | 7)
            || !(1..=MAX_FRAME).contains(&callee.frame_layout.byte_len)
            || (dst == u16::MAX) != (callee.result.kind == 0)
        {
            return None;
        }
        limits.calls += 1;
        let fits = |offset: u32, width: u32, limit: u32| {
            offset
                .checked_add(width)
                .is_some_and(|end| end <= limit && end <= i32::MAX as u32)
        };
        let bytes = callee.frame_layout.byte_len;
        if receiver_type.is_some() && args.first()?.kind != 7 {
            return None;
        }
        if args.iter().any(|a| {
            !matches!(a.kind, 1..=7)
                || !matches!(a.width, 4 | 8)
                || !fits(a.src, a.width.into(), caller.frame_layout.byte_len)
                || !fits(a.dst, a.width.into(), bytes)
        }) {
            return None;
        }
        let frame = Frame {
            function: target,
            base: 0,
            byte_len: bytes.next_multiple_of(8),
            block: callee.first_block,
            instruction: 0,
            caller_block: id,
            caller_instruction: instruction + 1,
            destination: dst,
            initializer: None,
        };
        let mut body = Plan {
            has_heap: receiver_type.is_some(),
            ..Plan::default()
        };
        let mut returns = Vec::new();
        let mut external = false;
        let blocks = callee.first_block..callee.first_block + callee.block_count;
        let mut pending = vec![callee.first_block];
        let mut visited: Visited = 0;
        while let Some(block_id) = pending.pop() {
            if !blocks.contains(&block_id) {
                return None;
            }
            let bit = 1 << (block_id - callee.first_block);
            if visited & bit != 0 {
                continue;
            }
            visited |= bit;
            let block = image.block(block_id)?;
            if block.function != target {
                return None;
            }
            // Never execute the prefix of an omitted block. A branch to it
            // materializes the active frames at PC zero before any effects.
            if matches!(exits, SideExits::Omit(hints) if hints.iter().any(|hint| hint.matches(block_id, Some(path))))
                || block.instruction_count > MAX_BODY
                || (0..block.instruction_count).any(|pc| {
                    image
                        .code()
                        .operation(block.code_start + pc)
                        .is_some_and(|op| op.opcode == 0)
                        && !matches!(
                            image.instruction(block_id, pc),
                            Some(
                                ResolvedInstruction::PreparedCall {
                                    resume_block: usize::MAX,
                                    ..
                                } | ResolvedInstruction::PreparedDispatch { .. }
                                    | ResolvedInstruction::CallVirtual { .. }
                                    | ResolvedInstruction::CallInterface { .. }
                                    | ResolvedInstruction::PreparedReturn { .. }
                                    | ResolvedInstruction::Return { value: u16::MAX }
                            )
                        )
                })
            {
                if block_id == callee.first_block {
                    return None;
                }
                external = true;
                continue;
            }
            limits.blocks += 1;
            limits.ops = limits.ops.checked_add(block.instruction_count)?;
            if limits.blocks > MAX_EXPANDED_BLOCKS
                || limits.ops > MAX_EXPANDED_OPS
                || body.ops.len() + block.instruction_count > MAX_BODY
            {
                return None;
            }
            let first = body.ops.len();
            for pc in 0..block.instruction_count {
                let op = *image.code().operation(block.code_start + pc)?;
                let last = pc + 1 == block.instruction_count;
                if op.opcode == 0 {
                    match *image.instruction(block_id, pc)? {
                        ResolvedInstruction::PreparedCall { .. }
                        | ResolvedInstruction::PreparedDispatch { .. }
                        | ResolvedInstruction::CallVirtual { .. }
                        | ResolvedInstruction::CallInterface { .. }
                            if !last =>
                        {
                            let prior = exits.len();
                            let child = Self::read(image, block_id, pc, path, limits, exits);
                            if block_id != callee.first_block {
                                exits.observe(block_id, path, prior, child.as_ref());
                            }
                            let mut child = child?;
                            child.set_pc(body.ops.len());
                            body.has_heap |= child.body.has_heap;
                            body.call_marker(&child);
                            body.calls.push(child);
                            continue;
                        }
                        ResolvedInstruction::PreparedReturn { value, .. }
                            if last && dst != u16::MAX =>
                        {
                            let [src] = callee
                                .frame_layout
                                .values
                                .get(value as usize)?
                                .components
                                .as_ref()
                            else {
                                return None;
                            };
                            let [dest] = caller
                                .frame_layout
                                .values
                                .get(dst as usize)?
                                .components
                                .as_ref()
                            else {
                                return None;
                            };
                            let width = src.atom.byte_size();
                            if src.atom != dest.atom
                                || caller.registers.get(dst as usize)?.kind != callee.result.kind
                                || !fits(src.offset, width, bytes)
                                || !fits(dest.offset, width, caller.frame_layout.byte_len)
                            {
                                return None;
                            }
                            returns.push((
                                body.ops.len(),
                                Some(Copy {
                                    src: src.offset,
                                    dst: dest.offset,
                                    width,
                                }),
                            ));
                        }
                        ResolvedInstruction::Return { value: u16::MAX }
                            if last && dst == u16::MAX =>
                        {
                            returns.push((body.ops.len(), None))
                        }
                        _ => return None,
                    }
                    body.ops.push(Operation {
                        opcode: NOP,
                        ..Default::default()
                    });
                    continue;
                }
                match op.opcode {
                    JUMP if last => pending.push(op.dst as usize),
                    BRANCH if last => pending.extend([op.rhs as usize, op.lhs as usize]),
                    JUMP | BRANCH => return None,
                    _ if last => return None,
                    _ => {}
                }
                let mut op = op;
                if op.opcode == COPIES {
                    let copies = image.code().copies.get(op.dst as usize..op.lhs as usize)?;
                    limits.copies += copies.len();
                    if limits.copies > MAX_OPS {
                        return None;
                    }
                    op.dst = body.copies.len() as u32;
                    body.copies.extend(copies.iter().map(|c| Copy {
                        src: c.src,
                        dst: c.dst,
                        width: c.width,
                    }));
                    op.lhs = body.copies.len() as u32;
                }
                let mut valid = true;
                access::visit(op, &body.copies, |a| {
                    valid &= fits(a.offset, a.ty.bytes(), bytes)
                })?;
                if !valid {
                    return None;
                }
                body.has_heap |= heap_kind(op.opcode).is_some();
                let previous = body.ops[first..].last();
                body.ops
                    .push(access::reuse_read(image.code(), previous, op));
            }
            body.region.push(regions::RegionBlock {
                id: block_id,
                first_instruction: 0,
                start: first,
                end: body.ops.len(),
                cost: block.fixed_cost,
            });
        }
        // An inlined prefix may transfer to an outside block on every
        // path (e.g. allocation). That exit materializes the active frames
        // and lets the ordinary executor perform the return and its checks.
        if (returns.is_empty() && !external) || body.required_bytes > bytes {
            return None;
        }
        body.note_packed_arrays(image, target);
        Some(Self {
            pc: 0,
            frame,
            args,
            receiver_type,
            alternatives: Vec::new(),
            body,
            returns,
            site: 0,
        })
    }

    // A failed aggregate guard resumes at the call instruction. At PC zero
    // enter the real child frame instead, preserving the paid caller block.
    pub fn fast(&self) -> bool {
        self.frame.caller_instruction > 1
            && self.body.region.len() == 1
            && self.body.calls.is_empty()
            && self.body.ops.iter().all(|op| pure_scalar(op.opcode))
    }

    pub fn enter(
        &self,
        b: &mut FunctionBuilder<'_>,
        caller: slots::Operands<'_>,
        spare: Value,
    ) -> (Value, Value) {
        let frame = b.ins().iadd_imm_s(spare, i64::from(self.frame.base));
        let header = load(b, frame, types::I64, 0);
        let bytes = self.frame.byte_len;
        let remainder = b.ins().iadd_imm_s(header, -(i64::from(bytes) << 32));
        store(b, frame, bytes, remainder);
        let zero = b.ins().iconst(types::I64, 0);
        for offset in (0..bytes).step_by(8) {
            store(b, frame, offset, zero);
        }
        for a in &self.args {
            let ty = if a.width == 4 { types::I32 } else { types::I64 };
            let v = caller.read(b, ty, a.src);
            store(b, frame, a.dst, v);
        }
        (frame, header)
    }
}

pub(super) fn leave(
    b: &mut FunctionBuilder<'_>,
    frame: Value,
    caller: slots::Operands<'_>,
    header: Value,
    result: Option<&Copy>,
) {
    if let Some(copy) = result {
        let ty = if copy.width == 4 {
            types::I32
        } else {
            types::I64
        };
        let v = load(b, frame, ty, copy.src);
        caller.write(b, copy.dst, v);
    }
    store(b, frame, 0, header);
}
