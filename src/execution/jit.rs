/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */

//! Shared baseline tier. No lifecycle work or native pointer enters Guest state.
use std::sync::{
    atomic::{AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering},
    mpsc::{sync_channel, SyncSender},
    Arc, OnceLock, Weak,
};

use super::{
    error::{GuestTrap, VmFault},
    frame::PreparedFrame,
    machine::InstructionFailure,
    prepared::{PreparedCode, RunBudget, RunEnd, SimpleRun},
};

#[cfg(feature = "jit-admission-diagnostics")]
mod admission;
mod lower;
mod queue;
mod resources;
use resources::{Denied, ProgramBudget, Reservation, Scope, MODULE_BYTES};
#[cfg(feature = "guest-benchmark")]
pub(crate) fn benchmark_ssa(enabled: bool) {
    lower::slots::benchmark_enabled(enabled);
}
#[cfg(feature = "guest-benchmark")]
pub(crate) fn benchmark_block_budget(enabled: bool) {
    lower::benchmark_block_budget(enabled);
}
pub(super) use lower::RunState;
const SLOTS: usize = 256;
const HOT: u32 = 64;
const MAX_OPS: usize = 128;
const EMPTY: usize = usize::MAX;
const COLD: u64 = 0;
const QUEUED: u64 = 1;
const FINISHED: u64 = 2;
const WAIT_GLOBAL: u64 = 3;
const WAIT_PROGRAM: u64 = 4;
const WAIT_QUEUE: u64 = 5;
static QUEUE: queue::Capacity = queue::Capacity::new();

#[derive(Debug)]
struct Slot {
    key: AtomicUsize,
    // One atomic word prevents a late cold visitor corrupting a waiting epoch.
    // [epoch/visits:32][unused:24][state:8]
    progress: AtomicU64,
    native: OnceLock<Arc<lower::CompiledRun>>,
    #[cfg(feature = "jit-admission-diagnostics")]
    first_request_ns: AtomicU64,
}

#[cfg(feature = "jit-diagnostics")]
pub(super) mod calls;
#[cfg(feature = "jit-diagnostics")]
pub(super) use calls::record_call;

#[derive(Debug)]
pub(super) struct JitState {
    receivers: [ReceiverProfile; 64],
    // Advisory cast-target samples only. No raw receiver or payload address.
    cast_sets: [AtomicU64; 64],
    slots: Box<[Slot]>,
    // A decision for each permanent slot, sampled once at its first hot
    // request. Slot progress may later reset when compilation is deferred.
    branch_order: [AtomicU8; SLOTS],
    budget: Arc<ProgramBudget>,
    // One Full event suppresses other entries of this program until queue progress.
    queue_blocked: AtomicU64,
    hits: AtomicU64,
    attempts: AtomicU64,
    compile_ns: AtomicU64,
    #[cfg(feature = "jit-admission-diagnostics")]
    admission: admission::Counters,
    failures: AtomicU64,
    #[cfg(feature = "jit-diagnostics")]
    exits: [AtomicU64; 6],
    #[cfg(feature = "jit-diagnostics")]
    calls: std::sync::Mutex<std::collections::BTreeMap<(usize, usize, usize), u64>>,
}

impl Default for JitState {
    fn default() -> Self {
        Self {
            receivers: std::array::from_fn(|_| ReceiverProfile::default()),
            cast_sets: std::array::from_fn(|_| AtomicU64::new(0)),
            branch_order: std::array::from_fn(|_| AtomicU8::new(0)),
            slots: (0..SLOTS)
                .map(|_| Slot {
                    key: AtomicUsize::new(EMPTY),
                    progress: AtomicU64::new(COLD),
                    native: OnceLock::new(),
                    #[cfg(feature = "jit-admission-diagnostics")]
                    first_request_ns: AtomicU64::new(0),
                })
                .collect(),
            budget: Arc::new(ProgramBudget::default()),
            queue_blocked: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            attempts: AtomicU64::new(0),
            compile_ns: AtomicU64::new(0),
            #[cfg(feature = "jit-admission-diagnostics")]
            admission: Default::default(),
            failures: AtomicU64::new(0),
            #[cfg(feature = "jit-diagnostics")]
            exits: std::array::from_fn(|_| AtomicU64::new(0)),
            #[cfg(feature = "jit-diagnostics")]
            calls: Default::default(),
        }
    }
}

// The site key and its first type are claimed together and never replaced.
// Two more type IDs fit in a second word. Samples are advisory, so a
// concurrent compiler seeing a shorter list only loses coverage.
#[derive(Debug)]
struct ReceiverProfile {
    first: AtomicU64,
    extra: AtomicU64,
}

impl Default for ReceiverProfile {
    fn default() -> Self {
        Self {
            first: AtomicU64::new(u64::MAX),
            extra: AtomicU64::new(u64::MAX),
        }
    }
}

impl JitState {
    // The high half identifies the cast target. The low half is a
    // conservative lower bound on distinct receivers, bucketed by hash.
    // Neither a hash collision nor a table collision can inflate the count.
    // Only the interpreter samples. Generated code never consults this table.
    pub(super) fn observe_cast(&self, ty: u32, receiver: u32) {
        let slot = &self.cast_sets[ty as usize % self.cast_sets.len()];
        let hash = receiver.wrapping_mul(0x9e37_79b9);
        let bucket = ((hash >> 16) ^ (hash >> 27)) & 31;
        let bit = 1u64 << bucket;
        let sample = (u64::from(ty) << 32) | bit;
        let mut old = slot.load(Ordering::Relaxed);
        loop {
            if old != 0 && ((old >> 32) as u32 != ty || old & bit != 0 || Self::diverse(old)) {
                break;
            }
            match slot.compare_exchange_weak(
                old,
                old | sample,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(seen) => old = seen,
            }
        }
    }

    fn diverse(sample: u64) -> bool {
        // Small working sets already fit the single-receiver fast paths.
        (sample as u32).count_ones() >= 12
    }

    fn diverse_cast(&self, ty: u32) -> bool {
        let sample = self.cast_sets[ty as usize % self.cast_sets.len()].load(Ordering::Relaxed);
        (sample >> 32) as u32 == ty && Self::diverse(sample)
    }

    pub(super) fn observe_receiver(&self, pc: usize, ty: u32) {
        let Ok(site) = u32::try_from(pc) else { return };
        if site == u32::MAX || ty == u32::MAX {
            return;
        }
        let slot = &self.receivers[pc % self.receivers.len()];
        let sample = (u64::from(site) << 32) | u64::from(ty);
        let mut seen = slot.first.load(Ordering::Relaxed);
        if seen == u64::MAX {
            match slot
                .first
                .compare_exchange(seen, sample, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return,
                Err(winner) => seen = winner,
            }
        }
        if seen >> 32 != u64::from(site) || seen as u32 == ty {
            return;
        }
        let mut pair = slot.extra.load(Ordering::Relaxed);
        loop {
            let second = pair as u32;
            if second == ty || pair >> 32 != u64::from(u32::MAX) {
                return;
            }
            let next = if second == u32::MAX {
                (u64::from(u32::MAX) << 32) | u64::from(ty)
            } else {
                (u64::from(ty) << 32) | u64::from(second)
            };
            match slot
                .extra
                .compare_exchange(pair, next, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return,
                Err(winner) => pair = winner,
            }
        }
    }

    fn receiver_hints(&self, pc: usize) -> [Option<u32>; 3] {
        let slot = &self.receivers[pc % self.receivers.len()];
        let first = slot.first.load(Ordering::Relaxed);
        if first >> 32 != pc as u64 {
            return [None; 3];
        }
        let pair = slot.extra.load(Ordering::Relaxed);
        [first as u32, pair as u32, (pair >> 32) as u32].map(|ty| (ty != u32::MAX).then_some(ty))
    }

    // Reading a hint must never claim a slot or update execution counters.
    fn known_slot(&self, key: usize) -> Option<usize> {
        let home = slot_index(key);
        [home, (home + 1) % SLOTS]
            .into_iter()
            .find(|&i| self.slots[i].key.load(Ordering::Acquire) == key)
    }

    fn warmup_visits(&self, key: usize) -> Option<u32> {
        let index = self.known_slot(key)?;
        let progress = self.slots[index].progress.load(Ordering::Relaxed);
        // Waiting slots contain epochs, not visit counts.
        Some(if progress & 0xff == COLD {
            (progress >> 32) as u32
        } else {
            HOT
        })
    }

    const TRUE_FIRST: u8 = 1;
    const FALSE_FIRST: u8 = 2;

    // Freeze the decision before queue or budget deferral can reset visit
    // counts. Overlapping regions should favor the same side of a branch.
    fn remember_branch_order(&self, image: &super::image::ExecutionImage, id: usize, index: usize) {
        let hint = &self.branch_order[index];
        if hint.load(Ordering::Relaxed) != 0 {
            return;
        }
        let Some(block) = image.block(id) else { return };
        let Some(last) = image
            .code()
            .operation(block.code_start + block.instruction_count - 1)
        else {
            return;
        };
        if last.opcode == super::prepared::BRANCH {
            let swap = self.skewed_visits(image, last.lhs as usize, last.rhs as usize);
            hint.store(
                if swap {
                    Self::FALSE_FIRST
                } else {
                    Self::TRUE_FIRST
                },
                Ordering::Relaxed,
            );
        }
    }

    fn prefer_false(
        &self,
        image: &super::image::ExecutionImage,
        start: usize,
        yes: usize,
        no: usize,
    ) -> bool {
        match self
            .known_slot(start)
            .map(|i| self.branch_order[i].load(Ordering::Relaxed))
        {
            Some(Self::FALSE_FIRST) => true,
            Some(Self::TRUE_FIRST) => false,
            _ => self.skewed_visits(image, yes, no),
        }
    }

    // Counts are shared across incoming edges. Require a clear bias and
    // samples from both sides before changing the default traversal order.
    fn skewed_visits(&self, image: &super::image::ExecutionImage, yes: usize, no: usize) -> bool {
        let visits = |id| {
            let block = image.block(id)?;
            // A leading call first reaches the JIT on its continuation.
            let key = (block.code_start..block.code_start + block.instruction_count.min(MAX_OPS))
                .find(|&pc| image.code().operation(pc).is_some_and(|op| op.opcode != 0))?;
            self.warmup_visits(key)
        };
        matches!((visits(yes), visits(no)), (Some(a), Some(b)) if b >= HOT / 2 && b >= 4 * a)
    }

    // Keys are permanent. A racing producer either finds its own key or
    // observes the winner before trying the same bounded alternate slot.
    #[inline]
    fn claim(&self, key: usize) -> Option<usize> {
        let home = slot_index(key);
        for index in [home, (home + 1) % SLOTS] {
            let slot = &self.slots[index];
            let seen = slot.key.load(Ordering::Acquire);
            let claimed = if seen == EMPTY {
                match slot
                    .key
                    .compare_exchange(EMPTY, key, Ordering::AcqRel, Ordering::Acquire)
                {
                    Ok(_) => key,
                    Err(winner) => winner,
                }
            } else {
                seen
            };
            if claimed == key {
                return Some(index);
            }
        }
        None
    }

    fn defer_for_queue(&self, slot: &Slot, queue: &AtomicU32) -> bool {
        let before = self.queue_blocked.load(Ordering::Acquire);
        if before == 0 {
            return false;
        }
        let epoch = (before - 1) as u32;
        if queue.load(Ordering::Acquire) != epoch {
            let _ =
                self.queue_blocked
                    .compare_exchange(before, 0, Ordering::AcqRel, Ordering::Acquire);
            return false;
        }
        slot.retry_queue(epoch);
        #[cfg(feature = "jit-admission-diagnostics")]
        self.admission
            .queue_deferred
            .fetch_add(1, Ordering::Relaxed);
        true
    }
    #[inline]
    fn record_native(&self, attempts: u64) {
        // Hot telemetry is diagnostic work. Updating one shared cache line on
        // every native exit serializes otherwise independent execution workers.
        #[cfg(any(test, feature = "jit-telemetry"))]
        {
            self.hits.fetch_add(1, Ordering::Relaxed);
            self.attempts.fetch_add(attempts, Ordering::Relaxed);
        }
        #[cfg(not(any(test, feature = "jit-telemetry")))]
        let _ = attempts;
    }
}

impl Slot {
    fn status(&self) -> u64 {
        self.progress.load(Ordering::Acquire) & 0xff
    }

    fn try_queue(&self, budget: &ProgramBudget, queue: &AtomicU32) -> bool {
        let before = self.progress.load(Ordering::Acquire);
        let state = before & 0xff;
        let counter = (before >> 32) as u32;
        let after = match state {
            COLD => {
                let visits = counter + 1;
                if visits < HOT {
                    (u64::from(visits) << 32) | COLD
                } else {
                    QUEUED
                }
            }
            WAIT_GLOBAL | WAIT_PROGRAM => {
                let scope = if state == WAIT_GLOBAL {
                    Scope::Global
                } else {
                    Scope::Program
                };
                if budget.epoch(scope) == counter {
                    return false;
                }
                COLD
            }
            WAIT_QUEUE => {
                if queue.load(Ordering::Acquire) == counter {
                    return false;
                }
                // This slot was already hot; a dequeue makes it eligible again.
                QUEUED
            }
            _ => return false,
        };
        self.progress
            .compare_exchange(before, after, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            && after & 0xff == QUEUED
    }

    fn defer(&self, denied: Denied) {
        let state = match denied.scope {
            Scope::Global => WAIT_GLOBAL,
            Scope::Program => WAIT_PROGRAM,
        };
        self.progress
            .store((u64::from(denied.epoch) << 32) | state, Ordering::Release);
    }

    fn retry_queue(&self, epoch: u32) {
        // Capture before try_send so a dequeue racing ahead of this store is observed.
        self.progress
            .store((u64::from(epoch) << 32) | WAIT_QUEUE, Ordering::Release);
    }
}

struct Job {
    owner: Weak<JitState>,
    slot: usize,
    plan: lower::Plan,
    reservation: Reservation,
    queue_permit: queue::Permit<'static>,
    #[cfg(feature = "jit-admission-diagnostics")]
    queued_ns: u64,
    #[cfg(feature = "jit-admission-diagnostics")]
    requested_ns: u64,
}

fn compiler() -> Option<&'static SyncSender<Job>> {
    static COMPILER: OnceLock<Option<SyncSender<Job>>> = OnceLock::new();
    COMPILER
        .get_or_init(|| {
            let (sender, receiver) = sync_channel::<Job>(queue::CAPACITY);
            std::thread::Builder::new()
                .name("compukter-jit".into())
                .spawn(move || {
                    while let Ok(job) = receiver.recv() {
                        // Receiving returns capacity before compilation, including canceled owners.
                        drop(job.queue_permit);
                        if job.owner.strong_count() == 0 {
                            #[cfg(feature = "jit-admission-diagnostics")]
                            admission::CANCELED.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        #[cfg(feature = "jit-admission-diagnostics")]
                        let start_ns = admission::now();
                        #[cfg(feature = "jit-admission-diagnostics")]
                        let cpu_start = admission::cpu_ns();
                        let start = std::time::Instant::now();
                        let result = compile_guarded(job.plan, job.reservation);
                        #[cfg(feature = "jit-admission-diagnostics")]
                        let cpu_elapsed = admission::cpu_ns().saturating_sub(cpu_start);
                        // Do not pin an otherwise dead program during compilation.
                        if let Some(owner) = job.owner.upgrade() {
                            #[cfg(feature = "jit-admission-diagnostics")]
                            {
                                let c = &owner.admission;
                                c.started.fetch_add(1, Ordering::Relaxed);
                                let wait = start_ns.saturating_sub(job.queued_ns);
                                c.queue_wait_ns.fetch_add(wait, Ordering::Relaxed);
                                c.queue_wait_max_ns.fetch_max(wait, Ordering::Relaxed);
                                c.compile_cpu_ns.fetch_add(cpu_elapsed, Ordering::Relaxed);
                            }
                            owner.compile_ns.fetch_add(
                                start.elapsed().as_nanos().min(u64::MAX as u128) as u64,
                                Ordering::Relaxed,
                            );
                            match result {
                                Ok(run) => {
                                    let _ = owner.slots[job.slot].native.set(Arc::new(run));
                                    #[cfg(feature = "jit-admission-diagnostics")]
                                    {
                                        let now = admission::now();
                                        let c = &owner.admission;
                                        c.published.fetch_add(1, Ordering::Relaxed);
                                        let wait = now.saturating_sub(job.requested_ns);
                                        c.request_wait_ns.fetch_add(wait, Ordering::Relaxed);
                                        c.request_wait_max_ns.fetch_max(wait, Ordering::Relaxed);
                                        let _ = c.first_published_ns.compare_exchange(
                                            0,
                                            now,
                                            Ordering::Relaxed,
                                            Ordering::Relaxed,
                                        );
                                    }
                                }
                                Err(_) => {
                                    owner.failures.fetch_add(1, Ordering::Relaxed);
                                }
                            }
                            owner.slots[job.slot]
                                .progress
                                .store(FINISHED, Ordering::Release);
                        } else {
                            #[cfg(feature = "jit-admission-diagnostics")]
                            admission::CANCELED.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                })
                .ok()
                .map(|_| sender)
        })
        .as_ref()
}

/// Experimental eager preparation for an isolated benchmark process. Build
/// before publishing the shared table. Empty and denied slots stay interpreted
/// for the entire run, so no compilation can leak into timed Guest execution.
#[cfg(any(test, feature = "guest-benchmark"))]
pub(super) fn precompile(image: &super::image::ExecutionImage) {
    image.code().jit.get_or_init(|| {
        let owner = Arc::new(JitState::default());
        let start = std::time::Instant::now();
        for slot in &owner.slots {
            slot.progress.store(FINISHED, Ordering::Relaxed);
        }
        // Bound planning work even for large programs with no supported code.
        for index in 0..SLOTS {
            let Some(block) = image.block(index) else {
                break;
            };
            let key = block.code_start;

            let Ok(reservation) = Reservation::try_acquire(owner.budget.clone()) else {
                break;
            };
            let Some(plan) = lower::Plan::region(image, index)
                .or_else(|| lower::Plan::read(image.code(), key, block.instruction_count))
            else {
                continue;
            };
            let Some(index) = owner.claim(key) else {
                continue;
            };
            let slot = &owner.slots[index];
            match compile_guarded(plan, reservation) {
                Ok(run) => {
                    slot.native.set(Arc::new(run)).unwrap();
                }
                Err(_) => {
                    owner.failures.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        owner.compile_ns.store(
            start.elapsed().as_nanos().min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
        owner
    });
}

fn compile_guarded(
    plan: lower::Plan,
    reservation: Reservation,
) -> Result<lower::CompiledRun, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        lower::compile(plan, reservation)
    }))
    .unwrap_or_else(|_| Err("compiler panicked".into()))
}

fn slot_index(key: usize) -> usize {
    // Mix high bits as block starts need not be uniformly distributed.
    let mixed = (key as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (mixed ^ (mixed >> 32)) as usize % SLOTS
}

pub(super) struct Location {
    pub block: Option<usize>,
    pub code_start: usize,
    pub instruction: usize,
    pub block_len: usize,
}

pub(super) struct HeapAccess<'a> {
    pub image: &'a super::image::ExecutionImage,
    pub heap: &'a mut super::heap::Heap,
}

pub(super) fn try_execute<'a, 'code>(
    code: &'code PreparedCode,
    windows: impl FnOnce(u32, usize) -> Option<(PreparedFrame<'a>, Option<PreparedFrame<'a>>)>,
    location: Location,
    budget: &RunBudget,
    heap: Option<HeapAccess<'_>>,
    region_state: impl FnOnce() -> Option<RunState>,
) -> Option<Execution<'code>> {
    let Location {
        block,
        code_start,
        instruction,
        block_len,
    } = location;
    if budget.limit == 0 || budget.headroom == 0 {
        return None;
    }
    let key = code_start.checked_add(instruction)?;
    let owner = code.jit.get_or_init(|| Arc::new(JitState::default()));
    let index = owner.claim(key)?;
    let slot = &owner.slots[index];
    if let Some(native) = slot.native.get() {
        let (mut window, spare) = windows(native.spare_bytes, native.depth)?;
        let frame = &mut window;
        if native.is_region() {
            if frame.jit_bytes().len() < native.required_bytes as usize {
                return None;
            }
            let state = region_state()?;
            let heap = heap?;
            #[cfg(feature = "jit-diagnostics")]
            let image = heap.image;
            let execution = native.execute_with_spare(
                frame,
                HeapAccess {
                    image: heap.image,
                    heap: &mut *heap.heap,
                },
                state,
                spare,
            );
            let path = if execution.site == 0 {
                &[][..]
            } else {
                &native.sites[execution.site - 1][..]
            };
            let native_attempts = execution.native_attempts;
            let result = execution.finish(frame, heap);
            #[cfg(feature = "jit-diagnostics")]
            {
                let category = if result.failure.is_some() {
                    4
                } else if result.exhausted {
                    5
                } else {
                    let block = image
                        .block(result.state.block as usize)
                        .expect("verified region exit");
                    if result.state.instruction as usize >= block.instruction_count {
                        1
                    } else if code
                        .operation(block.code_start + result.state.instruction as usize)
                        .is_some_and(|op| op.opcode == 0)
                    {
                        2
                    } else {
                        3
                    }
                };
                owner.exits[category].fetch_add(1, Ordering::Relaxed);
            }
            owner.record_native(native_attempts);
            return Some(Execution::Region(result, path));
        }
        if native.len > block_len.checked_sub(instruction)?
            || native.len as u64 > budget.limit.min(budget.headroom)
            || frame.jit_bytes().len() < native.required_bytes as usize
        {
            return None;
        }
        // This borrow keeps the program, slot and executable module alive through the call.
        let result = native.execute(frame, instruction, heap);
        #[cfg(feature = "jit-diagnostics")]
        {
            // [branch, end-of-block, unsupported lifecycle, supported suffix, failure].
            let category = match &result.end {
                RunEnd::Branch(_) => 0,
                RunEnd::Boundary if result.instruction >= block_len => 1,
                RunEnd::Boundary
                    if code
                        .operation(code_start + result.instruction)
                        .is_some_and(|op| op.opcode == 0) =>
                {
                    2
                }
                RunEnd::Boundary => 3,
                RunEnd::Failure(_) => 4,
            };
            owner.exits[category].fetch_add(1, Ordering::Relaxed);
        }
        owner.record_native(result.attempts);
        return Some(Execution::Prefix(result));
    }
    if !slot.try_queue(&owner.budget, &QUEUE.epoch) {
        return None;
    }
    request_compile(
        code,
        owner,
        index,
        key,
        Location {
            block,
            code_start,
            instruction,
            block_len,
        },
        heap.as_ref().map(|access| access.image),
    );
    None
}

#[cold]
#[inline(never)]
fn request_compile(
    code: &PreparedCode,
    owner: &Arc<JitState>,
    index: usize,
    key: usize,
    location: Location,
    image: Option<&super::image::ExecutionImage>,
) {
    let Location {
        block,
        instruction,
        block_len,
        ..
    } = location;
    let slot = &owner.slots[index];
    if instruction == 0 {
        if let (Some(image), Some(id)) = (image, block) {
            owner.remember_branch_order(image, id, index);
        }
    }
    #[cfg(feature = "jit-admission-diagnostics")]
    {
        let now = admission::now();
        owner.admission.requests.fetch_add(1, Ordering::Relaxed);
        let _ =
            slot.first_request_ns
                .compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
        let _ = owner.admission.first_requested_ns.compare_exchange(
            0,
            now,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }
    if owner.defer_for_queue(slot, &QUEUE.epoch) {
        return;
    }
    let reservation = match Reservation::try_acquire(owner.budget.clone()) {
        Ok(reservation) => reservation,
        Err(denied) => {
            #[cfg(feature = "jit-admission-diagnostics")]
            match denied.scope {
                Scope::Global => &owner.admission.denied_global,
                Scope::Program => &owner.admission.denied_program,
            }
            .fetch_add(1, Ordering::Relaxed);
            slot.defer(denied);
            return;
        }
    };
    // Serialize the pressure check with this program's one pending reservation.
    // A producer may have read the old gate before the preceding Full published it.
    if owner.defer_for_queue(slot, &QUEUE.epoch) {
        return;
    }
    let queue_permit = match QUEUE.reserve() {
        Ok(permit) => permit,
        Err(epoch) => {
            #[cfg(feature = "jit-admission-diagnostics")]
            owner.admission.queue_full.fetch_add(1, Ordering::Relaxed);
            owner
                .queue_blocked
                .store(u64::from(epoch) + 1, Ordering::Release);
            slot.retry_queue(epoch);
            return;
        }
    };
    let plan = block
        .and_then(|block| {
            image.and_then(|image| lower::Plan::region_from(image, block, instruction))
        })
        .or_else(|| lower::Plan::read(code, key, block_len.saturating_sub(instruction)));
    #[cfg(feature = "jit-admission-diagnostics")]
    if plan.is_none() {
        owner.admission.unsupported.fetch_add(1, Ordering::Relaxed);
    }
    let submitted = plan.and_then(|plan| {
        let epoch = QUEUE.epoch.load(Ordering::Acquire);
        Some((
            epoch,
            compiler()?.try_send(Job {
                owner: Arc::downgrade(owner),
                slot: index,
                plan,
                reservation,
                queue_permit,
                #[cfg(feature = "jit-admission-diagnostics")]
                queued_ns: admission::now(),
                #[cfg(feature = "jit-admission-diagnostics")]
                requested_ns: slot.first_request_ns.load(Ordering::Relaxed),
            }),
        ))
    });
    match submitted {
        Some((_, Ok(()))) => {
            #[cfg(feature = "jit-admission-diagnostics")]
            owner.admission.submitted.fetch_add(1, Ordering::Relaxed);
        }
        Some((epoch, Err(std::sync::mpsc::TrySendError::Full(job)))) => {
            #[cfg(feature = "jit-admission-diagnostics")]
            {
                owner.admission.queue_full.fetch_add(1, Ordering::Relaxed);
                owner.admission.channel_full.fetch_add(1, Ordering::Relaxed);
            }
            // Publish shared pressure before releasing the pending reservation.
            owner
                .queue_blocked
                .store(u64::from(epoch) + 1, Ordering::Release);
            slot.retry_queue(epoch);
            drop(job);
        }
        _ => slot.progress.store(FINISHED, Ordering::Release),
    }
}

#[cfg(all(feature = "jit-admission-diagnostics", feature = "guest-benchmark"))]
pub(crate) fn admission_header() -> &'static str {
    admission::Snapshot::header()
}

#[cfg(all(feature = "jit-admission-diagnostics", feature = "guest-benchmark"))]
pub(crate) fn canceled_jobs() -> u64 {
    admission::CANCELED.load(Ordering::Relaxed)
}

pub(super) enum Execution<'code> {
    Prefix(SimpleRun),
    Region(lower::RegionRun, &'code [super::machine::Frame]),
}

#[cfg(feature = "guest-benchmark")]
pub(crate) fn benchmark_quiet_passes() -> u32 {
    HOT + 1
}

#[cfg(feature = "guest-benchmark")]
pub(crate) fn benchmark_resources() -> (usize, usize, usize) {
    let (usage, _) = ProgramBudget::default().usage();
    (usage.modules, usage.bytes, usage.pending)
}

#[cfg(feature = "guest-benchmark")]
pub(crate) fn benchmark_queue_permits() -> usize {
    QUEUE.used()
}

/// Benchmark telemetry is shared per program, not retained per machine.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Statistics {
    #[cfg(feature = "jit-admission-diagnostics")]
    pub admission: admission::Snapshot,
    pub tracked: usize,
    pub compiled: usize,
    pub regions: usize,
    pub pending: usize,
    #[cfg(feature = "guest-benchmark")]
    pub wait_global: usize,
    #[cfg(feature = "guest-benchmark")]
    pub wait_program: usize,
    #[cfg(feature = "guest-benchmark")]
    pub queue_delayed: usize,
    #[cfg(feature = "guest-benchmark")]
    pub queue_retry_visits: u64,
    #[cfg(feature = "guest-benchmark")]
    pub reserved_bytes: usize,
    #[cfg(feature = "guest-benchmark")]
    pub admission_epoch: u32,
    pub code_bytes: usize,
    pub mapped_bytes: usize,
    pub hot_telemetry: bool,
    pub hits: u64,
    pub attempts: u64,
    pub compile_ns: u64,
    pub failures: u64,
    pub state_bytes: usize,
    #[cfg(feature = "jit-diagnostics")]
    pub exits: [u64; 6],
}
pub(super) fn statistics(code: &PreparedCode) -> Statistics {
    let Some(owner) = code.jit.get() else {
        return Statistics::default();
    };
    let mut result = Statistics {
        #[cfg(feature = "jit-admission-diagnostics")]
        admission: owner.admission.snapshot(),
        #[cfg(feature = "jit-diagnostics")]
        exits: std::array::from_fn(|i| owner.exits[i].load(Ordering::Relaxed)),
        hot_telemetry: cfg!(any(test, feature = "jit-telemetry")),
        hits: owner.hits.load(Ordering::Relaxed),
        attempts: owner.attempts.load(Ordering::Relaxed),
        compile_ns: owner.compile_ns.load(Ordering::Relaxed),
        failures: owner.failures.load(Ordering::Relaxed),
        state_bytes: std::mem::size_of::<JitState>()
            + SLOTS * std::mem::size_of::<Slot>()
            + std::mem::size_of::<ProgramBudget>(),
        ..Statistics::default()
    };
    #[cfg(feature = "guest-benchmark")]
    {
        result.reserved_bytes = owner.budget.usage().1.bytes;
        result.admission_epoch = owner.budget.epoch(Scope::Program);
    }
    for slot in &owner.slots {
        result.tracked += usize::from(slot.key.load(Ordering::Relaxed) != EMPTY);
        let status = slot.status();
        result.pending += usize::from(status == QUEUED);
        #[cfg(feature = "guest-benchmark")]
        {
            result.wait_global += usize::from(status == WAIT_GLOBAL);
            result.wait_program += usize::from(status == WAIT_PROGRAM);
            result.queue_delayed += usize::from(status == WAIT_QUEUE);
        }
        if let Some(native) = slot.native.get() {
            result.compiled += 1;
            result.regions += usize::from(native.is_region());
            result.code_bytes += native.code_bytes;
            result.mapped_bytes += native.mapped_bytes;
        }
    }
    result
}

#[cfg(test)]
mod tests;
