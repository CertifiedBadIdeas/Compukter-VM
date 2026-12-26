/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */

//! Only voxels visited by radio transmissions are sampled. A section starts
//! sparse and promotes to two material bits plus one presence bit per cell.
use super::terrain::Path;
use super::{HashMap, HashSet, Network, SubmitError, VecDeque, RADIO};

const SECTIONS: usize = 4096;
const LIFETIME: u64 = 200;
pub(super) const BATCH: usize = 2048;
pub(super) const RAYS: usize = 4096;
type Point = [i32; 3];
type Location = (u64, Point);
fn key(p: Point) -> Point {
    p.map(|x| x >> 4)
}
fn local([x, y, z]: Point) -> usize {
    ((x & 15) | ((z & 15) << 4) | ((y & 15) << 8)) as usize
}
const COST: [u8; 4] = [0, 3, 12, 18];
// Walk between block centres, crossing tied axes together. Exclude both
// endpoints. Long paths retain the previous nearest-block sampling rule.
fn trace(mut p: Point, end: Point, mut cost: impl FnMut(Point) -> u8) -> u8 {
    let d: [i64; 3] = std::array::from_fn(|i| (end[i] as i64 - p[i] as i64).abs());
    let mut loss = 0u8;
    if d.iter().sum::<i64>() > 128 {
        let mut prev = p;
        for j in 1..129i64 {
            let q = std::array::from_fn(|i| {
                ((p[i] as i64 * (129 - j) + end[i] as i64 * j + 64).div_euclid(129)) as i32
            });
            if q == prev || q == end {
                continue;
            }
            prev = q;
            loss += cost(q);
            if loss >= 100 {
                return 100;
            }
        }
        return loss;
    }
    let step: [i32; 3] = std::array::from_fn(|i| (end[i] as i64 - p[i] as i64).signum() as i32);
    let mut b = [1; 3];
    loop {
        let mut a = 3;
        for i in 0..3 {
            if p[i] != end[i] && (a == 3 || b[i] * d[a] < b[a] * d[i]) {
                a = i
            }
        }
        if a == 3 {
            return loss;
        }
        let num = b[a];
        for i in 0..3 {
            if b[i] * d[a] == num * d[i] {
                p[i] += step[i];
                b[i] += 2
            }
        }
        if p == end {
            return loss;
        }
        loss += cost(p);
        if loss >= 100 {
            return 100;
        }
    }
}
fn pack(buf: &mut [u8], i: usize, v: u8) {
    let s = (i % 4) * 2;
    buf[i / 4] = (buf[i / 4] & !(3 << s)) | (v << s)
}
fn unpack(buf: &[u8], i: usize) -> u8 {
    buf[i / 4] >> (2 * (i % 4)) & 3
}
enum Section {
    Small(Vec<u16>),
    Dense(Box<[u8; 1536]>),
}
impl Section {
    fn lookup(&self, i: usize) -> Option<u8> {
        match self {
            Self::Small(v) => v
                .binary_search_by_key(&(i as u16), |x| x >> 2)
                .ok()
                .map(|j| (v[j] & 3) as u8),
            Self::Dense(b) => (b[1024 + i / 8] & (1 << (i % 8)) != 0).then(|| unpack(&b[..], i)),
        }
    }
    fn write(&mut self, i: usize, v: u8) {
        match self {
            Self::Dense(b) => {
                pack(&mut b[..], i, v);
                b[1024 + i / 8] |= 1 << (i % 8)
            }
            Self::Small(items) => {
                let item = (i as u16) << 2 | v as u16;
                match items.binary_search_by_key(&(i as u16), |x| x >> 2) {
                    Ok(j) => items[j] = item,
                    Err(j) => items.insert(j, item),
                }
                if items.len() == 512 {
                    let mut dense = Self::Dense(Box::new([0; 1536]));
                    for &q in items.iter() {
                        dense.write((q >> 2) as usize, (q & 3) as u8)
                    }
                    *self = dense;
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Cache {
    sections: HashMap<Location, Section>,
    order: VecDeque<(u64, Location)>,
    pending: Vec<Location>,
    seen: HashSet<Location>,
}

fn location(slot: &[u8; 24]) -> Location {
    (
        u64::from_le_bytes(slot[..8].try_into().unwrap()),
        [8, 12, 16].map(|i| i32::from_le_bytes(slot[i..i + 4].try_into().unwrap())),
    )
}
fn kind(slot: &[u8; 24]) -> u32 {
    u32::from_le_bytes(slot[20..].try_into().unwrap())
}

impl Cache {
    fn evict(&mut self) {
        let (_, key) = self.order.pop_front().unwrap();
        self.sections.remove(&key);
    }

    fn expire(&mut self, now: u64) {
        while self
            .order
            .front()
            .is_some_and(|(tick, _)| now - *tick >= LIFETIME)
        {
            self.evict();
        }
    }

    fn record(&mut self, now: u64, (world, p): Location, v: u8) {
        let section = (world, key(p));
        if !self.sections.contains_key(&section) {
            if self.sections.len() == SECTIONS {
                self.evict();
            }
            self.order.push_back((now, section));
            self.sections.insert(section, Section::Small(Vec::new()));
        }
        self.sections.get_mut(&section).unwrap().write(local(p), v);
    }

    pub(super) fn loss(&self, path: Path, missing: impl FnMut(Location)) -> Option<u8> {
        Self::sample(&self.sections, path, missing)
    }

    fn sample(
        sections: &HashMap<Location, Section>,
        Path(world, a, b): Path,
        mut missing: impl FnMut(Location),
    ) -> Option<u8> {
        let mut complete = true;
        let mut last = None;
        let mut section = None;
        let loss = trace(a, b, |p| {
            let k = key(p);
            if last != Some(k) {
                last = Some(k);
                section = sections.get(&(world, k));
            }
            if let Some(v) = section.and_then(|s| s.lookup(local(p))) {
                COST[v as usize]
            } else {
                complete = false;
                missing((world, p));
                0
            }
        });
        complete.then_some(loss)
    }
}

impl Network {
    fn request_obstacles(&mut self, slots: &mut [[u8; 24]]) {
        self.survey = true;
        let cache = self.obstacles.get_or_insert_with(Cache::default);
        cache.expire(self.tick);
        cache.pending.clear();
        cache.seen.clear();
        slots.fill([0; 24]);
        let mut rays = 0;
        // Same rotation as admission. Keep hot prefixes so advance only
        // retraces paths that needed a world read.
        use std::ops::Bound::{Excluded, Included, Unbounded};
        for range in [
            (Included(self.first), Unbounded),
            (Unbounded, Excluded(self.first)),
        ] {
            for (&id, tx) in self.tx.range_mut(range) {
                if id & RADIO == 0 {
                    continue;
                }
                let tx = &mut tx[0];
                for index in tx.losses.len()..tx.targets.len() {
                    let to = tx.targets[index];
                    if cache.pending.len() == slots.len() || rays == RAYS {
                        return;
                    }
                    rays += 1;
                    let result =
                        Cache::sample(&cache.sections, self.topology.path(id, to), |location| {
                            if cache.pending.len() == slots.len() || !cache.seen.insert(location) {
                                return;
                            }
                            let slot = &mut slots[cache.pending.len()];
                            cache.pending.push(location);
                            slot[..8].copy_from_slice(&location.0.to_le_bytes());
                            for (i, c) in location.1.iter().enumerate() {
                                slot[8 + 4 * i..12 + 4 * i].copy_from_slice(&c.to_le_bytes());
                            }
                            slot[20] = 4;
                        });
                    if let Some(loss) = result.filter(|_| index == tx.losses.len()) {
                        tx.losses.push(loss);
                    }
                }
            }
        }
    }

    pub(super) fn obstacle_batch(
        &mut self,
        op: u32,
        slots: &mut [[u8; 24]],
    ) -> Result<(), SubmitError> {
        match op {
            12 => {
                self.request_obstacles(slots);
            }
            13 => {
                let cache = self.obstacles.as_mut().ok_or(SubmitError::InvalidInput)?;
                if slots.len() != cache.pending.len()
                    || slots
                        .iter()
                        .zip(&cache.pending)
                        .any(|(s, p)| kind(s) > 3 || location(s) != *p)
                {
                    return Err(SubmitError::InvalidInput);
                }
                for slot in slots {
                    cache.record(self.tick, location(slot), slot[20]);
                }
                cache.pending.clear();
            }
            14 => {
                if slots.iter().any(|s| kind(s) > 5) {
                    return Err(SubmitError::InvalidInput);
                }
                let Some(cache) = self.obstacles.as_mut() else {
                    return Ok(());
                };
                cache.pending.clear();
                for s in slots {
                    let (world, p) = location(s);
                    if kind(s) == 5 {
                        cache.sections.retain(|(w, _), _| *w != world);
                        cache.order.retain(|(_, (w, _))| *w != world);
                    } else if let Some(section) = cache.sections.get_mut(&(world, key(p))) {
                        if kind(s) == 4 {
                            *section = Section::Small(Vec::new());
                        } else if section.lookup(local(p)).is_some() {
                            section.write(local(p), s[20]);
                        }
                    }
                }
            }
            _ => return Err(SubmitError::InvalidInput),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_ties_long_rays_and_saturation() {
        let mut points = Vec::new();
        trace([-2; 3], [2; 3], |p| {
            points.push(p);
            0
        });
        assert_eq!(points, [[-1; 3], [0; 3], [1; 3]]);
        points.clear();
        trace([i32::MIN; 3], [i32::MAX; 3], |p| {
            points.push(p);
            0
        });
        assert_eq!(points.len(), 128);
        assert_eq!(trace([0; 3], [99; 3], |_| 18), 100);
    }

    #[test]
    fn sparse_promotion_keeps_unknown_distinct_from_air_and_memory_is_bounded() {
        let mut c = Cache::default();
        for i in 0..512 {
            c.record(0, (1, [i % 16, i / 256, (i / 16) % 16]), (i % 4) as u8);
        }
        let section = &c.sections[&(1, [0; 3])];
        for i in 0..512 {
            assert_eq!(section.lookup(i), Some((i % 4) as u8));
        }
        assert_eq!(section.lookup(512), None);
        for i in 1..=SECTIONS {
            c.record(1, (1, [i as i32 * 16, 0, 0]), 2);
        }
        assert_eq!(c.sections.len(), SECTIONS);
        assert!(!c.sections.contains_key(&(1, [0; 3])));
        c.expire(1 + LIFETIME);
        assert!(c.sections.is_empty());
    }

    #[test]
    fn updates_affect_only_observed_cells_in_one_world() {
        let mut net = Network::default();
        let cache = net.obstacles.get_or_insert_with(Cache::default);
        for world in 1..=2 {
            cache.record(0, (world, [0; 3]), 0);
        }
        let loss = |net: &Network, w| {
            net.obstacles
                .as_ref()
                .unwrap()
                .loss(Path(w, [-1; 3], [1; 3]), |_| {})
        };
        let mut slot = [0; 24];
        slot[0] = 1;
        slot[20] = 2;
        net.obstacle_batch(14, std::slice::from_mut(&mut slot))
            .unwrap();
        assert_eq!(loss(&net, 1), Some(12));
        assert_eq!(loss(&net, 2), Some(0));
        slot[20] = 4;
        net.obstacle_batch(14, std::slice::from_mut(&mut slot))
            .unwrap();
        assert_eq!(loss(&net, 1), None);
        slot[0] = 2;
        slot[20] = 5;
        net.obstacle_batch(14, std::slice::from_mut(&mut slot))
            .unwrap();
        assert_eq!(loss(&net, 2), None);
    }
}
