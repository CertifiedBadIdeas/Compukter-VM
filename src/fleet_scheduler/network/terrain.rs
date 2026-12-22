//! Geometry only. Directional link budgets are evaluated separately at delivery.
use super::{HashMap, Topology, VecDeque};

const TTL: u64 = 20;
const LIMIT: usize = 640;

#[derive(Clone, Copy, Hash, Eq, PartialEq, Debug)]
pub(super) struct Path(pub(super) u64, pub(super) [i32; 3], pub(super) [i32; 3]);

impl Topology {
    pub(super) fn path(&self, from: u64, to: u64) -> Path {
        let source = self.ports[&from];
        let a = source.radio.unwrap().position;
        let b = self.ports[&to].radio.unwrap().position;
        Path(source.segment, a.min(b), a.max(b))
    }
}

#[derive(Default)]
pub(super) struct Terrain {
    samples: HashMap<Path, u8>,
    order: VecDeque<(u64, Path)>,
    pub(super) requests: HashMap<(u64, u64), Path>,
}

impl Terrain {
    pub(super) fn begin(&mut self, now: u64) {
        self.requests.clear();
        while self
            .order
            .front()
            .is_some_and(|(tick, _)| now - tick >= TTL)
        {
            self.evict();
        }
    }

    fn evict(&mut self) {
        let (_, key) = self.order.pop_front().unwrap();
        self.samples.remove(&key);
    }

    pub(super) fn get(&self, key: Path) -> Option<u8> {
        self.samples.get(&key).copied()
    }

    pub(super) fn record(&mut self, now: u64, pair: (u64, u64), loss: u8) {
        let Some(path) = self.requests.remove(&pair) else {
            return;
        };
        if self.samples.len() == LIMIT {
            self.evict();
        }
        self.samples.insert(path, loss);
        self.order.push_back((now, path));
    }
}

#[test]
fn bounded_fifo_expires_even_when_read() {
    let mut terrain = Terrain::default();
    let path = |x| Path(1, [0; 3], [x, 0, 0]);
    for i in 0..=LIMIT {
        terrain.requests.insert((1, 2), path(i as i32));
        terrain.record(5, (1, 2), 100);
    }
    assert_eq!(terrain.get(path(0)), None);
    terrain.begin(24);
    assert_eq!(terrain.get(path(1)), Some(100));
    terrain.begin(25);
    assert!(terrain.samples.is_empty());
}
