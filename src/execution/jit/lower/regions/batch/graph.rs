/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */
//! A conditional loop is a DAG once we cut the edges to its header.
//! A conservative group check permits any path. Only executed blocks pay.
use super::*;
mod proofs;
pub(super) use proofs::Proofs;

// Only used for operands proven to contain canonical Boolean bits.
pub(super) fn scalar_opcode(code: u32) -> u32 {
    match code {
        BOOL_EQ => 29,
        BOOL_NE => 33,
        COPY_BOOL => COPY32,
        _ => code,
    }
}

pub(super) fn successors(op: Operation) -> Option<impl Iterator<Item = usize>> {
    let (a, b) = match op.opcode {
        JUMP => (op.dst, None),
        BRANCH => (op.lhs, Some(op.rhs)),
        _ => return None,
    };
    Some(std::iter::once(a).chain(b).map(|id| id as usize))
}

pub(in super::super) struct Graph<'a> {
    order: Vec<&'a RegionBlock>,
    exit: usize,
    memory: memory::Memory,
    proofs: Proofs,
}

impl<'a> Graph<'a> {
    pub(in super::super) fn find(plan: &'a Plan, head: &'a RegionBlock) -> Option<Self> {
        let term = plan.ops[head.end - 1];
        if head.first_instruction != 0 || term.opcode != BRANCH || term.lhs == term.rhs {
            return None;
        }
        for exit in successors(term)? {
            let Some(order) = order(plan, head, exit) else {
                continue;
            };
            let mut proofs = Proofs::default();
            if let Some(memory) =
                memory::Memory::analyze(plan, order.iter().copied(), Some(&mut proofs))
            {
                return Some(Self {
                    order,
                    exit,
                    memory,
                    proofs,
                });
            }
        }
        None
    }

    pub(in super::super) fn emit(
        self,
        b: &mut FunctionBuilder<'_>,
        emitter: &mut Emitter<'_>,
        control: Control,
        exit: &mut Exit,
        targets: &[(usize, Block)],
        outside: &mut Vec<(Block, Exit)>,
    ) {
        if *emitter.next_slot + self.memory.len() > reads::SLOTS
            || (self.memory.len() != 0
                && (emitter.memo.is_some_and(|m| m.caches_values()) || emitter.values.is_some()))
        {
            return;
        }
        let plan = emitter.plan;
        let variables = self.proofs.variables(b);
        let resume = counter_block(b);
        let ready = b.create_block();
        let (spans, valid) = self.memory.prepare(b, emitter);
        b.ins()
            .brif(valid, ready, &[], resume, &arguments(exit.counts));
        b.switch_to_block(ready);
        let invariants = self.memory.hoist(b, &spans);

        let group = counter_block(b);
        b.ins().jump(group, &arguments(exit.counts));
        b.switch_to_block(group);
        let initial = counts(b, group);
        let slow = b.create_block();
        guard_budget(
            b,
            control.safe_limit,
            initial,
            self.order.iter().copied(),
            slow,
        );
        self.memory.guard(b, emitter.base, &spans, slow);
        let blocks: Vec<_> = self.order.iter().map(|_| counter_block(b)).collect();
        let head = blocks[0];
        let latch = counter_block(b);
        let leave = edge(b, self.exit, *exit, targets, outside);
        let target = |id: usize| {
            if id == self.exit {
                leave
            } else if id == self.order[0].id {
                latch
            } else {
                blocks[self.order.iter().position(|r| r.id == id).unwrap()]
            }
        };
        let left = b.declare_var(types::I64);
        let batch = b.ins().iconst(types::I64, BATCH);
        b.def_var(left, batch);
        b.ins().jump(head, &arguments(initial));
        for (r, &block) in self.order.iter().zip(&blocks) {
            b.switch_to_block(block);
            let mut totals = counts(b, block);
            for pc in r.start..r.end - 1 {
                let mut op = plan.ops[pc];
                if heap_kind(op.opcode).is_some() {
                    let binding = self
                        .proofs
                        .accesses
                        .get(&pc)
                        .and_then(|(key, reuse)| variables.get(key).map(|&v| (v, *reuse)));
                    if let Some((var, true)) = binding {
                        let value = b.use_var(var);
                        store(b, emitter.base, op.dst, value);
                    } else {
                        let value = self
                            .memory
                            .emit(b, emitter.base, pc, op, &spans, &invariants);
                        if let Some((var, false)) = binding {
                            b.def_var(var, value);
                        }
                    }
                } else if let Some(&k) = self.proofs.divisors.get(&pc) {
                    // The same nonzero constant reaches this operation on
                    // every path. Signed MIN / -1 stays on the checked path.
                    let cache = emitter.values.as_ref();
                    let x = slots::read(b, emitter.base, cache, types::I32, op.lhs);
                    let y = b.ins().iconst(types::I32, i64::from(k));
                    let value = match op.opcode {
                        13 => b.ins().sdiv(x, y),
                        17 => b.ins().srem(x, y),
                        105 => b.ins().udiv(x, y),
                        109 => b.ins().urem(x, y),
                        _ => unreachable!(),
                    };
                    slots::write(b, emitter.base, cache, op.dst, value);
                } else {
                    op.opcode = scalar_opcode(op.opcode);
                    assert!(!emitter.operation(b, op, pc, None));
                }
                #[cfg(test)]
                if exit.site == 0 {
                    mark_write(b, control.state, pc);
                }
            }
            for (counter, delta) in totals.iter_mut().zip([
                (r.end - r.start) as i64,
                -i64::from(r.cost),
                i64::from(r.cost),
                1,
            ]) {
                *counter = b.ins().iadd_imm_s(*counter, delta);
            }
            let term = plan.ops[r.end - 1];
            let args = arguments(totals);
            if term.opcode == BRANCH {
                let cond = slots::read(
                    b,
                    emitter.base,
                    emitter.values.as_ref(),
                    types::I32,
                    term.dst,
                );
                b.ins().brif(
                    cond,
                    target(term.lhs as usize),
                    &args,
                    target(term.rhs as usize),
                    &args,
                );
            } else {
                b.ins().jump(target(term.dst as usize), &args);
            }
        }
        b.switch_to_block(latch);
        #[cfg(test)]
        {
            let at = std::mem::offset_of!(RunState, batched) as u32;
            let n = load(b, control.state, types::I64, at);
            let n = b.ins().iadd_imm_s(n, 1);
            store(b, control.state, at, n);
        }
        let n = b.use_var(left);
        let n = b.ins().iadd_imm_s(n, -1);
        b.def_var(left, n);
        let args = arguments(counts(b, latch));
        b.ins().brif(n, head, &args, group, &args);
        b.switch_to_block(slow);
        b.ins().jump(resume, &arguments(initial));
        b.switch_to_block(resume);
        exit.counts = counts(b, resume);
    }
}

fn counter_block(b: &mut FunctionBuilder<'_>) -> Block {
    let block = b.create_block();
    for _ in 0..4 {
        b.append_block_param(block, types::I64);
    }
    block
}

fn counts(b: &FunctionBuilder<'_>, block: Block) -> [Value; 4] {
    std::array::from_fn(|i| b.block_params(block)[i])
}

// A region has at most MAX_REGION_BLOCKS nodes. Reject internal cycles,
// partial blocks and call markers before trying to analyze memory.
fn order<'a>(plan: &'a Plan, head: &'a RegionBlock, exit: usize) -> Option<Vec<&'a RegionBlock>> {
    let mut pending = vec![(head, false)];
    let mut active = Vec::new();
    let mut post: Vec<&RegionBlock> = Vec::new();
    let mut size = 0;
    let mut backedge = false;
    let mut branches = 0;
    while let Some((r, visited)) = pending.pop() {
        if visited {
            active.pop();
            post.push(r);
            continue;
        }
        if post.iter().any(|b| b.id == r.id) {
            continue;
        }
        size += r.end - r.start;
        if active.contains(&r.id)
            || size > MAX_BODY * 2
            || plan.calls.iter().any(|c| (r.start..r.end).contains(&c.pc))
        {
            return None;
        }
        active.push(r.id);
        pending.push((r, true));
        let term = plan.ops[r.end - 1];
        branches += usize::from(term.opcode == BRANCH);
        for id in successors(term)? {
            if id == head.id {
                backedge = true;
            } else if id != exit {
                let next = plan
                    .region
                    .iter()
                    .find(|r| r.id == id && r.first_instruction == 0)?;
                pending.push((next, false));
            }
        }
    }
    post.reverse();
    (backedge && branches > 1 && post.len() > 2).then_some(post)
}
