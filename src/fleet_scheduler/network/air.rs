//! Directional link budget and carrier sensing for one tick.
use std::collections::HashMap;

/// Hardware parameters supplied by the owning device, independent of channel tuning.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Radio {
    pub position: [i32; 3],
    pub power_mw: u32,
    pub sensitivity_pw: u32,
}

impl Radio {
    pub fn builtin(position: [i32; 3]) -> Self {
        Self {
            position,
            power_mw: 100,
            sensitivity_pw: 100,
        }
    }

    /// Calibrated game model: received pW = 4096 * transmitter mW / distance².
    /// Each doubling of received power adds 12 points before terrain attenuation.
    pub(super) fn quality(self, receiver: Self, loss: u8) -> u8 {
        if self.power_mw == 0 || loss == 100 {
            return 0;
        }
        let squared: u128 = (0..3)
            .map(|i| u128::from(self.position[i].abs_diff(receiver.position[i])).pow(2))
            .sum();
        let available = u128::from(self.power_mw) * 4096;
        let required = squared.max(1) * u128::from(receiver.sensitivity_pw);
        if available < required || required == 0 {
            return 0;
        }
        let margin = (12.0 * (available as f64 / required as f64).log2()).floor() as u32;
        (margin + 1).saturating_sub(u32::from(loss)).min(100) as u8
    }
}

type Position = [i32; 3];
type Cells<T> = HashMap<Position, Vec<T>>;
const WIDTH: i32 = 64;

// Group by receiver sensitivity for broadcasts, transmitter power for carrier sense.
// Only hardware present on this channel contributes a search radius.
pub(super) struct Grid<T> {
    bands: HashMap<(u64, u8), HashMap<u32, Cells<T>>>,
}
impl<T> Default for Grid<T> {
    fn default() -> Self {
        Self {
            bands: HashMap::new(),
        }
    }
}

fn cell(position: Position) -> Position {
    position.map(|x| x.div_euclid(WIDTH))
}

impl<T> Grid<T> {
    fn insert(&mut self, band: (u64, u8), gain: u32, position: Position, item: T) {
        self.bands
            .entry(band)
            .or_default()
            .entry(gain)
            .or_default()
            .entry(cell(position))
            .or_default()
            .push(item);
    }

    fn any(
        &self,
        band: (u64, u8),
        position: Position,
        budget: impl Fn(u32) -> (u32, u32),
        mut visit: impl FnMut(&T) -> bool,
    ) -> bool {
        let Some(groups) = self.bands.get(&band) else {
            return false;
        };
        for (&gain, cells) in groups {
            let (power, threshold) = budget(gain);
            let radius = (4096 * u64::from(power) / u64::from(threshold)).isqrt() as i32;
            let lo = cell(position.map(|v| v.saturating_sub(radius)));
            let hi = cell(position.map(|v| v.saturating_add(radius)));
            let volume: u64 = (0..3)
                .map(|i| u64::from(hi[i].abs_diff(lo[i])) + 1)
                .product();
            if volume > cells.len() as u64 {
                // Very long paths must not enumerate empty space.
                for (p, items) in cells {
                    if (0..3).all(|i| (lo[i]..=hi[i]).contains(&p[i]))
                        && items.iter().any(&mut visit)
                    {
                        return true;
                    }
                }
            } else {
                for x in lo[0]..=hi[0] {
                    for y in lo[1]..=hi[1] {
                        for z in lo[2]..=hi[2] {
                            if cells
                                .get(&[x, y, z])
                                .is_some_and(|items| items.iter().any(&mut visit))
                            {
                                return true;
                            }
                        }
                    }
                }
            }
        }
        false
    }
}

impl Grid<u64> {
    pub(super) fn relocate(
        &mut self,
        old: super::NetworkPort,
        new: super::NetworkPort,
        channel: u8,
    ) {
        if cell(old.radio.unwrap().position) != cell(new.radio.unwrap().position) {
            self.tune(old, channel, 0);
            self.tune(new, 0, channel);
        }
    }

    pub(super) fn tune(&mut self, port: super::NetworkPort, old: u8, new: u8) {
        let radio = port.radio.unwrap();
        let band = (port.segment, old);
        if old != 0 {
            let groups = self.bands.get_mut(&band).unwrap();
            let cells = groups.get_mut(&radio.sensitivity_pw).unwrap();
            let key = cell(radio.position);
            let items = cells.get_mut(&key).unwrap();
            items.retain(|&id| id != port.machine);
            if items.is_empty() {
                cells.remove(&key);
            }
            if cells.is_empty() {
                groups.remove(&radio.sensitivity_pw);
            }
            if groups.is_empty() {
                self.bands.remove(&band);
            }
        }
        if new != 0 {
            self.insert(
                (port.segment, new),
                radio.sensitivity_pw,
                radio.position,
                port.machine,
            );
        }
    }

    pub(super) fn nearby(
        &self,
        world: u64,
        channel: u8,
        source: Radio,
        mut visit: impl FnMut(u64),
    ) {
        self.any(
            (world, channel),
            source.position,
            |threshold| (source.power_mw, threshold),
            |&id| {
                visit(id);
                false
            },
        );
    }
}

pub(super) type Air = Grid<Radio>;
impl Air {
    pub(super) fn acquire(&mut self, world: u64, channel: u8, radio: Radio) -> bool {
        let band = (world, channel);
        if self.any(
            band,
            radio.position,
            |power| (power, radio.sensitivity_pw),
            |p| p.quality(radio, 0) > 0,
        ) {
            return false;
        }
        self.insert(band, radio.power_mw, radio.position, radio);
        true
    }
}

#[test]
fn distant_hardware_does_not_expand_local_work() {
    let mut grid = Grid::default();
    for id in 0..10000 {
        grid.insert((1, 1), 100, [id as i32 * 128, 0, 0], id);
    }
    grid.insert((1, 1), 1, [-640, 0, 0], 10000);
    grid.insert((1, 2), 1, [0; 3], 10001);
    grid.insert((2, 1), 1, [0; 3], 10002);
    let mut seen = Vec::new();
    grid.nearby(1, 1, Radio::builtin([0; 3]), |id| seen.push(id));
    seen.sort_unstable();
    assert_eq!(seen, [0, 10000]);
    let mut air = Air::default();
    assert!(air.acquire(
        1,
        1,
        Radio {
            power_mw: u32::MAX,
            ..Radio::builtin([0; 3])
        }
    ));
    assert!(!air.acquire(1, 1, Radio::builtin([100000, 0, 0])));
}

#[test]
fn carrier_sensing_is_local_and_obstacles_spend_margin() {
    let mut air = Air::default();
    let at = |x| Radio::builtin([x, 0, 0]);
    assert!(air.acquire(1, 1, at(-1)));
    assert!(!air.acquire(1, 1, at(63)));
    assert!(air.acquire(1, 1, at(64)));
    assert!(air.acquire(2, 1, at(63)));
    assert!(air.acquire(1, 2, at(63)));
    assert_eq!(at(0).quality(at(32), 12), 13);
    assert_eq!(at(0).quality(at(64), 0), 1);
    assert_eq!(at(0).quality(at(64), 1), 0);
    assert_eq!(at(0).quality(Radio::builtin([48, 48, 0]), 0), 0);
    assert_eq!(at(i32::MIN).quality(at(i32::MAX), 0), 0);
}

#[test]
fn transmit_and_receive_gains_are_independent() {
    let beacon = Radio {
        power_mw: 1_000_000,
        ..Radio::builtin([0; 3])
    };
    let listener = Radio::builtin([6000, 0, 0]);
    assert!(beacon.quality(listener, 0) > 0);
    assert_eq!(listener.quality(beacon, 0), 0);
    let sensitive = Radio {
        sensitivity_pw: 1,
        ..Radio::builtin([500, 0, 0])
    };
    assert!(Radio::builtin([0; 3]).quality(sensitive, 0) > 0);
    assert_eq!(sensitive.quality(Radio::builtin([0; 3]), 0), 0);
}
