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

type Key = (u32, u64);
const HEADER: usize = 10;
const MAX_PACKET: usize = 4096;
const DEPTH: usize = 16;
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
}

#[derive(Default)]
pub struct NetworkTopology {
    pub ports: Vec<NetworkPort>,
    /// Directed machine pairs supplied by the world's propagation model.
    pub links: Vec<(u64, u64)>,
}

struct Segment {
    delay: u32,
    directional: bool,
    members: BTreeMap<u64, u64>,
}
#[derive(Default)]
struct Topology {
    ports: HashMap<u64, NetworkPort>,
    segments: HashMap<u64, Segment>,
    links: HashSet<(u64, u64)>,
}
impl Topology {
    fn build(input: NetworkTopology) -> Result<Self, SubmitError> {
        if input.ports.len() > 4096 || input.links.len() > 65536 {
            return Err(SubmitError::InvalidInput);
        }
        let mut next = Self::default();
        for p in input.ports {
            let group = next.segments.entry(p.segment).or_insert_with(|| Segment {
                delay: p.delay,
                directional: p.directional,
                members: BTreeMap::new(),
            });
            if !(1..=65535).contains(&p.delay)
                || group.delay != p.delay
                || group.directional != p.directional
                || group.members.len() >= 1024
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
struct Send {
    key: Key,
    targets: Vec<u64>,
    count: usize,
    data: Box<[u8]>,
}
#[derive(Default)]
struct Endpoint {
    inbox: VecDeque<Frame>,
    receive: Option<Key>,
}

#[derive(Default)]
pub(super) struct Network {
    topology: Topology,
    // Keep disconnected machines opted in until their worker removes the actor.
    opted: HashSet<u64>,
    endpoints: HashMap<u64, Endpoint>,
    tx: BTreeMap<u64, Send>,
    waiting: usize,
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

    fn replace(&mut self, next: Topology) {
        let mut changed: Vec<_> = self
            .topology
            .ports
            .iter()
            .filter(|(id, p)| next.ports.get(id) != Some(*p))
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
        self.topology = next;
    }
    fn disconnect(&mut self, id: u64) {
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

    fn purge(&mut self, changed: impl Fn(u64) -> bool) {
        // Purge original identities before reusing a machine or address.
        self.tx.retain(|&src, send| {
            let had_targets = !send.targets.is_empty();
            send.targets.retain(|&target| !changed(target));
            if changed(src) || (had_targets && send.targets.is_empty()) {
                self.ready
                    .push_back((src, send.key, failure("Detached frame port")));
                return false;
            }
            true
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
        if self.opted.remove(&id) {
            if let Some(port) = self.topology.ports.remove(&id) {
                let group = self.topology.segments.get_mut(&port.segment).unwrap();
                group.members.remove(&port.address);
                if group.members.is_empty() {
                    self.topology.segments.remove(&port.segment);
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
        if self.tx.get(&id).is_some_and(|s| s.key == key) {
            self.tx.remove(&id);
        }
        if let Some(endpoint) = self.endpoints.get_mut(&id) {
            if endpoint.receive == Some(key) {
                endpoint.receive = None;
                self.waiting -= 1;
            }
        }
        self.ready.retain(|(to, k, _)| (*to, *k) != (id, key));
    }
    pub(super) fn handles(&self, id: u64) -> bool {
        self.opted.contains(&id)
    }
    // None means the worker parks this request until a control step queues a reply.
    pub(super) fn request(&mut self, id: u64, r: &ComputerHostRequest) -> Option<ReplyValue> {
        self.calls += 1;
        let key = (r.task_id, r.id);
        let invalid = || Some(failure("Invalid frame request"));
        let port = self.topology.ports.get(&id);
        let connected = port.is_some_and(|p| self.topology.segments[&p.segment].members.len() >= 2);
        match (r.operation, r.arguments.as_ref()) {
            (0, []) => return Some(ReplyValue::Bool(connected)),
            (3, []) => {
                return Some(port.map_or_else(
                    || failure("Detached frame port"),
                    |p| ReplyValue::I64(p.address as i64),
                ))
            }
            _ if !connected => return Some(failure("Disconnected frame port")),
            _ => {}
        }
        let Some(endpoint) = self.endpoints.get_mut(&id) else {
            return Some(failure("Detached frame port"));
        };
        match (r.operation, r.arguments.as_ref()) {
            (1, [ComputerValue::ByteArray(b)]) => {
                if self.tx.contains_key(&id) {
                    return Some(failure("Send already pending"));
                }
                if !(HEADER..=MAX_PACKET).contains(&b.len()) {
                    return invalid();
                }
                let count = b[1] as usize;
                if !(1..=DEPTH).contains(&count) || !(b.len() - HEADER).is_multiple_of(count) {
                    return invalid();
                }
                let address = u64::from_be_bytes(b[2..HEADER].try_into().unwrap());
                let port = self.topology.ports[&id];
                let peers = &self.topology.segments[&port.segment].members;
                let targets = match b[0] {
                    1 => peers
                        .get(&address)
                        .copied()
                        .filter(|to| *to != id)
                        .into_iter()
                        .collect::<Vec<_>>(),
                    2 if address == 0 && count == 1 => {
                        peers.values().copied().filter(|to| *to != id).collect()
                    }
                    _ => return invalid(),
                };
                // An unknown unicast still occupies the cable. Transmission success must
                // not disclose which other interfaces are listening.
                if b[0] == 1 && address == port.address {
                    return invalid();
                }
                self.tx.insert(
                    id,
                    Send {
                        key,
                        targets,
                        count,
                        data: b[HEADER..].into(),
                    },
                );
                None
            }
            (2, []) => {
                if endpoint.receive.is_some() {
                    return Some(failure("Receive already pending"));
                }
                if !endpoint.inbox.is_empty() {
                    return Some(self.read(id));
                }
                endpoint.receive = Some(key);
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
            self.release(f.frame.bytes.len());
            self.dropped += 1;
        } else {
            if endpoint.receive.is_some() && endpoint.inbox.is_empty() {
                receivers.push(f.to);
            }
            endpoint.inbox.push_back(f.frame);
            self.delivered += 1;
        }
    }

    fn advance(&mut self) {
        self.tick += 1;
        let mut receivers = Vec::new();
        if let Some(due) = self.flights.remove(&self.tick) {
            for flight in due {
                self.offer(flight, &mut receivers);
            }
        }
        // Stable identity order, independent of lane arrival order within this tick.
        let order: Vec<_> = self
            .tx
            .range(self.first..)
            .chain(self.tx.range(..self.first))
            .map(|(&id, _)| id)
            .collect();
        let mut used = HashMap::<u64, (usize, usize)>::new();
        let mut admitted = 0;
        let mut next = None;
        for &id in &order {
            let port = self.topology.ports[&id];
            let tx = &self.tx[&id];
            let usage = used.entry(port.segment).or_default();
            if usage.0 + tx.count > 64 || usage.1 + tx.data.len() > 16384 {
                next.get_or_insert(id);
                continue;
            }
            let tx = self.tx.remove(&id).unwrap();
            let copies = tx.count * tx.targets.len().max(1);
            let bytes = tx.data.len() * tx.targets.len();
            if admitted + copies > COPIES
                || self.copies + copies > RETAINED
                || self.bytes + bytes > BYTES
            {
                next.get_or_insert(id);
                self.ready
                    .push_back((id, tx.key, failure("Frame capacity exceeded")));
                continue;
            }
            usage.0 += tx.count;
            usage.1 += tx.data.len();
            admitted += copies;
            if tx.targets.is_empty() {
                self.dropped += tx.count as u64;
            }
            let size = tx.data.len() / tx.count;
            for to in tx.targets {
                if port.directional && !self.topology.links.contains(&(id, to)) {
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
            self.ready.push_back((id, tx.key, ReplyValue::Unit));
        }
        if let Some(&first) = order.first() {
            self.first = next.unwrap_or(first.wrapping_add(1));
        }
        for id in receivers {
            let key = self.endpoints.get_mut(&id).unwrap().receive.take().unwrap();
            self.waiting -= 1;
            let value = self.read(id);
            self.ready.push_back((id, key, value));
        }
    }
}

impl FleetScheduler {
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
            if topology
                .ports
                .keys()
                .any(|id| !owners.lanes.contains_key(id) || owners.closing.contains_key(id))
            {
                return Err(SubmitError::UnknownMachine);
            }
            net.replace(topology);
        } else {
            net.advance();
        }
        let mut wake = HashSet::new();
        for _ in 0..net.ready.len() {
            let (machine, (task, request), value) = net.ready.pop_front().unwrap();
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
                Err(SubmitError::Full) => net.ready.push_back((machine, (task, request), value)),
                // A rejected detach restores the actor. Keep its reply until the worker
                // either removes it or the host consumes the rejection.
                Err(SubmitError::UnknownMachine) if owners.closing.contains_key(&machine) => {
                    net.ready.push_back((machine, (task, request), value))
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
            ports: (1..=count)
                .map(|id| NetworkPort {
                    machine: id,
                    address: id,
                    segment: 1,
                    directional: links.is_some(),
                    delay,
                })
                .collect(),
            links: links.unwrap_or_default(),
        })
        .unwrap()
    }
    fn call(operation: u32, arguments: Vec<ComputerValue>) -> ComputerHostRequest {
        ComputerHostRequest {
            merge: crate::ComputerHostMerge::Ordinary,
            operation,
            arguments: arguments.into(),
            task_id: 1,
            id: operation.into(),
            namespace: "compukters".into(),
            name: "network".into(),
            abi_major: 2,
            abi_minor: 0,
        }
    }
    fn send(to: u64, count: u8, data: &[u8]) -> ComputerHostRequest {
        let mut packet = vec![if to == 0 { 2 } else { 1 }, count];
        packet.extend_from_slice(&to.to_be_bytes());
        packet.extend_from_slice(data);
        call(1, vec![ComputerValue::ByteArray(packet.into())])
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
}
