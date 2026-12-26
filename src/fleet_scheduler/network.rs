/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */

//! One network per autonomous fleet. Workers stage requests under a short lock. Only the
//! control thread advances virtual time and enqueues completions, never executing Guest code.
use super::{
    Command, ComputerHostRequest, ComputerValue, ExecutionPolicy, FleetScheduler, HostFailureKind,
    ReplyValue, SubmitError,
};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

mod air;
mod events;
mod obstacles;
mod terrain;
pub use air::Radio;
mod switch;
use switch::{Fabric, Relay};

type Key = (u32, u64);
pub(super) const RADIO: u64 = 1 << 62;
const SECONDARY: u64 = 1 << 63;
const HEADER: usize = 10;
const MAX_PACKET: usize = 4096;
const DEPTH: usize = 16;
// In addition to the existing single synchronous write per interface.
// Only one unicast target is retained for each admitted packet.
const TX_DEPTH: usize = 4;
const TX_BYTES: usize = 4096;
const COPIES: usize = 4096;
const RETAINED: usize = 16384;
const BYTES: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NetworkPort {
    pub machine: u64,
    pub segment: u64,
    pub address: u64,
    pub delay: u32,
    pub directional: bool,
    /// Zero for a plain bus, 1..=4 for the ingress face of a learning switch.
    pub branch: u8,
    pub radio: Option<Radio>,
}

#[derive(Default)]
pub struct NetworkTopology {
    pub ports: Vec<NetworkPort>,
    pub trunks: Vec<(u64, u64)>,
    /// Directed machine pairs supplied by the world's propagation model.
    pub links: Vec<(u64, u64)>,
}

struct Segment {
    delay: u32,
    directional: bool,
    members: BTreeMap<u64, u64>,
    switched: bool,
    // Address -> ingress socket, last seen tick, originating NIC.
    learned: HashMap<u64, (u8, u64, u64)>,
}
#[derive(Default)]
struct Topology {
    receivers: air::Grid<u64>,
    fabric: Fabric,
    ports: HashMap<u64, NetworkPort>,
    segments: HashMap<u64, Segment>,
    links: HashSet<(u64, u64)>,
}
impl Topology {
    fn build(input: NetworkTopology) -> Result<Self, SubmitError> {
        if input.ports.len() > 4096 * 3 || input.links.len() > 65536 {
            return Err(SubmitError::InvalidInput);
        }
        let mut next = Self::default();
        for p in input.ports {
            if let Some(radio) = p.radio {
                if radio.sensitivity_pw == 0 || radio.power_mw == 0 {
                    return Err(SubmitError::InvalidInput);
                }
            }
            let group = next.segments.entry(p.segment).or_insert_with(|| Segment {
                delay: p.delay,
                directional: p.directional,
                members: BTreeMap::new(),
                switched: p.branch != 0,
                learned: HashMap::new(),
            });
            if !(1..=65535).contains(&p.delay)
                || group.delay != p.delay
                || group.directional != p.directional
                || p.branch > 4
                || (p.directional && p.branch != 0)
                || group.switched != (p.branch != 0)
                || (p.machine & RADIO != 0) != p.radio.is_some()
                || (p.radio.is_some() && (!p.directional || p.machine & SECONDARY != 0))
                || (p.radio.is_none() && group.members.len() >= 1024)
                || group.members.insert(p.address, p.machine).is_some()
                || next.ports.insert(p.machine, p).is_some()
            {
                return Err(SubmitError::InvalidInput);
            }
        }
        for (a, b) in input.links {
            let from = next.ports.get(&a).ok_or(SubmitError::InvalidInput)?;
            let to = next.ports.get(&b).ok_or(SubmitError::InvalidInput)?;
            if a == b
                || !from.directional
                || from.segment != to.segment
                || !next.links.insert((a, b))
            {
                return Err(SubmitError::InvalidInput);
            }
        }
        next.connect_switches(input.trunks)?;
        Ok(next)
    }
}

struct Frame {
    last: bool,
    source: u64,
    bytes: Box<[u8]>,
}
struct Flight {
    from: u64,
    to: u64,
    frame: Frame,
}
// Service one bounded batch at a time. A partial batch stays with its
// owner, so cancellation and topology invalidation discard its progress.
const NIC_RATE: usize = 1024;
const SWITCH_RATE: usize = 2048;
fn wire_size(data: usize, frames: usize) -> usize {
    (data + 18 * frames).max(64 * frames)
}

#[derive(Default, Clone, Copy)]
struct Traffic {
    rx: u16,
    tx: u16,
    dropped: u16,
}

struct Send {
    sent: usize,
    // A parked write is always the last entry. Already accepted packets
    // belong to the port and must never complete the Guest call again.
    key: Option<Key>,
    buffered: bool,
    targets: Vec<u64>,
    // Completed terrain samples belong to this transmission through carrier
    // contention. Only distance is re-evaluated at admission.
    losses: Vec<u8>,
    destination: Option<u64>,
    count: usize,
    data: Box<[u8]>,
}
#[derive(Default)]
struct Endpoint {
    generation: i64,
    last_signal: u8,
    busy_ticks: i32,
    inbox: VecDeque<Frame>,
    receive: Option<Key>,
    interruptible: bool,
}

#[derive(Default)]
pub(super) struct Network {
    topology: Topology,
    // Keep disconnected machines opted in until their worker removes the actor.
    opted: HashSet<u64>,
    survey: bool,
    obstacles: Option<obstacles::Cache>,
    terrain: terrain::Terrain,
    channels: HashMap<u64, u8>,
    endpoints: HashMap<u64, Endpoint>,
    tx: BTreeMap<u64, VecDeque<Send>>,
    waiting: usize,
    events: events::Events,
    deadlines: HashMap<u64, u64>,
    expiry: std::collections::BTreeSet<(u64, u64)>,
    monitors: BTreeMap<u64, Key>,
    outputs: BTreeMap<(u64, u8), VecDeque<Relay>>,
    traffic: HashMap<u64, [Traffic; 4]>,
    activity: HashMap<u64, u8>,
    flights: BTreeMap<u64, Vec<Flight>>,
    ready: VecDeque<(u64, Key, ReplyValue)>,
    tick: u64,
    first: u64,
    copies: usize,
    bytes: usize,
    delivered: u64,
    dropped: u64,
    calls: u64,
}

fn failure(detail: &'static str) -> ReplyValue {
    ReplyValue::Failure(HostFailureKind::InputOutput, detail.into())
}
impl Network {
    fn status(&self) -> [u64; 9] {
        [
            self.tick,
            self.tx.len() as u64,
            self.waiting as u64,
            self.ready.len() as u64,
            self.copies as u64,
            self.bytes as u64,
            self.delivered,
            self.dropped,
            self.calls,
        ]
    }

    fn move_radios(&mut self, moves: &[(u64, [i32; 3])]) -> Result<(), SubmitError> {
        if moves.is_empty() || moves.len() > 4096 {
            return Err(SubmitError::InvalidInput);
        }
        let mut moved = HashSet::with_capacity(moves.len());
        // Validate the entire batch before touching either coordinates or cells.
        for &(machine, _) in moves {
            let id = machine | RADIO;
            if machine >= RADIO || !self.topology.ports.contains_key(&id) || !moved.insert(id) {
                return Err(SubmitError::InvalidInput);
            }
        }
        for &(machine, position) in moves {
            let id = machine | RADIO;
            let port = self.topology.ports.get_mut(&id).unwrap();
            let old = *port;
            port.radio.as_mut().unwrap().position = position;
            if old == *port {
                continue;
            }
            if let Some(&channel) = self.channels.get(&id) {
                self.topology.receivers.relocate(old, *port, channel);
            }
        }
        Ok(())
    }

    fn replace(&mut self, next: Topology) {
        let mut changed: Vec<_> = self
            .topology
            .ports
            .iter()
            .filter(|&(&id, &port)| {
                let Some(&after) = next.ports.get(&id) else {
                    return true;
                };
                if port == after {
                    return false;
                }
                let mut adjusted = port;
                if let (Some(a), Some(b)) = (&mut adjusted.radio, after.radio) {
                    a.position = b.position;
                    if adjusted == after {
                        return false;
                    }
                }
                true
            })
            .map(|(&id, _)| id)
            .collect();
        if !changed.is_empty() {
            changed.sort_unstable();
            for &id in &changed {
                self.disconnect(id);
            }
            self.purge(|id| changed.binary_search(&id).is_ok());
        }
        for &id in next.ports.keys() {
            self.opted.insert(id);
            self.endpoints.entry(id).or_default();
        }
        let mut next = next;
        let affected = self.topology.fabric.affected(&next.fabric);
        let mut rewired = HashSet::new();
        for (before, after) in [(&self.topology, &next), (&next, &self.topology)] {
            for (id, p) in &before.ports {
                if p.branch != 0 && after.ports.get(id) != Some(p) {
                    rewired.insert((p.segment, p.branch));
                }
            }
        }
        // Unlike a bus, a switch learns destinations after admission. Do not
        // let queued writes enter a new tree or reach a replacement socket.
        if !self.tx.is_empty() && (!rewired.is_empty() || !affected.is_empty()) {
            let mut dirty = self
                .topology
                .fabric
                .components(&next.fabric, rewired.iter().map(|s| s.0).collect());
            dirty.extend(&affected);
            self.invalidate_switched(&dirty);
        }
        for (segment, group) in &mut next.segments {
            if group.members.len() == 1
                && group.members.values().all(|id| id & RADIO == 0)
                && !next.fabric.connected(*segment)
            {
                self.interrupt_isolated(*group.members.values().next().unwrap());
            }
            if affected.contains(segment) {
                continue;
            }
            if let Some(old) = self.topology.segments.get_mut(segment) {
                if group.switched && old.switched {
                    group.learned = std::mem::take(&mut old.learned);
                    if !changed.is_empty() {
                        group
                            .learned
                            .retain(|_, (_, _, origin)| changed.binary_search(origin).is_err());
                    }
                }
            }
        }
        self.reconcile_outputs(&next, &affected, &rewired);
        for (&id, &channel) in &self.channels {
            if let Some(&port) = next.ports.get(&id) {
                next.receivers.tune(port, 0, channel);
            }
        }
        self.topology = next;
        self.topology_events();
    }

    // The local port can survive the departure of its last neighbor. A daemon
    // must recheck the link even when there have been no mailbox messages.
    fn interrupt_isolated(&mut self, id: u64) {
        let Some(endpoint) = self.endpoints.get_mut(&id) else {
            return;
        };
        endpoint.generation = 0;
        if let Some(key) = endpoint.receive.filter(|_| endpoint.interruptible) {
            self.release_read(id, key);
            self.ready
                .push_back((id, key, failure("Disconnected frame port")));
        }
    }

    fn disconnect(&mut self, id: u64) {
        self.cancel_timeout(id);
        if let Some(key) = self.monitors.remove(&id) {
            self.waiting -= 1;
            self.ready
                .push_back((id, key, failure("Detached frame port")));
        }
        if let Some(endpoint) = self.endpoints.remove(&id) {
            if let Some(key) = endpoint.receive {
                self.waiting -= 1;
                self.ready
                    .push_back((id, key, failure("Detached frame port")));
            }
            for frame in endpoint.inbox {
                self.release(frame.bytes.len());
            }
        }
    }

    fn invalidate_switched(&mut self, segments: &HashSet<u64>) {
        self.tx.retain(|&src, queue| {
            let port = self.topology.ports[&src];
            if port.branch != 0 && segments.contains(&port.segment) {
                queue.retain(|send| {
                    if !send.buffered {
                        return true;
                    }
                    if let Some(key) = send.key {
                        self.ready
                            .push_back((src, key, failure("Detached frame port")));
                    } else {
                        self.dropped += 1;
                    }
                    false
                });
            }
            !queue.is_empty()
        });
    }

    fn purge(&mut self, changed: impl Fn(u64) -> bool) {
        // Purge original identities before reusing a machine or address.
        self.tx.retain(|&src, queue| {
            queue.retain_mut(|send| {
                let original = send.targets.len();
                let had_targets = original != 0;
                send.targets.retain(|&target| !changed(target));
                if original != send.targets.len() {
                    send.losses.clear();
                }
                if changed(src) || (had_targets && send.targets.is_empty()) {
                    if let Some(key) = send.key {
                        self.ready
                            .push_back((src, key, failure("Detached frame port")));
                    } else {
                        self.dropped += 1;
                    }
                    return false;
                }
                true
            });
            !queue.is_empty()
        });
        self.flights.retain(|_, flights| {
            flights.retain(|f| {
                if changed(f.from) || changed(f.to) {
                    self.copies -= 1;
                    self.bytes -= f.frame.bytes.len();
                    self.dropped += 1;
                    false
                } else {
                    true
                }
            });
            !flights.is_empty()
        });
    }
    pub(super) fn remove(&mut self, id: u64) {
        self.remove_events(id);
        self.remove_port(id);
        self.remove_port(id | SECONDARY);
        self.remove_port(id | RADIO);
        self.channels.remove(&(id | RADIO));
        self.flush_events();
    }
    fn remove_port(&mut self, id: u64) {
        if self.opted.remove(&id) {
            if let Some(port) = self.topology.ports.get(&id) {
                if port.branch != 0 && !self.tx.is_empty() {
                    let fabric = &self.topology.fabric;
                    self.invalidate_switched(&fabric.components(fabric, vec![port.segment]));
                }
            }
            if let Some(port) = self.topology.ports.remove(&id) {
                if let Some(&channel) = self.channels.get(&id) {
                    self.topology.receivers.tune(port, channel, 0);
                }
                let group = self.topology.segments.get_mut(&port.segment).unwrap();
                group.members.remove(&port.address);
                group.learned.remove(&port.address);
                if group.members.is_empty() && !self.topology.fabric.connected(port.segment) {
                    self.topology.segments.remove(&port.segment);
                } else if port.radio.is_none()
                    && group.members.len() == 1
                    && !self.topology.fabric.connected(port.segment)
                {
                    let survivor = *group.members.values().next().unwrap();
                    self.interrupt_isolated(survivor);
                    self.mark_events(survivor);
                }
                if port.directional {
                    self.topology.links.retain(|&(a, b)| a != id && b != id);
                }
            }
            self.purge(|machine| machine == id);
            self.disconnect(id);
            self.ready.retain(|(to, ..)| *to != id);
        }
    }
    pub(super) fn cancel(&mut self, id: u64, key: Key) {
        self.release_events(id, key);
        self.cancel_port(id, key);
        self.cancel_port(id | SECONDARY, key);
        self.cancel_port(id | RADIO, key);
    }
    fn cancel_port(&mut self, id: u64, key: Key) {
        if self.monitors.get(&id) == Some(&key) {
            self.monitors.remove(&id);
            self.cancel_timeout(id);
            self.waiting -= 1;
        }
        if let Some(queue) = self.tx.get_mut(&id) {
            if queue.back().is_some_and(|s| s.key == Some(key)) {
                queue.pop_back();
                if queue.is_empty() {
                    self.tx.remove(&id);
                }
            }
        }
        self.release_read(id, key);
        self.ready.retain(|(to, k, _)| (*to, *k) != (id, key));
    }

    fn release_read(&mut self, port: u64, key: Key) -> bool {
        let Some(endpoint) = self.endpoints.get_mut(&port) else {
            return false;
        };
        if endpoint.receive != Some(key) {
            return false;
        }
        endpoint.receive = None;
        self.cancel_timeout(port);
        self.waiting -= 1;
        true
    }

    pub(super) fn interrupt_read(&mut self, id: u64, key: Key) -> bool {
        self.release_read(id, key)
            || self.release_read(id | SECONDARY, key)
            || self.release_read(id | RADIO, key)
    }

    fn connected(&self, id: u64) -> bool {
        self.topology.ports.get(&id).is_some_and(|p| {
            if p.radio.is_some() {
                return self.channels.contains_key(&id);
            }
            self.topology.segments[&p.segment].members.len() >= 2
                || self.topology.fabric.connected(p.segment)
        })
    }

    pub(super) fn handles(&self, id: u64) -> bool {
        self.opted.contains(&id)
    }
    // None means the worker parks this request until a control step queues a reply.
    pub(super) fn request(&mut self, id: u64, r: &ComputerHostRequest) -> Option<ReplyValue> {
        self.calls += 1;
        let key = (r.task_id, r.id);
        let invalid = || Some(failure("Invalid frame request"));
        let (index, timeout, monitor) = match (r.operation, r.arguments.as_ref()) {
            (
                4,
                [ComputerValue::I32(index), ComputerValue::I32(timeout), ComputerValue::Bool(monitor)],
            ) if (0..=65535).contains(timeout) => (*index, *timeout, *monitor),
            (9, [ComputerValue::I32(index), ComputerValue::I32(timeout)])
                if (0..=65535).contains(timeout) =>
            {
                (*index, *timeout, false)
            }
            (11, [ComputerValue::I32(channel)]) if (-3..=255).contains(channel) => {
                let radio = id | RADIO;
                if !self.topology.ports.contains_key(&radio) {
                    return Some(failure("Radio unavailable"));
                }
                if *channel < -1 {
                    let endpoint = &self.endpoints[&radio];
                    return Some(ReplyValue::I32(if *channel == -2 {
                        endpoint.last_signal.into()
                    } else {
                        endpoint.busy_ticks
                    }));
                }
                let current = self.channels.get(&radio).copied().unwrap_or(0);
                if *channel == -1 || *channel == i32::from(current) {
                    return Some(ReplyValue::I32(current.into()));
                }
                self.topology
                    .receivers
                    .tune(self.topology.ports[&radio], current, *channel as u8);
                self.disconnect(radio);
                self.purge(|endpoint| endpoint == radio);
                self.endpoints.entry(radio).or_default();
                if *channel == 0 {
                    self.channels.remove(&radio);
                } else {
                    self.channels.insert(radio, *channel as u8);
                }
                self.mark_events(radio);
                self.flush_events();
                return Some(ReplyValue::I32(*channel));
            }
            (5 | 7, [ComputerValue::I32(index)]) => (*index, 0, false),
            (6, []) => return Some(ReplyValue::I64(self.tick as i64)),
            (13, [ComputerValue::I32(index @ 0..=1), ComputerValue::ByteArray(_)]) => {
                (*index, 0, false)
            }
            (8, [ComputerValue::I32(index), ComputerValue::ByteArray(_)]) => (*index, 0, false),
            (0..=3, _) => (0, 0, false),
            _ => return invalid(),
        };
        let id = match index {
            0 => id,
            1 => id | SECONDARY,
            2 => id | RADIO,
            _ => return invalid(),
        };
        let port = self.topology.ports.get(&id);
        let connected = self.connected(id);
        match (r.operation, r.arguments.as_ref()) {
            (0, []) => return Some(ReplyValue::Bool(connected)),
            (7, _) => {
                if !connected {
                    return Some(ReplyValue::I64(0));
                }
                let endpoint = self.endpoints.get_mut(&id)?;
                // Restored guests retain deadlines, but a new fleet starts its
                // clock at zero and can reuse the same numeric segment IDs.
                // Issue an opaque token once per connection, including reloads.
                if endpoint.generation == 0 {
                    use std::hash::{BuildHasher, RandomState};
                    let token = RandomState::new().hash_one(id) as i64;
                    endpoint.generation = (token & i64::MAX).max(1);
                }
                return Some(ReplyValue::I64(endpoint.generation));
            }
            (3, []) | (5, _) => {
                return Some(port.map_or_else(
                    || failure("Detached frame port"),
                    |p| ReplyValue::I64(p.address as i64),
                ));
            }
            _ if !connected => return Some(failure("Disconnected frame port")),
            _ => {}
        }
        let Some(endpoint) = self.endpoints.get_mut(&id) else {
            return Some(failure("Detached frame port"));
        };
        match (r.operation, r.arguments.as_ref()) {
            (1, [ComputerValue::ByteArray(b)]) | (8 | 13, [_, ComputerValue::ByteArray(b)]) => {
                let queue = self.tx.get(&id);
                if queue
                    .and_then(|q| q.back())
                    .is_some_and(|s| s.key.is_some())
                {
                    return Some(failure("Send already pending"));
                }
                if !(HEADER..=MAX_PACKET).contains(&b.len()) {
                    return invalid();
                }
                if r.operation == 13 && b[..2] != [1, 1] {
                    return invalid();
                }
                let count = b[1] as usize;
                if !(1..=DEPTH).contains(&count) || !(b.len() - HEADER).is_multiple_of(count) {
                    return invalid();
                }
                let address = u64::from_be_bytes(b[2..HEADER].try_into().unwrap());
                let port = self.topology.ports[&id];
                let peers = &self.topology.segments[&port.segment].members;
                // Filter before allocating the broadcast list. Sleeping radios cost no
                // frame copies and do not consume the sender's admission budget.
                let reachable = |to: &u64| {
                    if *to == id {
                        return false;
                    }
                    let Some(origin) = port.radio else {
                        return true;
                    };
                    if self.channels.get(to) != self.channels.get(&id) {
                        return false;
                    }
                    let Some(dest) = self.topology.ports[to].radio else {
                        return false;
                    };
                    origin.quality(dest, 0) != 0
                };
                let targets = match b[0] {
                    1 if port.branch != 0 => Vec::new(),
                    2 if port.branch != 0 && address == 0 && count == 1 => Vec::new(),
                    1 => peers
                        .get(&address)
                        .copied()
                        .filter(reachable)
                        .into_iter()
                        .collect::<Vec<_>>(),
                    2 if address == 0 && count == 1 => {
                        if let Some(source) = port.radio {
                            let mut found = Vec::new();
                            self.topology.receivers.nearby(
                                port.segment,
                                self.channels[&id],
                                source,
                                |to| {
                                    if reachable(&to) {
                                        found.push(to);
                                    }
                                },
                            );
                            // Preserve segment address order regardless of hash seeds.
                            found.sort_unstable_by_key(|to| self.topology.ports[to].address);
                            found
                        } else {
                            peers.values().copied().filter(reachable).collect()
                        }
                    }
                    _ => return invalid(),
                };
                // An unknown unicast still occupies the cable. Transmission success must
                // not disclose which other interfaces are listening.
                if b[0] == 1 && address == port.address {
                    return invalid();
                }
                // Apply backpressure by parking the first write over budget
                // behind admitted packets. No retry or second copy is needed.
                let immediate = r.operation == 13
                    && queue.is_none_or(|q| {
                        q.len() < TX_DEPTH
                            && q.iter().map(|s| s.data.len()).sum::<usize>() + b.len() - HEADER
                                <= TX_BYTES
                    });
                self.tx
                    .entry(id)
                    .or_insert_with(|| VecDeque::with_capacity(1))
                    .push_back(Send {
                        sent: 0,
                        key: (!immediate).then_some(key),
                        buffered: r.operation == 13,
                        targets,
                        losses: Vec::new(),
                        destination: (b[0] == 1).then_some(address),
                        count,
                        data: b[HEADER..].into(),
                    });
                immediate.then_some(ReplyValue::Unit)
            }
            (2, []) | (4 | 9, _) => {
                if endpoint.receive.is_some() || self.monitors.contains_key(&id) {
                    return Some(failure("Receive already pending"));
                }
                if monitor && self.topology.ports[&id].directional {
                    return invalid();
                }
                if !monitor && !endpoint.inbox.is_empty() {
                    return Some(self.read(id));
                }
                if matches!(r.operation, 4 | 9) {
                    if timeout == 0 {
                        return Some(ReplyValue::Bytes(Box::default()));
                    }
                    self.deadlines.insert(id, self.tick + timeout as u64);
                    self.expiry.insert((self.tick + timeout as u64, id));
                }
                if monitor {
                    self.monitors.insert(id, key);
                } else {
                    endpoint.receive = Some(key);
                    endpoint.interruptible = r.operation == 9;
                }
                self.waiting += 1;
                None
            }
            _ => invalid(),
        }
    }
    fn release(&mut self, size: usize) {
        self.copies -= 1;
        self.bytes -= size;
    }
    fn read(&mut self, id: u64) -> ReplyValue {
        let inbox = &mut self.endpoints.get_mut(&id).unwrap().inbox;
        let first = inbox.front().unwrap();
        let size = first.bytes.len();
        let peer = first.source;
        let mut data = vec![1, 0];
        data.extend_from_slice(&peer.to_be_bytes());
        while data.len() + size <= MAX_PACKET
            && inbox
                .front()
                .is_some_and(|f| f.source == peer && f.bytes.len() == size)
        {
            data[1] += 1;
            let frame = inbox.pop_front().unwrap();
            data.extend_from_slice(&frame.bytes);
            self.copies -= 1;
            self.bytes -= size;
            if frame.last {
                break;
            }
        }
        ReplyValue::Bytes(data.into())
    }
    fn offer(&mut self, f: Flight, receivers: &mut Vec<u64>) {
        let endpoint = self.endpoints.get_mut(&f.to).unwrap();
        if endpoint.inbox.len() == DEPTH {
            if let Some(port) = self.topology.ports.get(&f.to).filter(|p| !p.directional) {
                let t = &mut self.traffic.entry(port.segment).or_default()
                    [port.branch.saturating_sub(1) as usize];
                t.dropped = t.dropped.saturating_add(1);
            }
            self.release(f.frame.bytes.len());
            self.dropped += 1;
        } else {
            let first = endpoint.inbox.is_empty();
            if endpoint.receive.is_some() && first {
                receivers.push(f.to);
            }
            endpoint.inbox.push_back(f.frame);
            if first {
                self.mark_events(f.to);
            }
            self.delivered += 1;
        }
    }

    /// Capture one emission on the local cable. The address table is learned only
    /// from sources. Neither topology membership nor a monitor teaches a switch.
    fn transmit(&mut self, id: u64, port: NetworkPort, tx: &Send, admitted: &mut usize) {
        if !port.directional {
            self.activity.insert(port.segment, 1);
        }
        if self.monitors.is_empty() || port.directional {
            return;
        }
        let mut heard = Vec::new();
        for (&listener, &key) in &self.monitors {
            if *admitted + tx.count > COPIES {
                break;
            }
            let target = self.topology.ports[&listener];
            if listener == id || target.segment != port.segment {
                continue;
            }
            if tx.data.len() + 18 > MAX_PACKET {
                continue;
            }
            let mut data = vec![if tx.destination.is_none() { 2 } else { 1 }, tx.count as u8];
            data.extend_from_slice(&port.address.to_be_bytes());
            data.extend_from_slice(&tx.destination.unwrap_or(0).to_be_bytes());
            data.extend_from_slice(&tx.data);
            self.ready
                .push_back((listener, key, ReplyValue::Bytes(data.into())));
            *admitted += tx.count;
            heard.push(listener);
        }
        for listener in heard {
            self.cancel_timeout(listener);
            self.monitors.remove(&listener);
            self.waiting -= 1;
        }
    }

    // The host reads only staged pairs, then samples terrain outside the lock.
    // New transmissions can reuse sampled geometry, but misses wait for another survey.
    fn paths(&mut self, slots: &mut [[u8; 24]]) {
        self.survey = true;
        self.terrain.begin(self.tick);
        let mut queued = HashSet::new();
        slots.fill([0; 24]);
        let mut out = slots.iter_mut();
        for (&id, tx) in self
            .tx
            .range(self.first..)
            .chain(self.tx.range(..self.first))
        {
            if id & RADIO == 0 {
                continue;
            }
            let tx = &tx[0];
            for &to in &tx.targets[tx.losses.len()..] {
                let path = self.topology.path(id, to);
                if self.terrain.get(path).is_some() || !queued.insert(path) {
                    continue;
                }
                let Some(slot) = out.next() else { return };
                self.terrain.requests.insert((id ^ RADIO, to ^ RADIO), path);
                slot[..8].copy_from_slice(&(id ^ RADIO).to_le_bytes());
                slot[8..16].copy_from_slice(&(to ^ RADIO).to_le_bytes());
            }
        }
    }

    fn sample(&mut self, from: u64, to: u64, loss: u8) {
        self.terrain.record(self.tick, (from, to), loss);
    }

    fn advance(&mut self) {
        self.traffic.clear();
        self.activity.clear();
        if self.survey {
            self.terrain.begin(self.tick);
        }
        self.tick += 1;
        let mut receivers = Vec::new();
        if let Some(due) = self.flights.remove(&self.tick) {
            for flight in due {
                self.offer(flight, &mut receivers);
            }
        }
        // Stable identity order, independent of lane arrival order within this tick.
        let mut order: VecDeque<_> = self
            .tx
            .range(self.first..)
            .chain(self.tx.range(..self.first))
            .map(|(&id, _)| id)
            .collect();
        let mut used = HashMap::<(u64, u8, bool), (usize, usize)>::new();
        let mut air = air::Air::default();
        let mut remaining = obstacles::RAYS;
        let mut admitted = 0;
        let mut next = None;
        let first = order.front().copied();
        while let Some(id) = order.pop_front() {
            let port = self.topology.ports[&id];
            let queue = self.tx.get_mut(&id).unwrap();
            let tx = &mut queue[0];
            if let Some(position) = port.radio {
                if self.survey {
                    // Retain completed prefixes across partial surveys. Opposite
                    // directions can consume the same reply in this tick.
                    while let Some(&to) = tx.targets.get(tx.losses.len()) {
                        let path = self.topology.path(id, to);
                        let sample = if let Some(cache) = &self.obstacles {
                            if remaining == 0 {
                                break;
                            }
                            remaining -= 1;
                            cache.loss(path, |_| {})
                        } else {
                            self.terrain.get(path)
                        };
                        let Some(loss) = sample else {
                            break;
                        };
                        tx.losses.push(loss);
                    }
                    if tx.losses.len() != tx.targets.len() {
                        continue;
                    }
                }
                if !air.acquire(port.segment, self.channels[&id], position) {
                    let endpoint = self.endpoints.get_mut(&id).unwrap();
                    endpoint.busy_ticks = endpoint.busy_ticks.saturating_add(1);
                    next.get_or_insert(id);
                    continue;
                }
            }
            let members = &self.topology.segments[&port.segment].members;
            let duplex = !port.directional && port.branch == 0 && members.len() == 2;
            let reverse = duplex && members.first_key_value().unwrap().0 != &port.address;
            let usage = used
                .entry((
                    if port.radio.is_some() {
                        id
                    } else {
                        port.segment
                    },
                    port.branch,
                    reverse,
                ))
                .or_default();
            if usage.0 + tx.count > 64 {
                next.get_or_insert(id);
                continue;
            }
            if port.branch != 0 || duplex {
                let total = wire_size(tx.data.len(), tx.count);
                let bytes = (total - tx.sent).min(NIC_RATE - usage.1);
                if bytes != 0 {
                    let index = port.branch.saturating_sub(1) as usize;
                    let meter = &mut self.traffic.entry(port.segment).or_default()[index];
                    if reverse {
                        meter.tx += bytes as u16
                    } else {
                        meter.rx += bytes as u16
                    }
                    *self.activity.entry(port.segment).or_default() |= 1 << index;
                    tx.sent += bytes;
                    usage.1 += bytes;
                }
                if tx.sent != total {
                    next.get_or_insert(id);
                    continue;
                }
            } else {
                if usage.1 + tx.data.len() > 16384 {
                    next.get_or_insert(id);
                    continue;
                }
                usage.1 += tx.data.len();
            }
            let tx = queue.pop_front().unwrap();
            if queue.is_empty() {
                self.tx.remove(&id);
            } else {
                // One batch per sender per round, sharing the same tick budgets.
                order.push_back(id);
            }
            if port.branch != 0 {
                usage.0 += tx.count;
                let key = tx.key;
                self.forward(port.segment, port.branch, Relay::new(id, port.address, tx));
                if let Some(key) = key {
                    self.ready.push_back((id, key, ReplyValue::Unit));
                }
                continue;
            }
            let copies = tx.count * tx.targets.len().max(1);
            let bytes = tx.data.len() * tx.targets.len();
            if admitted + copies > COPIES
                || self.copies + copies > RETAINED
                || self.bytes + bytes > BYTES
            {
                next.get_or_insert(id);
                if let Some(key) = tx.key {
                    self.ready
                        .push_back((id, key, failure("Frame capacity exceeded")));
                } else {
                    self.dropped += 1;
                }
                continue;
            }
            usage.0 += tx.count;
            admitted += copies;
            if tx.targets.is_empty() {
                self.dropped += tx.count as u64;
            }
            self.transmit(id, port, &tx, &mut admitted);
            let size = tx.data.len() / tx.count;
            for (index, to) in tx.targets.into_iter().enumerate() {
                if let Some(pos) = port.radio {
                    let loss = tx.losses.get(index).copied().unwrap_or_default();
                    let signal = pos.quality(self.topology.ports[&to].radio.unwrap(), loss);
                    if signal == 0 {
                        self.dropped += tx.count as u64;
                        continue;
                    }
                    self.endpoints.get_mut(&to).unwrap().last_signal = signal;
                }
                if port.directional
                    && port.radio.is_none()
                    && !self.topology.links.contains(&(id, to))
                {
                    self.dropped += tx.count as u64;
                    continue;
                }
                for n in 0..tx.count {
                    self.copies += 1;
                    self.bytes += size;
                    let frame = Frame {
                        last: n + 1 == tx.count,
                        source: port.address,
                        bytes: tx.data[n * size..(n + 1) * size].into(),
                    };
                    let f = Flight {
                        from: id,
                        to,
                        frame,
                    };
                    if port.delay == 1 {
                        self.offer(f, &mut receivers);
                    } else {
                        self.flights
                            .entry(self.tick + u64::from(port.delay) - 1)
                            .or_default()
                            .push(f);
                    }
                }
            }
            if let Some(key) = tx.key {
                self.ready.push_back((id, key, ReplyValue::Unit));
            }
        }
        self.drain_switches(&mut admitted, &mut receivers);
        if let Some(first) = first {
            self.first = next.unwrap_or(first.wrapping_add(1));
        }
        for id in receivers {
            self.cancel_timeout(id);
            let key = self.endpoints.get_mut(&id).unwrap().receive.take().unwrap();
            self.waiting -= 1;
            let value = self.read(id);
            self.ready.push_back((id, key, value));
        }
        self.flush_events();
        while let Some(&(until, id)) = self.expiry.first() {
            if until > self.tick {
                break;
            }
            self.cancel_timeout(id);
            let key = self
                .monitors
                .remove(&id)
                .or_else(|| self.endpoints.get_mut(&id).unwrap().receive.take())
                .unwrap();
            self.waiting -= 1;
            self.ready
                .push_back((id, key, ReplyValue::Bytes(Box::default())));
        }
    }

    fn cancel_timeout(&mut self, id: u64) {
        if let Some(tick) = self.deadlines.remove(&id) {
            self.expiry.remove(&(tick, id));
        }
    }
}

impl FleetScheduler {
    /// Move existing radios within their current dimension, without a clock step.
    pub fn network_move_radios(&self, moves: &[(u64, [i32; 3])]) -> Result<[u64; 9], SubmitError> {
        if self.policy != ExecutionPolicy::AutonomousFrames {
            return Err(SubmitError::InvalidInput);
        }
        let mut net = self.network.lock().unwrap_or_else(|e| e.into_inner());
        net.move_radios(moves)?;
        Ok(net.status())
    }

    /// Sample only missing voxels. World access happens between calls, outside the lock.
    pub fn network_obstacles(
        &self,
        op: u32,
        slots: &mut [[u8; 24]],
    ) -> Result<[u64; 9], SubmitError> {
        if self.policy != ExecutionPolicy::AutonomousFrames
            || slots.is_empty()
            || slots.len() > obstacles::BATCH
        {
            return Err(SubmitError::InvalidInput);
        }
        let mut net = self.network.lock().unwrap_or_else(|e| e.into_inner());
        net.obstacle_batch(op, slots)?;
        Ok(net.status())
    }

    /// Bounded snapshot of waiting radio paths, or attenuation replies in the same order.
    pub fn network_paths(
        &self,
        slots: &mut [[u8; 24]],
        reply: bool,
    ) -> Result<[u64; 9], SubmitError> {
        if self.policy != ExecutionPolicy::AutonomousFrames || slots.is_empty() || slots.len() > 32
        {
            return Err(SubmitError::InvalidInput);
        }
        let mut net = self.network.lock().unwrap_or_else(|e| e.into_inner());
        if reply {
            let word = |s: &[u8]| u64::from_le_bytes(s.try_into().unwrap());
            if !net.survey
                || slots.iter().any(|s| {
                    word(&s[..8]) >= RADIO || word(&s[8..16]) >= RADIO || word(&s[16..]) > 100
                })
            {
                return Err(SubmitError::InvalidInput);
            }
            for s in slots {
                net.sample(word(&s[..8]), word(&s[8..16]), s[16]);
            }
        } else {
            net.paths(slots);
        }
        Ok(net.status())
    }

    /// One slot per requested switch. A tick publishes port activity without frame data.
    pub fn network_activity(&self, slots: &mut [[u8; 8]]) {
        let net = self.network.lock().unwrap_or_else(|e| e.into_inner());
        for slot in slots {
            let segment = u64::from_le_bytes(*slot);
            *slot =
                u64::from(net.activity.get(&segment).copied().unwrap_or_default()).to_le_bytes();
        }
    }

    /// One segment mask and four (rx, tx, pending batches, drops) records.
    pub fn network_traffic(&self, slots: &mut [[u8; 40]]) {
        let net = self.network.lock().unwrap_or_else(|e| e.into_inner());
        for slot in slots {
            let id = u64::from_le_bytes(slot[..8].try_into().unwrap());
            slot.fill(0);
            slot[0] = net.activity.get(&id).copied().unwrap_or_default();
            if let Some(ports) = net.traffic.get(&id) {
                for (i, t) in ports.iter().enumerate() {
                    let depth = net.outputs.get(&(id, i as u8 + 1)).map_or(0, |q| q.len());
                    let at = 8 + 8 * i;
                    for (dst, v) in slot[at..at + 8].as_chunks_mut::<2>().0.iter_mut().zip([
                        t.rx,
                        t.tx,
                        depth as u16,
                        t.dropped,
                    ]) {
                        dst.copy_from_slice(&v.to_le_bytes());
                    }
                }
            }
        }
    }

    pub fn network_status(&self) -> [u64; 9] {
        self.network
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status()
    }
    /// A snapshot replaces membership without advancing time. A step advances exactly once.
    /// Full lane mailboxes retain their replies until a subsequent control call.
    pub fn network_control(
        &self,
        snapshot: Option<NetworkTopology>,
    ) -> Result<[u64; 9], SubmitError> {
        if self.policy != ExecutionPolicy::AutonomousFrames {
            return Err(SubmitError::InvalidInput);
        }
        let topology = snapshot.map(Topology::build).transpose()?;
        let mut owners = self.owners.lock().unwrap_or_else(|e| e.into_inner());
        let mut net = self.network.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(topology) = topology {
            if topology.ports.keys().any(|id| {
                let owner = id & !(SECONDARY | RADIO);
                !owners.lanes.contains_key(&owner)
                    || owners.closing.contains_key(&owner)
                    || !topology.ports.contains_key(&owner)
            }) {
                return Err(SubmitError::UnknownMachine);
            }
            net.replace(topology);
        } else {
            net.advance();
        }
        let mut wake = HashSet::new();
        for _ in 0..net.ready.len() {
            let (endpoint, (task, request), value) = net.ready.pop_front().unwrap();
            let machine = endpoint & !(SECONDARY | RADIO);
            let reply = Command::Reply {
                machine,
                task,
                request,
                native: true,
                value: value.clone(),
            };
            match self.enqueue_action(&mut owners, machine, reply, None) {
                Ok(lane) => {
                    wake.insert(lane);
                }
                Err(SubmitError::Full) => net.ready.push_back((endpoint, (task, request), value)),
                // A rejected detach restores the actor. Keep its reply until the worker
                // either removes it or the host consumes the rejection.
                Err(SubmitError::UnknownMachine) if owners.closing.contains_key(&machine) => {
                    net.ready.push_back((endpoint, (task, request), value))
                }
                Err(SubmitError::UnknownMachine) => {}
                Err(error) => return Err(error),
            }
        }
        let status = net.status();
        drop(net);
        drop(owners);
        for lane in wake {
            self.workers[lane].thread().unpark();
        }
        Ok(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn topology(count: u64, delay: u32, links: Option<Vec<(u64, u64)>>) -> Topology {
        Topology::build(NetworkTopology {
            trunks: vec![],
            ports: (1..=count)
                .map(|id| NetworkPort {
                    radio: None,
                    machine: id,
                    address: id,
                    segment: 1,
                    directional: links.is_some(),
                    branch: 0,
                    delay,
                })
                .collect(),
            links: links.unwrap_or_default(),
        })
        .unwrap()
    }
    fn call(operation: u32, arguments: Vec<ComputerValue>) -> ComputerHostRequest {
        ComputerHostRequest {
            scope: 0,
            merge: crate::ComputerHostMerge::Ordinary,
            operation,
            arguments: arguments.into(),
            task_id: 1,
            id: operation.into(),
            namespace: "compukters".into(),
            name: "network".into(),
            abi_major: 3,
            abi_minor: 0,
        }
    }
    fn send(to: u64, count: u8, data: &[u8]) -> ComputerHostRequest {
        let mut packet = vec![if to == 0 { 2 } else { 1 }, count];
        packet.extend_from_slice(&to.to_be_bytes());
        packet.extend_from_slice(data);
        call(1, vec![ComputerValue::ByteArray(packet.into())])
    }
    fn enqueue(to: u64, data: &[u8]) -> ComputerHostRequest {
        let mut frame = vec![1, 1];
        frame.extend_from_slice(&to.to_be_bytes());
        frame.extend_from_slice(data);
        call(
            13,
            vec![
                ComputerValue::I32(0),
                ComputerValue::ByteArray(frame.into()),
            ],
        )
    }

    #[test]
    fn wired_fifo_admits_once_and_parks_one_tail_under_pressure() {
        let mut n = Network::default();
        n.replace(topology(3, 1, None));
        for i in 0..4 {
            assert!(matches!(
                n.request(1, &enqueue(2, &[i])),
                Some(ReplyValue::Unit)
            ));
        }
        assert!(n.request(1, &enqueue(2, &[4])).is_none());
        assert!(matches!(
            n.request(1, &send(3, 1, &[9])),
            Some(ReplyValue::Failure(..))
        ));
        assert!(n.ready.is_empty());
        n.advance();
        assert_eq!(
            n.endpoints[&2]
                .inbox
                .iter()
                .map(|f| f.bytes[0])
                .collect::<Vec<_>>(),
            [0, 1, 2, 3, 4]
        );
        assert_eq!(n.ready.len(), 1);
        assert!(matches!(
            n.ready.front(),
            Some((1, (1, 13), ReplyValue::Unit))
        ));
        assert!(n.tx.is_empty());
    }

    #[test]
    fn secondary_fifo_drains_before_regular_write_and_ignores_stale_cancellation() {
        let mut n = Network::default();
        let mut ports: Vec<_> = topology(2, 1, None).ports.into_values().collect();
        for id in 1..=2 {
            ports.push(NetworkPort {
                machine: id | SECONDARY,
                address: id,
                segment: 2,
                ..ports[0]
            });
        }
        n.replace(
            Topology::build(NetworkTopology {
                ports,
                ..Default::default()
            })
            .unwrap(),
        );
        for (op, byte) in [(13, 7), (8, 8)] {
            let frame = ComputerValue::ByteArray(Box::new([1, 1, 0, 0, 0, 0, 0, 0, 0, 2, byte]));
            let result = n.request(1, &call(op, vec![ComputerValue::I32(1), frame]));
            if op == 13 {
                assert!(matches!(result, Some(ReplyValue::Unit)));
                n.cancel(1, (1, 13));
            } else {
                assert!(result.is_none());
            }
        }
        n.advance();
        assert_eq!(n.ready.len(), 1);
        assert!(matches!(n.ready[0],(id,(1,8),ReplyValue::Unit) if id == 1 | SECONDARY));
        assert_eq!(
            n.endpoints[&(2 | SECONDARY)]
                .inbox
                .iter()
                .map(|f| f.bytes[0])
                .collect::<Vec<_>>(),
            [7, 8]
        );
        assert!(n.endpoints[&2].inbox.is_empty());
    }

    #[test]
    fn wired_fifo_shares_the_nic_rate_and_obeys_the_byte_limit() {
        let mut n = Network::default();
        n.replace(topology(2, 1, None));
        assert!(matches!(
            n.request(1, &enqueue(2, &[1; 3000])),
            Some(ReplyValue::Unit)
        ));
        assert!(n.request(1, &enqueue(2, &[2; 1200])).is_none());
        for tick in 1..=4 {
            n.advance();
            assert!(n.ready.is_empty());
            assert_eq!(n.delivered, u64::from(tick >= 3));
        }
        n.advance();
        assert_eq!((n.delivered, n.ready.len()), (2, 1));
    }

    #[test]
    fn wired_fifo_cancellation_is_scoped_and_replacement_does_not_redirect() {
        let mut n = Network::default();
        n.replace(topology(3, 1, None));
        for to in [3, 2, 3] {
            assert!(matches!(
                n.request(1, &enqueue(to, &[7])),
                Some(ReplyValue::Unit)
            ));
        }
        assert!(n.request(1, &send(2, 1, &[8])).is_none());
        n.cancel(1, (1, 1));
        n.replace(topology(2, 1, None));
        n.replace(topology(3, 1, None));
        n.advance();
        assert_eq!((n.delivered, n.dropped, n.ready.len()), (1, 2, 0));
        assert_eq!(n.endpoints[&2].inbox[0].bytes[0], 7);
        assert!(n.endpoints[&3].inbox.is_empty());
    }

    #[test]
    fn wired_fifo_rejects_radio_batches_broadcasts_and_malformed_envelopes() {
        let mut n = Network::default();
        n.replace(topology(2, 1, None));
        for (index, kind, count, to) in [
            (0, 2, 1, 0u64),
            (0, 1, 2, 2),
            (0, 1, 1, 1),
            (2, 1, 1, 2),
            (-1, 1, 1, 2),
        ] {
            let mut frame = vec![kind, count];
            frame.extend_from_slice(&to.to_be_bytes());
            let request = call(
                13,
                vec![
                    ComputerValue::I32(index),
                    ComputerValue::ByteArray(frame.into()),
                ],
            );
            assert!(matches!(
                n.request(1, &request),
                Some(ReplyValue::Failure(..))
            ));
        }
        assert!(matches!(
            n.request(1, &enqueue(2, &[0; MAX_PACKET])),
            Some(ReplyValue::Failure(..))
        ));
        assert!(n.tx.is_empty());
    }

    #[test]
    fn wired_fifo_gives_each_sender_a_turn_before_a_second_packet() {
        let mut n = Network::default();
        n.replace(topology(65, 1, None));
        for id in 1..=64 {
            for b in 0..2 {
                assert!(matches!(
                    n.request(id, &enqueue(65, &[b])),
                    Some(ReplyValue::Unit)
                ));
            }
        }
        n.advance();
        assert_eq!(n.tx.len(), 64);
        assert!(n.tx.values().all(|q| q.len() == 1 && q[0].data[0] == 1));
        n.advance();
        assert!(n.tx.is_empty());
        assert_eq!(n.delivered + n.dropped, 128);
    }

    #[test]
    fn wired_fifo_cannot_follow_a_rewired_switch_or_resume_a_detached_writer_twice() {
        let switch = |peer| {
            let ports = [1, peer]
                .into_iter()
                .enumerate()
                .map(|(i, machine)| NetworkPort {
                    machine,
                    segment: 1,
                    address: i as u64 + 1,
                    branch: i as u8 + 1,
                    delay: 1,
                    directional: false,
                    radio: None,
                })
                .collect();
            Topology::build(NetworkTopology {
                ports,
                ..Default::default()
            })
            .unwrap()
        };
        let mut n = Network::default();
        n.replace(switch(2));
        for _ in 0..TX_DEPTH {
            assert!(matches!(
                n.request(1, &enqueue(2, &[7])),
                Some(ReplyValue::Unit)
            ));
        }
        assert!(n.request(1, &enqueue(2, &[8])).is_none());
        n.replace(switch(3));
        n.advance();
        assert!(n.tx.is_empty());
        assert_eq!((n.delivered, n.dropped, n.ready.len()), (0, 4, 1));
        assert!(matches!(
            n.ready.front(),
            Some((1, (1, 13), ReplyValue::Failure(..)))
        ));
    }

    fn events(net: &mut Network, mask: i32, deadline: i64) -> ComputerHostRequest {
        use ComputerValue::{I32, I64};
        let mut args = vec![I32(mask), I64(deadline)];
        for index in 0..3 {
            let Some(ReplyValue::I64(generation)) = net.request(1, &call(7, vec![I32(index)]))
            else {
                panic!("generation")
            };
            args.push(I64(generation));
        }
        call(12, args)
    }

    #[test]
    fn events_coalesce_interfaces_at_deadline_without_consuming_input() {
        let mut net = Network::default();
        let mut ports: Vec<_> = topology(2, 1, None).ports.into_values().collect();
        ports.extend([
            NetworkPort {
                machine: 1 | SECONDARY,
                address: 11,
                segment: 2,
                ..ports[0]
            },
            NetworkPort {
                machine: 3,
                address: 3,
                segment: 2,
                ..ports[0]
            },
        ]);
        net.replace(
            Topology::build(NetworkTopology {
                ports,
                links: vec![],
                trunks: vec![],
            })
            .unwrap(),
        );
        let request = events(&mut net, 7, 1);
        assert!(net.wait_events(1, &request, 0).is_none());
        assert!(net.request(2, &send(1, 1, &[10])).is_none());
        assert!(net.request(3, &send(11, 1, &[20])).is_none());
        net.advance();
        assert_eq!(net.waiting, 0);
        assert!(net
            .ready
            .iter()
            .any(|(id, k, v)| *id == 1 && *k == (1, 12) && matches!(v, ReplyValue::I32(3))));
        assert!(!net.release_events(1, (1, 12)));
        assert!(matches!(
            net.wait_events(1, &request, 64),
            Some(ReplyValue::I32(67))
        ));
        assert!(matches!(net.read(1),ReplyValue::Bytes(b) if b[10]==10));
        assert!(matches!(net.read(1|SECONDARY),ReplyValue::Bytes(b) if b[10]==20));
        assert!(matches!(
            net.wait_events(1, &request, 0),
            Some(ReplyValue::I32(0))
        ));
    }

    #[test]
    fn isolated_port_does_not_signal_unreadable_frames() {
        let mut net = Network::default();
        net.replace(topology(2, 1, None));
        assert!(net.request(2, &send(1, 1, &[10])).is_none());
        net.advance();
        net.replace(topology(1, 1, None));
        let offline = events(&mut net, 1, 0);
        assert!(matches!(
            net.wait_events(1, &offline, 0),
            Some(ReplyValue::I32(0))
        ));
    }

    #[test]
    fn events_track_loss_reconnect_and_radio_tuning() {
        let mut net = Network::default();
        net.replace(topology(2, 1, None));
        let request = events(&mut net, 7, -1);
        assert!(net.wait_events(1, &request, 0).is_none());
        net.replace(topology(1, 1, None));
        assert!(matches!(
            net.ready.pop_front(),
            Some((1, _, ReplyValue::I32(8)))
        ));
        let offline = events(&mut net, 7, -1);
        assert!(net.wait_events(1, &offline, 0).is_none());
        let mut ports: Vec<_> = topology(2, 1, None).ports.into_values().collect();
        ports.push(NetworkPort {
            machine: 1 | RADIO,
            segment: 3,
            radio: Some(Radio::builtin([0; 3])),
            directional: true,
            ..ports[0]
        });
        net.replace(
            Topology::build(NetworkTopology {
                ports,
                links: vec![],
                trunks: vec![],
            })
            .unwrap(),
        );
        assert!(matches!(
            net.ready.pop_front(),
            Some((1, _, ReplyValue::I32(8)))
        ));
        // Reconnecting before registration must also be visible.
        assert!(matches!(
            net.wait_events(1, &request, 0),
            Some(ReplyValue::I32(8))
        ));
        let radio = events(&mut net, 4, -1);
        assert!(net.wait_events(1, &radio, 0).is_none());
        net.request(1, &call(11, vec![ComputerValue::I32(7)]));
        assert!(matches!(
            net.ready.pop_front(),
            Some((1, _, ReplyValue::I32(32)))
        ));
        assert_eq!(net.waiting, 0);
    }

    #[test]
    fn event_wait_limits_cancellation_and_idle_expiry() {
        let mut net = Network::default();
        net.replace(topology(2, 1, None));
        for (mask, due) in [(-1, 1), (8, 1), (1, -2)] {
            let bad = events(&mut net, mask, due);
            assert!(matches!(
                net.wait_events(1, &bad, 0),
                Some(ReplyValue::Failure(..))
            ));
        }
        assert!(matches!(
            net.wait_events(1, &call(12, vec![]), 0),
            Some(ReplyValue::Failure(..))
        ));
        let mut request = events(&mut net, 0, 2);
        for id in 1..=4 {
            request.id = id;
            assert!(net.wait_events(1, &request, 0).is_none());
        }
        request.id = 5;
        assert!(matches!(
            net.wait_events(1, &request, 0),
            Some(ReplyValue::Failure(..))
        ));
        net.cancel(1, (1, 1));
        assert!(net.release_events(1, (1, 2)));
        net.advance();
        assert!(net.ready.is_empty());
        net.advance();
        assert_eq!(net.ready.len(), 2);
        assert!(net
            .ready
            .iter()
            .all(|(_, _, v)| matches!(v, ReplyValue::I32(0))));
        assert_eq!(net.waiting, 0);
        let forever = events(&mut net, 7, -1);
        assert!(net.wait_events(1, &forever, 0).is_none());
        net.remove(1);
        assert_eq!(net.waiting, 0);
        assert!(net.ready.is_empty());
    }
    #[test]
    fn generation_tracks_live_connection_across_clock_resets() {
        let generation = |net: &mut Network| {
            let Some(ReplyValue::I64(token)) =
                net.request(1, &call(7, vec![ComputerValue::I32(0)]))
            else {
                panic!("expected link generation")
            };
            token
        };
        let mut net = Network::default();
        net.replace(topology(2, 1, None));
        let original = generation(&mut net);
        assert_ne!(original, 0);
        net.replace(topology(3, 1, None));
        assert_eq!(original, generation(&mut net));
        net.replace(topology(1, 1, None));
        assert_eq!(0, generation(&mut net));
        net.replace(topology(2, 1, None));
        assert_ne!(original, generation(&mut net));
        let mut restored = Network::default();
        restored.replace(topology(2, 1, None));
        assert_ne!(original, generation(&mut restored));
    }

    #[test]
    fn mobile_radio_preserves_pending_io_and_updates_geometry_atomically() {
        let mut net = Network::default();
        let topology = |x| {
            Topology::build(NetworkTopology {
                ports: (1..=2)
                    .map(|id| NetworkPort {
                        machine: id | RADIO,
                        address: id,
                        segment: 1,
                        delay: 1,
                        branch: 0,
                        directional: true,
                        radio: Some(Radio::builtin([if id == 1 { 0 } else { x }, 0, 0])),
                    })
                    .collect(),
                ..Default::default()
            })
            .unwrap()
        };
        net.replace(topology(1));
        for id in 1..=2 {
            net.request(id, &call(11, vec![ComputerValue::I32(7)]));
        }
        let generation = call(7, vec![ComputerValue::I32(2)]);
        let Some(ReplyValue::I64(token)) = net.request(2, &generation) else {
            panic!()
        };
        assert!(net.request(2, &wait(2, 100, false)).is_none());
        let mut packet = send(0, 1, &[42]);
        packet.operation = 8;
        packet.arguments = vec![ComputerValue::I32(2), packet.arguments[0].clone()].into();
        assert!(net.request(1, &packet).is_none());
        let mut slots = [[0; 24]; 1];
        net.paths(&mut slots);
        net.sample(1, 2, 100);
        for bad in [2, 3, RADIO | 1] {
            assert!(net.move_radios(&[(2, [500; 3]), (bad, [1; 3])]).is_err());
            assert_eq!(
                net.topology.ports[&(2 | RADIO)].radio.unwrap().position,
                [1, 0, 0]
            );
        }
        net.move_radios(&[(2, [2, 0, 0])]).unwrap();
        net.replace(topology(-64));
        assert_eq!(net.waiting, 1);
        assert!(matches!(net.request(2,&generation),Some(ReplyValue::I64(t)) if t==token));
        net.paths(&mut slots);
        assert_eq!(slots[0][8], 2);
        net.sample(1, 2, 0);
        net.advance();
        assert_eq!(net.delivered, 1);
        assert_eq!(net.waiting, 0);
        assert_eq!(net.endpoints[&(2 | RADIO)].last_signal, 1);
        for (x, n) in [(-65, 0), (64, 1), (500, 0), (-1, 1)] {
            net.move_radios(&[(2, [x, 0, 0])]).unwrap();
            assert!(net.request(1, &packet).is_none());
            assert_eq!(net.tx[&(1 | RADIO)][0].targets.len(), n);
            net.paths(&mut slots);
            if n == 1 {
                net.sample(1, 2, 0);
            }
            net.advance();
        }
    }

    #[test]
    fn radio_is_opt_in_and_direct_per_channel_and_world() {
        let mut net = Network::default();
        net.replace(
            Topology::build(NetworkTopology {
                ports: (1..=6)
                    .map(|id| NetworkPort {
                        machine: id | RADIO,
                        address: id,
                        delay: 1,
                        directional: true,
                        branch: 0,
                        segment: if id == 6 { 2 } else { 1 },
                        radio: Some(Radio::builtin([
                            0,
                            if id == 2 {
                                64
                            } else if id == 3 {
                                65
                            } else {
                                0
                            },
                            0,
                        ])),
                    })
                    .collect(),
                ..Default::default()
            })
            .unwrap(),
        );
        let tune = |ch| call(11, vec![ComputerValue::I32(ch)]);
        let mut packet = send(0, 1, &[42]);
        packet.operation = 8;
        packet.arguments = vec![ComputerValue::I32(2), packet.arguments[0].clone()].into();
        assert!(matches!(
            net.request(1, &packet),
            Some(ReplyValue::Failure(..))
        ));
        for id in [1, 2, 3, 4, 6] {
            net.request(id, &tune(if id == 4 { 2 } else { 1 }));
        }
        assert!(net.request(1, &packet).is_none());
        assert_eq!(net.tx[&(1 | RADIO)][0].targets, vec![2 | RADIO]);
        net.advance();
        assert_eq!(net.endpoints[&(2 | RADIO)].inbox.len(), 1);
        assert!(matches!(
            net.request(2, &tune(-2)),
            Some(ReplyValue::I32(1))
        ));
        net.request(3, &tune(0));
        // A powered beacon reaches the third radio across the old boundary.
        let mut source = net.topology.ports[&(1 | RADIO)];
        source.radio.as_mut().unwrap().power_mw = 400;
        let peers = net
            .topology
            .ports
            .values()
            .copied()
            .filter(|p| p.machine != source.machine);
        net.replace(
            Topology::build(NetworkTopology {
                ports: peers.chain([source]).collect(),
                ..Default::default()
            })
            .unwrap(),
        );
        net.request(3, &tune(1));
        assert!(net.request(1, &packet).is_none());
        assert!(net.tx[&(1 | RADIO)][0].targets.contains(&(3 | RADIO)));
        net.advance();
        assert_eq!(net.endpoints[&(3 | RADIO)].inbox.len(), 1);
        assert!(net.request(3, &packet).is_none());
        assert!(!net.tx[&(3 | RADIO)][0].targets.contains(&(1 | RADIO)));
        net.advance();
    }

    #[test]
    fn moving_broadcast_keeps_samples_while_waiting_for_air() {
        let mut net = Network::default();
        let ports = (1..=42)
            .map(|id| NetworkPort {
                machine: id | RADIO,
                address: 43 - id,
                delay: 1,
                directional: true,
                branch: 0,
                segment: 1,
                radio: Some(Radio::builtin([id as i32, 0, 0])),
            })
            .collect();
        net.replace(
            Topology::build(NetworkTopology {
                ports,
                ..Default::default()
            })
            .unwrap(),
        );
        for id in 1..=42 {
            net.request(id, &call(11, vec![ComputerValue::I32(1)]));
        }
        let packet = |address| {
            let mut p = send(address, 1, &[42]);
            p.operation = 8;
            p.arguments = vec![ComputerValue::I32(2), p.arguments[0].clone()].into();
            p
        };
        let mut slots = [[0; 24]; 32];
        // A has the highest ID, so after a partial survey the rotation
        // wraps to B on even ticks. Each step visits a fresh position.
        net.request(42, &packet(0));
        let mut measured = 0;
        for tick in 1..=200 {
            net.move_radios(&[(42, [tick % 10 - 5, tick / 10, 0])])
                .unwrap();
            if tick % 2 == 0 {
                assert!(net.request(1, &packet(41)).is_none());
            }
            net.paths(&mut slots);
            for s in slots.iter().take_while(|s| s[0] != 0) {
                if s[0] == 42 {
                    measured += 1;
                }
                net.sample(s[0].into(), s[8].into(), 0);
            }
            net.advance();
            if !net.tx.contains_key(&(42 | RADIO)) {
                break;
            }
        }
        assert_eq!(net.tick, 3, "measured {measured} paths");
        assert_eq!(measured, 41);
        assert_eq!(net.delivered, 42);
    }

    #[test]
    fn moving_broadcasts_share_only_observed_voxels() {
        let mut net = Network::default();
        let ports = (1..=42)
            .map(|id| NetworkPort {
                machine: id | RADIO,
                address: 43 - id,
                delay: 1,
                directional: true,
                branch: 0,
                segment: 1,
                radio: Some(Radio::builtin([id as i32, 0, 0])),
            })
            .collect();
        net.replace(
            Topology::build(NetworkTopology {
                ports,
                ..Default::default()
            })
            .unwrap(),
        );
        for id in 1..=42 {
            net.request(id, &call(11, vec![ComputerValue::I32(1)]));
        }
        let packet = |address| {
            let mut p = send(address, 1, &[42]);
            p.operation = 8;
            p.arguments = vec![ComputerValue::I32(2), p.arguments[0].clone()].into();
            p
        };

        let mut slots = [[0; 24]; 64];
        assert!(net.request(1, &packet(0)).is_none());
        net.obstacle_batch(12, &mut slots).unwrap();
        // Forty-one receivers along one line, forty distinct interior blocks.
        assert_eq!(slots.iter().filter(|s| s[20] == 4).count(), 40);
        for slot in &mut slots[..40] {
            slot[20] = 0;
        }
        slots[39][20] = 7;
        assert!(net.obstacle_batch(13, &mut slots[..40]).is_err());
        slots[39][20] = 0;
        net.obstacle_batch(13, &mut slots[..40]).unwrap();
        net.advance();
        assert!(net.tx.is_empty());
        net.move_radios(&[(1, [0, 0, 0])]).unwrap();
        assert!(net.request(1, &packet(0)).is_none());
        net.obstacle_batch(12, &mut slots).unwrap();
        assert_eq!(slots[0][8], 1);
        assert_eq!(slots[1], [0; 24]);
        slots[0][20] = 0;
        net.obstacle_batch(13, &mut slots[..1]).unwrap();
        net.advance();
        assert!(net.tx.is_empty());
        assert_eq!(net.delivered, 82);
    }

    #[test]
    fn radio_survey_pages_keep_address_order_and_skip_warm_paths() {
        let mut net = Network::default();
        let ports = (1..=42)
            .map(|id| NetworkPort {
                machine: id | RADIO,
                address: 43 - id,
                delay: 1,
                directional: true,
                branch: 0,
                segment: 1,
                radio: Some(Radio::builtin([id as i32, 0, 0])),
            })
            .collect();
        net.replace(
            Topology::build(NetworkTopology {
                ports,
                ..Default::default()
            })
            .unwrap(),
        );
        for id in 1..=42 {
            net.request(id, &call(11, vec![ComputerValue::I32(1)]));
        }
        let packet = |address| {
            let mut p = send(address, 1, &[42]);
            p.operation = 8;
            p.arguments = vec![ComputerValue::I32(2), p.arguments[0].clone()].into();
            p
        };
        let mut slots = [[0; 24]; 32];
        // Warm a path in the middle of the subsequent broadcast.
        assert!(net.request(1, &packet(10)).is_none());
        net.paths(&mut slots);
        net.sample(1, 33, 12);
        net.advance();
        assert!(net.request(1, &packet(0)).is_none());
        let mut requested = Vec::new();
        for count in [32, 8] {
            net.paths(&mut slots);
            assert_eq!(slots.iter().filter(|s| s[0] != 0).count(), count);
            for s in &slots[..count] {
                requested.push(s[8]);
                net.sample(1, s[8].into(), 0);
            }
            net.advance();
        }
        assert_eq!(
            requested,
            (2..=42).rev().filter(|&id| id != 33).collect::<Vec<_>>()
        );
        assert!(net.tx.is_empty());
        // Move at every tick of a cold survey. The second page must progress.
        net.move_radios(&[(1, [-1, 0, 0])]).unwrap();
        assert!(net.request(1, &packet(0)).is_none());
        for (x, count) in [(-2, 32), (-3, 9)] {
            net.move_radios(&[(1, [x, 0, 0])]).unwrap();
            net.paths(&mut slots);
            assert_eq!(slots.iter().filter(|s| s[0] != 0).count(), count);
            for s in &slots[..count] {
                net.sample(1, s[8].into(), 0);
            }
            net.advance();
        }
        assert!(net.tx.is_empty());
        net.move_radios(&[(1, [1, 0, 0])]).unwrap();
        net.remove(3);
        assert!(net.request(1, &packet(0)).is_none());
        assert_eq!(net.tx[&(1 | RADIO)][0].targets.len(), 40);
        net.paths(&mut slots);
        assert_eq!(slots, [[0; 24]; 32]);
    }

    #[test]
    fn radio_surveys_wait_for_samples_then_serialize_nearby_senders() {
        let mut net = Network::default();
        net.replace(
            Topology::build(NetworkTopology {
                ports: (1..=2)
                    .map(|id| NetworkPort {
                        machine: id | RADIO,
                        address: id,
                        delay: 1,
                        directional: true,
                        branch: 0,
                        segment: 1,
                        radio: Some(Radio::builtin([id as i32 * 64, 0, 0])),
                    })
                    .collect(),
                ..Default::default()
            })
            .unwrap(),
        );
        let tune = |ch| call(11, vec![ComputerValue::I32(ch)]);
        for id in 1..=2 {
            net.request(id, &tune(1));
        }
        let mut packet = send(0, 1, &[42]);
        packet.operation = 8;
        packet.arguments = vec![ComputerValue::I32(2), packet.arguments[0].clone()].into();
        let mut slots = [[0; 24]; 2];
        net.paths(&mut slots);
        assert!(net.request(1, &packet).is_none());
        assert!(net.request(2, &packet).is_none());
        net.advance();
        assert_eq!(net.tx.len(), 2);
        net.paths(&mut slots);
        assert_eq!(slots[1], [0; 24], "reverse path should share the sample");
        for slot in slots {
            net.sample(slot[0].into(), slot[8].into(), 12);
        }
        net.advance();
        assert_eq!(net.tx.len(), 1);
        assert_eq!(net.endpoints.values().map(|e| e.busy_ticks).sum::<i32>(), 1);
        net.advance();
        assert!(net.tx.is_empty());
        assert_eq!(net.delivered, 0);
        assert!(net.request(2, &packet).is_none());
        net.paths(&mut slots);
        assert_eq!(slots, [[0; 24]; 2]);
        net.advance();
        assert!(net.tx.is_empty());
        assert_eq!(net.delivered, 0);
        let mut moved = net.topology.ports.values().copied().collect::<Vec<_>>();
        moved
            .iter_mut()
            .find(|p| p.machine == (2 | RADIO))
            .unwrap()
            .radio
            .as_mut()
            .unwrap()
            .position[0] -= 1;
        net.replace(
            Topology::build(NetworkTopology {
                ports: moved,
                ..Default::default()
            })
            .unwrap(),
        );
        assert!(net.request(1, &packet).is_none());
        net.paths(&mut slots);
        assert_eq!(slots[0][0], 1);
        assert_eq!(slots[0][8], 2);
        net.sample(1, 2, 100);
        net.advance();
        net.request(2, &tune(0));
        assert!(net.endpoints[&(2 | RADIO)].inbox.is_empty());
        assert!(net.request(1, &packet).is_none());
        assert!(net.tx[&(1 | RADIO)][0].targets.is_empty());
    }
    #[test]
    fn directional_setup_then_aim_return_beam() {
        let mut net = Network::default();
        net.replace(topology(2, 1, Some(vec![(1, 2)])));
        for id in [1, 2] {
            assert!(net.request(id, &call(2, vec![])).is_none());
            assert!(net.request(id, &send(3 - id, 1, &[42])).is_none());
        }
        net.advance();
        assert_eq!((net.delivered, net.dropped, net.waiting), (1, 1, 1));
        assert!(matches!(net.ready.back(),Some((2,_,ReplyValue::Bytes(b))) if b[9..]==[1,42]));
        net.replace(topology(2, 1, Some(vec![(1, 2), (2, 1)])));
        assert!(net.request(2, &send(1, 2, &[5, 6])).is_none());
        net.advance();
        assert!(
            matches!(net.ready.back(),Some((1,_,ReplyValue::Bytes(b))) if b[1]==2 && b[9..]==[2,5,6])
        );
        assert_eq!((net.waiting, net.copies, net.bytes), (0, 0, 0));
    }
    #[test]
    fn in_flight_broadcast_cannot_be_redirected_to_a_replacement() {
        let mut net = Network::default();
        net.replace(topology(3, 3, None));
        assert!(net.request(1, &send(0, 1, &[42])).is_none());
        net.advance();
        assert_eq!((net.copies, net.bytes, net.delivered), (2, 2, 0));
        assert!(net.request(3, &call(2, vec![])).is_none());
        net.replace(topology(2, 3, None));
        assert!(net.handles(3));
        assert!(matches!(
            net.request(3, &call(0, vec![])),
            Some(ReplyValue::Bool(false))
        ));
        assert!(matches!(
            net.ready.back(),
            Some((3, _, ReplyValue::Failure(..)))
        ));
        net.replace(topology(3, 3, None));
        net.advance();
        assert_eq!(net.delivered, 0);
        net.advance();
        assert_eq!((net.delivered, net.dropped), (1, 1));
        assert!(net.endpoints[&3].inbox.is_empty());
        assert!(matches!(
            net.request(2, &call(2, vec![])),
            Some(ReplyValue::Bytes(_))
        ));
        assert_eq!((net.bytes, net.copies), (0, 0));
    }
    #[test]
    fn duplex_serializes_bytes_and_resets_idle_counters() {
        let mut net = Network::default();
        net.replace(topology(2, 1, None));
        for (src, dst) in [(1, 2), (2, 1)] {
            assert!(net.request(src, &send(dst, 1, &[0; 2020])).is_none());
        }
        net.advance();
        assert_eq!((net.delivered, net.tx.len()), (0, 2));
        let m = net.traffic[&1][0];
        assert_eq!((m.rx, m.tx), (1024, 1024));
        net.advance();
        assert_eq!(net.delivered, 2);
        let m = net.traffic[&1][0];
        assert_eq!((m.rx, m.tx), (1014, 1014));
        net.advance();
        assert!(net.traffic.is_empty());
    }

    #[test]
    fn saturated_switch_queues_count_drops_and_preserve_reverse_traffic() {
        let mut net = Network::default();
        let ports = (1..=4)
            .map(|id| NetworkPort {
                radio: None,
                machine: id,
                segment: 1,
                address: id,
                delay: 1,
                directional: false,
                branch: id as u8,
            })
            .collect();
        net.replace(
            Topology::build(NetworkTopology {
                ports,
                ..Default::default()
            })
            .unwrap(),
        );
        // Learn the sink before measuring congestion. Unknown unicast
        // would initially flood the other three output queues as well.
        assert!(net.request(4, &send(1, 1, &[1])).is_none());
        net.advance();
        net.read(1);
        for tick in 1..=40 {
            for id in 1..=3 {
                assert!(net.request(id, &send(4, 1, &[0; 1006])).is_none());
            }
            assert!(net.request(4, &send(1, 1, &[1])).is_none());
            net.advance();
            assert_eq!(net.endpoints[&1].inbox.len(), 1);
            net.read(1);
            net.read(4);
            let port = net.traffic[&1][3];
            assert_eq!((port.rx, port.tx), (64, 1024));
            if tick == 40 {
                assert_eq!(net.outputs[&(1, 4)].len(), 63);
                assert_eq!(port.dropped, 2);
            }
        }
    }

    #[test]
    fn rotating_contenders_and_bounded_inbox() {
        let mut net = Network::default();
        net.replace(topology(6, 1, None));
        let batch = send(6, 16, &[0; 16]);
        for id in (1..=5).rev() {
            assert!(net.request(id, &batch).is_none());
        }
        net.advance();
        assert_eq!((net.tx.len(), net.copies, net.dropped), (1, 16, 48));
        assert!(net.tx.contains_key(&5));
        assert!(matches!(net.read(6),ReplyValue::Bytes(b) if b[9]==1));
        for id in 1..=4 {
            assert!(net.request(id, &batch).is_none());
        }
        net.advance();
        assert!(matches!(net.read(6),ReplyValue::Bytes(b) if b[9]==5));
        assert_eq!((net.copies, net.bytes), (0, 0));
    }
    #[test]
    fn invalid_requests_cancellation_and_fanout_limits() {
        let mut net = Network::default();
        net.replace(topology(1024, 1, None));
        for bad in [
            send(1, 1, &[]),
            send(2, 0, &[]),
            send(2, 2, &[1]),
            send(2, 17, &[]),
            send(2, 1, &[0; 4087]),
            send(0, 2, &[]),
        ] {
            assert!(matches!(
                net.request(1, &bad),
                Some(ReplyValue::Failure(..))
            ));
        }
        assert!(net.request(2, &call(2, vec![])).is_none());
        net.cancel(2, (1, 2));
        assert!(net.request(1, &send(0, 1, &[0; 4096 - HEADER])).is_none());
        net.advance();
        assert!(matches!(
            net.ready.back(),
            Some((1, _, ReplyValue::Failure(..)))
        ));
        assert_eq!((net.waiting, net.copies, net.bytes), (0, 0, 0));
        for id in 1..=5 {
            assert!(net.request(id, &send(0, 1, &[])).is_none());
        }
        net.advance();
        assert_eq!(net.copies, 4092);
        assert_eq!(
            net.ready
                .iter()
                .filter(|(_, _, v)| matches!(v, ReplyValue::Failure(..)))
                .count(),
            2
        );
        net.remove(3);
        assert!(!net.handles(3));
    }

    #[test]
    fn address_survives_disconnect_and_unknown_peers_are_not_an_oracle() {
        let mut net = Network::default();
        net.replace(topology(1, 1, None));
        assert!(matches!(
            net.request(1, &call(3, vec![])),
            Some(ReplyValue::I64(1))
        ));
        assert!(matches!(
            net.request(1, &call(0, vec![])),
            Some(ReplyValue::Bool(false))
        ));
        assert!(matches!(
            net.request(1, &call(2, vec![])),
            Some(ReplyValue::Failure(..))
        ));
        net.replace(topology(3, 1, None));
        assert!(net.request(1, &send(99, 1, &[42])).is_none());
        net.advance();
        assert!(matches!(
            net.ready.pop_front(),
            Some((1, _, ReplyValue::Unit))
        ));
        assert_eq!((net.delivered, net.dropped, net.copies), (0, 1, 0));
        for n in 1..=2 {
            assert!(net.request(1, &send(2, 1, &[n])).is_none());
            net.advance();
        }
        // Separate IP packets must not silently become one envelope.
        for n in 1..=2 {
            assert!(matches!(net.read(2), ReplyValue::Bytes(b) if b[1]==1 && b[10..]==[n]));
        }
        assert!(net.endpoints[&3].inbox.is_empty());
    }

    fn wait(port: i32, timeout: i32, listen: bool) -> ComputerHostRequest {
        call(
            4,
            vec![
                ComputerValue::I32(port),
                ComputerValue::I32(timeout),
                ComputerValue::Bool(listen),
            ],
        )
    }

    fn interruptible(nic: i32, ticks: i32) -> ComputerHostRequest {
        call(9, vec![ComputerValue::I32(nic), ComputerValue::I32(ticks)])
    }

    #[test]
    fn mailbox_interrupt_claims_only_a_still_parked_read() {
        let mut net = Network::default();
        net.replace(topology(2, 1, None));
        let key = (1, 9);
        assert!(net.request(2, &interruptible(0, 3)).is_none());
        assert!(!net.interrupt_read(2, (2, 9)));
        assert!(net.interrupt_read(2, key));
        assert!(!net.interrupt_read(2, key));
        assert_eq!(net.waiting, 0);
        assert!(net.deadlines.is_empty());
        assert!(net.request(1, &send(2, 1, &[42])).is_none());
        net.advance();
        assert!(
            matches!(net.request(2, &interruptible(0, 0)), Some(ReplyValue::Bytes(b)) if b[10] == 42)
        );
        assert!(net.request(2, &interruptible(0, 3)).is_none());
        assert!(net.request(1, &send(2, 1, &[43])).is_none());
        net.advance();
        // A delivery already queued on the control side wins. Its bytes cannot be discarded.
        assert!(!net.interrupt_read(2, key));
        assert!(matches!(net.ready.back(), Some((2, (1, 9), ReplyValue::Bytes(b))) if b[10] == 43));
        assert_eq!(net.waiting, 0);
    }

    #[test]
    fn mailbox_read_validates_and_obeys_deadline_and_disconnect() {
        let mut net = Network::default();
        net.replace(topology(2, 1, None));
        for (port, ticks) in [(-1, 1), (2, 0), (0, -1), (0, 65536)] {
            assert!(matches!(
                net.request(1, &interruptible(port, ticks)),
                Some(ReplyValue::Failure(..))
            ));
        }
        assert!(net.request(1, &interruptible(0, 2)).is_none());
        net.advance();
        assert_eq!(net.waiting, 1);
        net.advance();
        assert!(
            matches!(net.ready.pop_front(), Some((1, (1, 9), ReplyValue::Bytes(b))) if b.is_empty())
        );
        assert!(net.request(1, &interruptible(0, 2)).is_none());
        net.replace(Topology::default());
        assert!(!net.interrupt_read(1, (1, 9)));
        assert!(matches!(
            net.ready.pop_front(),
            Some((1, (1, 9), ReplyValue::Failure(..)))
        ));
        assert_eq!(net.waiting, 0);
    }

    #[test]
    fn mailbox_read_detects_loss_of_last_neighbor_even_if_port_stays() {
        for removed in [false, true] {
            let mut net = Network::default();
            net.replace(topology(2, 1, None));
            assert!(net.request(1, &interruptible(0, 65535)).is_none());
            if removed {
                net.remove(2);
            } else {
                net.replace(topology(1, 1, None));
            }
            assert_eq!(net.waiting, 0);
            assert!(matches!(
                net.ready.pop_front(),
                Some((1, (1, 9), ReplyValue::Failure(..)))
            ));
            assert!(net.deadlines.is_empty());
            net.replace(topology(2, 1, None));
            assert!(net.request(1, &interruptible(0, 2)).is_none());
        }
    }

    fn cascade(trunks: Vec<(u64, u64)>) -> Topology {
        Topology::build(NetworkTopology {
            ports: (1..=3)
                .map(|id| NetworkPort {
                    radio: None,
                    machine: id,
                    address: id,
                    segment: id,
                    branch: 1,
                    delay: 1,
                    directional: false,
                })
                .collect(),
            links: vec![],
            trunks,
        })
        .unwrap()
    }

    #[test]
    fn cascaded_bridges_learn_per_hop_and_fail_over_without_broadcast_loops() {
        let mut net = Network::default();
        // Socket encoding is (bridge << 2) | zero-based port.
        net.replace(cascade(vec![(5, 9), (10, 13)]));
        assert!(net.request(1, &send(3, 1, &[42])).is_none());
        net.advance();
        assert!(net.endpoints[&3].inbox.is_empty());
        net.advance();
        assert!(net.endpoints[&3].inbox.is_empty());
        net.advance();
        assert_eq!(net.endpoints[&3].inbox.len(), 1);
        assert_eq!(net.topology.segments[&2].learned[&1].0, 2);
        assert_eq!(net.topology.segments[&3].learned[&1].0, 2);
        net.replace(cascade(vec![(5, 9), (10, 13), (6, 14)]));
        net.request(1, &send(0, 1, &[9]));
        for _ in 0..6 {
            net.advance();
        }
        assert_eq!(net.endpoints[&3].inbox.len(), 2);
        assert_eq!(net.endpoints[&2].inbox.len(), 1);
        assert!(net.outputs.is_empty());
        net.replace(cascade(vec![(10, 13), (6, 14)]));
        net.request(1, &send(2, 1, &[8]));
        for _ in 0..3 {
            net.advance();
        }
        assert_eq!(net.endpoints[&2].inbox.len(), 2);
    }

    #[test]
    fn unplugging_access_port_preserves_other_queue_and_learning() {
        let mut net = Network::default();
        let ports = |count: u64| {
            Topology::build(NetworkTopology {
                ports: (1..=count)
                    .map(|id| NetworkPort {
                        radio: None,
                        machine: id,
                        address: id,
                        segment: 1,
                        delay: 1,
                        branch: id as u8,
                        directional: false,
                    })
                    .collect(),
                ..Default::default()
            })
            .unwrap()
        };
        net.replace(ports(4));
        for id in [3, 4] {
            net.request(id, &send(1, 1, &[1]));
            net.advance();
        }
        for id in [1, 2] {
            net.request(id, &send(3, 1, &[0; 1006]));
        }
        net.advance();
        assert_eq!(net.outputs[&(1, 3)].len(), 1);
        net.replace(ports(3));
        let table = &net.topology.segments[&1].learned;
        assert!(table.contains_key(&1) && table.contains_key(&2) && table.contains_key(&3));
        assert!(!table.contains_key(&4));
        net.advance();
        assert_eq!(net.endpoints[&3].inbox.len(), 2);
    }

    #[test]
    fn unrelated_trunk_change_preserves_delivery_and_learning() {
        let mut net = Network::default();
        net.replace(cascade(vec![(5, 9), (10, 13)]));
        net.request(1, &send(3, 1, &[42]));
        net.advance();
        net.replace(cascade(vec![(5, 9), (10, 13), (16, 20)]));
        assert!(net.topology.segments[&2].learned.contains_key(&1));
        net.advance();
        net.advance();
        assert_eq!(net.endpoints[&3].inbox.len(), 1);
    }

    #[test]
    fn trunk_cut_discards_queued_frames() {
        let mut net = Network::default();
        net.replace(cascade(vec![(5, 9), (10, 13)]));
        net.request(1, &send(3, 1, &[42]));
        net.advance();
        net.replace(cascade(vec![(5, 9)]));
        for _ in 0..4 {
            net.advance();
        }
        assert!(net.endpoints[&3].inbox.is_empty());
        assert_eq!((net.copies, net.bytes), (0, 0));
    }

    #[test]
    fn switch_floods_unknown_then_keeps_known_unicast_off_other_branches() {
        let mut net = Network::default();
        let ports = [1, 2, 3, 3]
            .into_iter()
            .enumerate()
            .map(|(i, branch)| NetworkPort {
                radio: None,
                machine: i as u64 + 1,
                address: i as u64 + 1,
                segment: 1,
                delay: 1,
                branch,
                directional: false,
            })
            .collect();
        net.replace(
            Topology::build(NetworkTopology {
                trunks: vec![],
                ports,
                links: vec![],
            })
            .unwrap(),
        );
        assert!(net.request(4, &wait(0, 1, true)).is_none());
        assert!(net.request(1, &send(2, 1, &[42])).is_none());
        net.advance();
        assert!(net
            .ready
            .iter()
            .any(|(to, _, v)| *to == 4
                && matches!(v,ReplyValue::Bytes(b) if b[9]==1 && b[17..]==[2,42])));
        assert_eq!(net.topology.segments[&1].learned.len(), 1);
        assert_eq!(net.activity[&1], 7);
        net.ready.clear();
        assert!(net.request(2, &send(1, 1, &[24])).is_none());
        net.advance();
        assert!(net.request(4, &wait(0, 1, true)).is_none());
        assert!(net.request(1, &send(2, 1, &[21])).is_none());
        net.advance();
        assert!(net
            .ready
            .iter()
            .any(|(to, _, v)| *to == 4 && matches!(v,ReplyValue::Bytes(b) if b.is_empty())));
        assert_eq!(net.activity[&1], 3);
        assert!(net.request(4, &wait(0, 2, true)).is_none());
        assert!(net.request(3, &send(2, 1, &[10])).is_none());
        net.advance();
        assert!(net
            .ready
            .iter()
            .any(|(to, _, v)| *to == 4
                && matches!(v,ReplyValue::Bytes(b) if b.len()==19 && b[18]==10)));
        assert!(!net.topology.segments[&1].learned.contains_key(&4));
        assert_eq!(net.waiting, 0);
    }

    #[test]
    fn secondary_nic_and_deadlines_are_independent() {
        let mut ports: Vec<_> = topology(2, 1, None).ports.into_values().collect();
        for machine in [1 | SECONDARY, 3] {
            ports.push(NetworkPort {
                radio: None,
                machine,
                address: machine,
                segment: 2,
                delay: 1,
                directional: false,
                branch: 0,
            });
        }
        let mut net = Network::default();
        net.replace(
            Topology::build(NetworkTopology {
                trunks: vec![],
                ports,
                links: vec![],
            })
            .unwrap(),
        );
        assert!(net.request(1, &wait(1, 2, false)).is_none());
        assert!(net.request(2, &send(1, 1, &[1])).is_none());
        net.advance();
        assert_eq!(net.waiting, 1);
        assert!(net.request(3, &send(1 | SECONDARY, 1, &[2])).is_none());
        net.advance();
        assert!(
            matches!(net.ready.back(),Some((to,_,ReplyValue::Bytes(b))) if *to==1|SECONDARY && b[10]==2)
        );
        assert!(matches!(net.request(1,&wait(0,0,false)),Some(ReplyValue::Bytes(b)) if b[10]==1));
        assert!(net.request(1, &wait(1, 4, false)).is_none());
        net.cancel(1, (1, 4));
        assert!(net.request(1, &wait(0, 3, true)).is_none());
        net.remove(1);
        assert!(net.deadlines.is_empty() && net.monitors.is_empty() && net.waiting == 0);
    }
}
