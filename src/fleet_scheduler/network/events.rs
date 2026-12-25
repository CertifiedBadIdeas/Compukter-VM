// The Compukters Developers
// Copyright 2026 Vsevolod Petrov (lazyhat)
// Licensed under the Apache License, Version 2.0.

//! Level-triggered, non-consuming waits. The worker owns IPC, the network lock
//! serializes registration with delivery, expiry and cancellation.
use super::{
    failure, ComputerHostRequest, ComputerValue, Key, Network, ReplyValue, RADIO, SECONDARY,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
struct Watch {
    mask: i32,
    generations: [i64; 3],
    deadline: Option<u64>,
}

#[derive(Default)]
pub(super) struct Events {
    watches: BTreeMap<u64, BTreeMap<Key, Watch>>,
    deadlines: BTreeSet<(u64, u64, Key)>,
    // Coalesce all NICs receiving in the same step before taking a snapshot.
    dirty: BTreeSet<u64>,
}

impl Network {
    fn readiness(&self, id: u64, watch: Watch) -> i32 {
        let mut flags = 0;
        for (index, port) in [id, id | SECONDARY, id | RADIO].into_iter().enumerate() {
            let bit = 1 << index;
            if watch.mask & bit == 0 {
                continue;
            }
            let endpoint = self.endpoints.get(&port);
            let expected = watch.generations[index];
            // Generations are lazily allocated by operation 7. A newly live
            // port with an unallocated token also requires a fresh snapshot.
            if self.connected(port) != (expected != 0)
                || (expected != 0 && endpoint.is_none_or(|e| e.generation != expected))
            {
                flags |= bit << 3;
            } else if expected != 0 && endpoint.is_some_and(|e| !e.inbox.is_empty()) {
                flags |= bit;
            }
        }
        flags
    }

    pub(in crate::fleet_scheduler) fn wait_events(
        &mut self,
        id: u64,
        request: &ComputerHostRequest,
        local: i32,
    ) -> Option<ReplyValue> {
        use ComputerValue::{I32, I64};
        self.calls += 1;
        let [I32(mask), I64(until), I64(a), I64(b), I64(c)] = request.arguments.as_ref() else {
            return Some(failure("Invalid event request"));
        };
        if !(0..=7).contains(mask) || *until < -1 {
            return Some(failure("Invalid event mask or deadline"));
        }
        let watch = Watch {
            mask: *mask,
            generations: [*a, *b, *c],
            deadline: u64::try_from(*until).ok(),
        };
        let flags = local | self.readiness(id, watch);
        if flags != 0 || watch.deadline.is_some_and(|due| due <= self.tick) {
            return Some(ReplyValue::I32(flags));
        }
        let key = (request.task_id, request.id);
        let watches = self.events.watches.entry(id).or_default();
        if watches.len() >= 4 || watches.contains_key(&key) {
            return Some(failure("Too many event waits"));
        }
        watches.insert(key, watch);
        if let Some(due) = watch.deadline {
            self.events.deadlines.insert((due, id, key));
        }
        self.waiting += 1;
        None
    }

    pub(in crate::fleet_scheduler) fn release_events(&mut self, id: u64, key: Key) -> bool {
        let Some(watches) = self.events.watches.get_mut(&id) else {
            return false;
        };
        let Some(watch) = watches.remove(&key) else {
            return false;
        };
        if watches.is_empty() {
            self.events.watches.remove(&id);
        }
        if let Some(due) = watch.deadline {
            self.events.deadlines.remove(&(due, id, key));
        }
        self.waiting -= 1;
        true
    }

    pub(super) fn remove_events(&mut self, id: u64) {
        while let Some(&key) = self.events.watches.get(&id).and_then(|w| w.keys().next()) {
            self.release_events(id, key);
        }
        self.events.dirty.remove(&id);
    }

    pub(super) fn mark_events(&mut self, port: u64) {
        let id = port & !(RADIO | SECONDARY);
        if self.events.watches.contains_key(&id) {
            self.events.dirty.insert(id);
        }
    }

    pub(super) fn topology_events(&mut self) {
        self.events
            .dirty
            .extend(self.events.watches.keys().copied());
        self.flush_events();
    }

    pub(super) fn flush_events(&mut self) {
        while let Some(id) = self.events.dirty.pop_first() {
            let Some(watches) = self.events.watches.get(&id) else {
                continue;
            };
            let ready: Vec<_> = watches
                .iter()
                .filter_map(|(&key, &watch)| {
                    let flags = self.readiness(id, watch);
                    (flags != 0).then_some((key, flags))
                })
                .collect();
            for (key, flags) in ready {
                self.release_events(id, key);
                self.ready.push_back((id, key, ReplyValue::I32(flags)));
            }
        }
        while let Some(&(due, id, key)) = self.events.deadlines.first() {
            if due > self.tick {
                break;
            }
            self.release_events(id, key);
            self.ready.push_back((id, key, ReplyValue::I32(0)));
        }
    }
}
