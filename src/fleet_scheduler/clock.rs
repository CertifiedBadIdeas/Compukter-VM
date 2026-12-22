/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */

use super::*;

/// Members are supplied in stable computer-ID order. A timer or pending effect
/// can require a frame even when no Guest instruction credit was requested.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockMember {
    pub machine: u64,
    pub demand: bool,
    pub receipt: bool,
    pub gated: bool,
}

/// Independent instruction and optional Guest cost limits for a fleet tick.
#[derive(Clone, Copy)]
pub struct ClockLimits {
    pub instructions: u32,
    pub capacity: u64,
    pub fuel: Option<u32>,
}

#[derive(Clone, Copy)]
struct LaneMember {
    member: ClockMember,
    rank: u32,
}

struct Roster {
    lanes: Vec<Arc<[LaneMember]>>,
    demand: u32,
}

impl Roster {
    fn new(members: &[ClockMember], owners: &Owners, workers: usize) -> Result<Self, SubmitError> {
        if members.len() > 4096 {
            return Err(SubmitError::Capacity);
        }
        let mut seen = HashSet::with_capacity(members.len());
        let mut lanes = vec![Vec::new(); workers];
        let mut demand = 0;
        for &member in members {
            let lane = *owners
                .lanes
                .get(&member.machine)
                .ok_or(SubmitError::UnknownMachine)?;
            if owners.closing.contains_key(&member.machine) || !seen.insert(member.machine) {
                return Err(SubmitError::InvalidInput);
            }
            lanes[lane].push(LaneMember {
                member,
                rank: demand,
            });
            demand += u32::from(member.demand);
        }
        Ok(Self {
            lanes: lanes.into_iter().map(Arc::from).collect(),
            demand,
        })
    }
}

/// A worker holds only the latest game tick. The cursor borrows its immutable
/// lane roster, so advancing a stable fleet does not allocate per computer.
pub(super) struct LaneClock {
    members: Arc<[LaneMember]>,
    first: usize,
    cursor: usize,
    deferred: Vec<LaneMember>,
    cancelled: HashSet<u64>,
    receipts: usize,
    unissued: u64,
    /// Number of ordinary commands accepted before publication of this tick.
    pub(super) prefix: usize,
    pub(super) tick: u64,
    pub(super) time: Duration,
    deadline: Instant,
    allocation: Allocation,
    fuel: Option<u32>,
}

#[derive(Clone, Copy)]
struct Allocation {
    count: u32,
    common: u32,
    extra: u32,
    first: u32,
}

impl Allocation {
    fn new(tick: u64, count: u32, cap: u32, capacity: u64) -> Self {
        let reserved = capacity.min(u64::from(count) * u64::from(cap));
        let divisor = u64::from(count.max(1));
        Self {
            count,
            common: (reserved / divisor) as u32,
            extra: (reserved % divisor) as u32,
            first: (tick % divisor) as u32,
        }
    }

    fn credit(self, entry: LaneMember) -> u32 {
        if !entry.member.demand {
            return 0;
        }
        let distance = (entry.rank + self.count - self.first) % self.count;
        self.common + u32::from(distance < self.extra)
    }
}

impl LaneClock {
    // The logical offset counts visited entries, independent of the physical start
    // of this turn. Cancellation and dispatch must see the same unvisited suffix.
    fn member_at(&self, offset: usize) -> LaneMember {
        self.members[(self.first + offset) % self.members.len()]
    }

    pub(super) fn cancel(&mut self, machine: u64) {
        if let Some(position) = self
            .deferred
            .iter()
            .position(|e| e.member.machine == machine)
        {
            self.receipts -= usize::from(self.deferred.remove(position).member.receipt);
        } else if let Some(entry) = (self.cursor..self.members.len())
            .map(|offset| self.member_at(offset))
            .find(|e| e.member.machine == machine)
        {
            if self.cancelled.insert(machine) {
                self.receipts -= usize::from(entry.member.receipt);
            }
        }
    }

    pub(super) fn eligible(&self, blocked: impl Fn(ClockMember) -> bool) -> bool {
        self.cursor < self.members.len() || self.deferred.iter().any(|entry| !blocked(entry.member))
    }

    pub(super) fn next(&mut self, blocked: impl Fn(ClockMember) -> bool) -> Option<QueuedCommand> {
        let entry = loop {
            if self.cursor < self.members.len() {
                let entry = self.member_at(self.cursor);
                self.cursor += 1;
                if self.cancelled.remove(&entry.member.machine) {
                    continue;
                }
                if !blocked(entry.member) {
                    break entry;
                }
                self.deferred.push(entry);
            } else {
                let index = self
                    .deferred
                    .iter()
                    .position(|entry| !blocked(entry.member))?;
                break self.deferred.remove(index);
            }
        };
        let credit = self.allocation.credit(entry);
        self.receipts -= usize::from(entry.member.receipt);
        self.unissued -= u64::from(credit);
        Some(QueuedCommand {
            command: Command::Tick {
                machine: entry.member.machine,
                tick: self.tick,
                retirements: credit,
                deadline: Some(self.deadline),
                frame: Some(FrameGrant {
                    execution_time: self.time,
                    fuel: self.fuel,
                    quiet: !entry.member.receipt,
                }),
            },
            _memory: None,
        })
    }
}

#[derive(Default)]
pub(super) struct FleetClock {
    roster: Option<Roster>,
    pub(super) tick: Option<u64>,
    pub(super) individual: bool,
}

impl FleetClock {
    pub(super) fn closing(&mut self, machine: u64) {
        if self.roster.as_ref().is_some_and(|roster| {
            roster
                .lanes
                .iter()
                .any(|lane| lane.iter().any(|entry| entry.member.machine == machine))
        }) {
            self.roster = None;
        }
    }
}

impl FleetScheduler {
    /// Ordered after the effects that the host admitted for this computer.
    pub fn release_clock_member(&self, machine: u64, tick: u64) -> Result<(), SubmitError> {
        self.send(machine, Command::ClockReady { machine, tick })
    }

    /// Publishes an inclusive per-computer limit and one global capacity. A
    /// replacement roster is borrowed only for this call. None reuses the last
    /// accepted roster. Late and repeated ticks cannot replenish either budget.
    pub fn publish_tick(
        &self,
        tick: u64,
        cap: u32,
        capacity: u64,
        time: Duration,
        deadline: Instant,
        members: Option<&[ClockMember]>,
    ) -> Result<(), SubmitError> {
        self.publish_metered_tick(
            tick,
            ClockLimits {
                instructions: cap,
                capacity,
                fuel: None,
            },
            time,
            deadline,
            members,
        )
    }

    pub fn publish_metered_tick(
        &self,
        tick: u64,
        limits: ClockLimits,
        time: Duration,
        deadline: Instant,
        members: Option<&[ClockMember]>,
    ) -> Result<(), SubmitError> {
        let ClockLimits {
            instructions: cap,
            capacity,
            fuel,
        } = limits;
        if self.policy != ExecutionPolicy::AutonomousFrames
            || cap == 0
            || fuel.is_some_and(|units| units < self.slice_budget)
        {
            return Err(SubmitError::InvalidInput);
        }
        let mut owners = self.owners.lock().unwrap_or_else(|e| e.into_inner());
        if owners.clock.individual || owners.clock.tick.is_some_and(|last| tick <= last) {
            return Err(SubmitError::InvalidInput);
        }
        if self.stopped.load(Ordering::Acquire) || self.workers.iter().any(|w| w.is_finished()) {
            return Err(SubmitError::Closed);
        }
        let mut lanes: Vec<_> = self
            .lanes
            .iter()
            .map(|lane| lane.lock().unwrap_or_else(|e| e.into_inner()))
            .collect();
        // An explicitly requested observation carries a completion obligation.
        // Admission is atomic across lanes and never overwrites such an obligation.
        if lanes
            .iter()
            .any(|lane| lane.clock.as_ref().is_some_and(|clock| clock.receipts > 0))
        {
            return Err(SubmitError::Full);
        }
        if let Some(members) = members {
            owners.clock.roster = Some(Roster::new(members, &owners, self.lanes.len())?);
        }
        let roster = owners
            .clock
            .roster
            .as_ref()
            .ok_or(SubmitError::InvalidInput)?;
        let allocation = Allocation::new(tick, roster.demand, cap, capacity);
        let mut wake = 0u64;
        for (index, (mailbox, members)) in lanes.iter_mut().zip(&roster.lanes).enumerate() {
            if let Some(old) = &mailbox.clock {
                self.metrics
                    .unused
                    .fetch_add(old.unissued, Ordering::Relaxed);
                if !old.members.is_empty() {
                    wake |= 1u64 << index;
                }
            }
            if !members.is_empty() {
                wake |= 1u64 << index;
            }
            // Rotate by accepted publications, even if game ticks skip or a roster
            // is resubmitted. A slow worker may only get through its first slice.
            let first = mailbox
                .clock
                .as_ref()
                .map_or(0, |old| (old.first + 1) % members.len().max(1));
            mailbox.clock = Some(LaneClock {
                first,
                members: Arc::clone(members),
                cursor: 0,
                deferred: Vec::new(),
                cancelled: HashSet::new(),
                receipts: members.iter().filter(|e| e.member.receipt).count(),
                unissued: members
                    .iter()
                    .map(|e| u64::from(allocation.credit(*e)))
                    .sum(),
                prefix: mailbox.commands.len(),
                tick,
                time,
                deadline,
                allocation,
                fuel,
            });
        }
        drop(lanes);
        for (index, worker) in self.workers.iter().enumerate() {
            if wake & (1u64 << index) != 0 {
                worker.thread().unpark();
            }
        }
        owners.clock.tick = Some(tick);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_after_rotation_only_releases_outstanding_receipts() {
        let members = [0, 1, 2].map(|rank| LaneMember {
            rank,
            member: ClockMember {
                machine: rank.into(),
                demand: true,
                receipt: true,
                gated: false,
            },
        });
        let mut clock = LaneClock {
            members: Arc::from(members),
            first: 2,
            cursor: 0,
            deferred: Vec::new(),
            cancelled: HashSet::new(),
            receipts: 3,
            unissued: 3,
            prefix: 0,
            tick: 2,
            time: Duration::from_secs(1),
            deadline: Instant::now(),
            fuel: None,
            allocation: Allocation::new(2, 3, 1, 3),
        };
        assert_eq!(clock.next(|_| false).unwrap().command.machine(), 2);
        clock.cancel(2);
        assert_eq!(clock.receipts, 2);
        clock.cancel(0);
        clock.cancel(0);
        assert_eq!(clock.receipts, 1);
        assert_eq!(clock.next(|_| false).unwrap().command.machine(), 1);
        assert!(clock.next(|_| false).is_none());
        assert_eq!(clock.receipts, 0);
    }

    #[test]
    fn large_caps_rotate_exactly_at_the_signed_transport_limits() {
        let cap = i32::MAX as u32;
        for budget in [0, 1, 3, u64::from(cap) * 2 - 1, i64::MAX as u64] {
            let allocation = Allocation::new(i64::MAX as u64, 2, cap, budget);
            let credits: Vec<_> = (0..2)
                .map(|rank| {
                    allocation.credit(LaneMember {
                        rank,
                        member: ClockMember {
                            machine: u64::from(rank),
                            demand: true,
                            receipt: false,
                            gated: false,
                        },
                    })
                })
                .collect();
            assert!(credits.iter().all(|&credit| credit <= cap));
            assert_eq!(
                credits.iter().map(|&credit| u64::from(credit)).sum::<u64>(),
                budget.min(2 * u64::from(cap))
            );
            assert!(credits[0].abs_diff(credits[1]) <= 1);
        }
    }
}
