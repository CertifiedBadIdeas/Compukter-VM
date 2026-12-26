//! Learning bridges. Each active egress has a bounded FIFO. A trunk crosses
//! one bridge per network tick, even if its peer sorts later in the map.
use super::*;
use std::sync::Arc;

type Socket = (u64, u8);
#[derive(Default, PartialEq, Eq)]
pub(super) struct Fabric {
    edges: BTreeMap<Socket, Socket>,
}
impl Fabric {
    // Only invalidate components touching a changed tree edge. Independent
    // networks keep their in-flight frames and learned addresses.
    pub(super) fn affected(&self, next: &Self) -> HashSet<u64> {
        let mut pending = Vec::new();
        for (old, new) in [(self, next), (next, self)] {
            for (socket, peer) in &old.edges {
                if new.edges.get(socket) != Some(peer) {
                    pending.push(socket.0);
                }
            }
        }
        self.components(next, pending)
    }

    pub(super) fn components(&self, next: &Self, mut pending: Vec<u64>) -> HashSet<u64> {
        let mut affected = HashSet::new();
        while let Some(id) = pending.pop() {
            if affected.insert(id) {
                for tree in [self, next] {
                    pending.extend(tree.edges.range((id, 1)..=(id, 4)).map(|(_, peer)| peer.0));
                }
            }
        }
        affected
    }

    pub(super) fn connected(&self, id: u64) -> bool {
        self.edges.range((id, 1)..=(id, 4)).next().is_some()
    }
}

fn root(parent: &mut HashMap<u64, u64>, mut node: u64) -> u64 {
    while parent[&node] != node {
        let next = parent[&parent[&node]];
        parent.insert(node, next);
        node = next;
    }
    node
}

impl Topology {
    pub(super) fn connect_switches(
        &mut self,
        mut trunks: Vec<(u64, u64)>,
    ) -> Result<(), SubmitError> {
        if trunks.len() > 16384 {
            return Err(SubmitError::InvalidInput);
        }
        let mut occupied: HashSet<_> = self.ports.values().map(|p| (p.segment, p.branch)).collect();
        let mut parent = HashMap::new();
        // Sort by socket identity so snapshot order cannot change the active tree.
        for (a, b) in &mut trunks {
            if a > b {
                std::mem::swap(a, b);
            }
        }
        trunks.sort_unstable();
        for (a, b) in trunks {
            let decode = |x: u64| (x >> 2, (x & 3) as u8 + 1);
            let (left, right) = (decode(a), decode(b));
            for socket in [left, right] {
                let id = socket.0;
                if id == 0 || !occupied.insert(socket) {
                    return Err(SubmitError::InvalidInput);
                }
                let group = self.segments.entry(id).or_insert_with(|| Segment {
                    delay: 1,
                    directional: false,
                    switched: true,
                    members: BTreeMap::new(),
                    learned: HashMap::new(),
                });
                if !group.switched || group.delay != 1 {
                    return Err(SubmitError::InvalidInput);
                }
                parent.entry(id).or_insert(id);
            }
            if parent.len() > 8192 {
                return Err(SubmitError::InvalidInput);
            }
            let x = root(&mut parent, left.0);
            let y = root(&mut parent, right.0);
            if x != y {
                parent.insert(y, x);
                self.fabric.edges.insert(left, right);
                self.fabric.edges.insert(right, left);
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(super) struct Relay {
    sent: usize,
    origin: u64,
    source: u64,
    destination: Option<u64>,
    count: usize,
    data: Arc<[u8]>,
}
impl Relay {
    pub(super) fn new(origin: u64, source: u64, tx: Send) -> Self {
        Self {
            sent: 0,
            origin,
            source,
            destination: tx.destination,
            count: tx.count,
            data: tx.data.into(),
        }
    }
}
impl Network {
    pub(super) fn reconcile_outputs(
        &mut self,
        next: &Topology,
        affected: &HashSet<u64>,
        rewired: &HashSet<Socket>,
    ) {
        if self.outputs.is_empty() {
            return;
        }
        let old = &self.topology;
        self.outputs.retain(|socket, q| {
            let valid = !affected.contains(&socket.0) && !rewired.contains(socket);
            q.retain(|r| {
                if valid
                    && next.ports.contains_key(&r.origin)
                    && next.ports.get(&r.origin) == old.ports.get(&r.origin)
                {
                    return true;
                }
                self.copies -= r.count;
                self.bytes -= r.data.len();
                self.dropped += r.count as u64;
                false
            });
            !q.is_empty()
        });
    }

    pub(super) fn forward(&mut self, id: u64, input: u8, r: Relay) {
        let group = self.topology.segments.get_mut(&id).unwrap();
        if group.learned.len() >= 1024 && !group.learned.contains_key(&r.source) {
            group
                .learned
                .retain(|_, (_, tick, _)| self.tick - *tick < 600);
        }
        if group.learned.len() < 1024 || group.learned.contains_key(&r.source) {
            group.learned.insert(r.source, (input, self.tick, r.origin));
        }
        let learned = r
            .destination
            .and_then(|dst| group.learned.get(&dst))
            .and_then(|&(branch, when, _)| (self.tick - when < 600).then_some(branch));
        *self.activity.entry(id).or_default() |= 1 << (input - 1);
        for output in 1..=4 {
            if learned.is_some_and(|port| port != output && output != input) {
                continue;
            }
            let socket = (id, output);
            // Never reflect a frame onto its incoming trunk. On a shared
            // access medium other local listeners can hear the source.
            if self.topology.fabric.edges.contains_key(&socket) {
                if output == input {
                    continue;
                }
            } else if !group
                .members
                .values()
                .any(|m| *m != r.origin && self.topology.ports[m].branch == output)
            {
                continue;
            }
            if self.copies + r.count > RETAINED
                || self.bytes + r.data.len() > BYTES
                || self.outputs.get(&socket).is_some_and(|q| q.len() >= 64)
            {
                self.dropped += r.count as u64;
                let port = &mut self.traffic.entry(id).or_default()[output as usize - 1];
                port.dropped = port.dropped.saturating_add(r.count as u16);
                continue;
            }
            self.copies += r.count;
            self.bytes += r.data.len();
            self.outputs.entry(socket).or_default().push_back(r.clone());
        }
    }

    pub(super) fn drain_switches(&mut self, admitted: &mut usize, receivers: &mut Vec<u64>) {
        let mut arrivals = Vec::new();
        for (socket, mut q) in std::mem::take(&mut self.outputs) {
            let (id, output) = socket;
            let (mut frames, mut bytes) = (0, 0);
            let peer = self.topology.fabric.edges.get(&socket).copied();
            let remote_rate = if peer.is_some() {
                SWITCH_RATE
            } else {
                NIC_RATE
            };
            let rate = SWITCH_RATE.min(remote_rate);
            while let Some(r) = q.front_mut() {
                if frames + r.count > 64 || *admitted + r.count > COPIES || bytes == rate {
                    break;
                }
                let total = wire_size(r.data.len(), r.count);
                let part = (total - r.sent).min(rate - bytes);
                self.traffic.entry(id).or_default()[output as usize - 1].tx += part as u16;
                *self.activity.entry(id).or_default() |= 1 << (output - 1);
                if let Some((next, input)) = peer {
                    self.traffic.entry(next).or_default()[input as usize - 1].rx += part as u16;
                    *self.activity.entry(next).or_default() |= 1 << (input - 1);
                }
                bytes += part;
                r.sent += part;
                if r.sent != total {
                    break;
                }
                let r = q.pop_front().unwrap();
                self.copies -= r.count;
                self.bytes -= r.data.len();
                if !self.topology.ports.contains_key(&r.origin) {
                    continue;
                }
                frames += r.count;
                *admitted += r.count;
                if let Some(next) = peer {
                    arrivals.push((next, Relay { sent: 0, ..r }));
                    continue;
                }
                let Some(segment) = self.topology.segments.get(&id) else {
                    continue;
                };
                let local: Vec<_> = segment
                    .members
                    .iter()
                    .filter(|(_, m)| **m != r.origin && self.topology.ports[m].branch == output)
                    .map(|(&address, &m)| (address, m))
                    .collect();
                for (address, to) in local {
                    if r.data.len() + 18 <= MAX_PACKET && *admitted + r.count <= COPIES {
                        if let Some(key) = self.monitors.remove(&to) {
                            let mut data =
                                vec![if r.destination.is_none() { 2 } else { 1 }, r.count as u8];
                            data.extend_from_slice(&r.source.to_be_bytes());
                            data.extend_from_slice(&r.destination.unwrap_or(0).to_be_bytes());
                            data.extend_from_slice(&r.data);
                            self.ready
                                .push_back((to, key, ReplyValue::Bytes(data.into())));
                            self.cancel_timeout(to);
                            self.waiting -= 1;
                            *admitted += r.count;
                        }
                    }
                    if r.destination.is_some_and(|dst| dst != address) {
                        continue;
                    }
                    if self.copies + r.count > RETAINED || self.bytes + r.data.len() > BYTES {
                        self.dropped += r.count as u64;
                        continue;
                    }
                    let size = r.data.len() / r.count;
                    for n in 0..r.count {
                        self.bytes += size;
                        self.copies += 1;
                        let frame = Frame {
                            last: n + 1 == r.count,
                            source: r.source,
                            bytes: r.data[n * size..(n + 1) * size].into(),
                        };
                        self.offer(
                            Flight {
                                from: r.origin,
                                to,
                                frame,
                            },
                            receivers,
                        );
                    }
                }
            }
            if !q.is_empty() {
                self.traffic.entry(id).or_default();
                self.outputs.insert(socket, q);
            }
        }
        for ((id, input), r) in arrivals {
            self.forward(id, input, r);
        }
    }
}
