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

/// A conservative spatial index. The cell width only bounds the search and never
/// decides reception. A listening station senses the already transmitting radio.
#[derive(Default)]
pub(super) struct Air {
    cells: HashMap<(u64, u8, [i32; 3]), Vec<Radio>>,
}

impl Air {
    pub(super) fn acquire(&mut self, world: u64, channel: u8, radio: Radio, width: i32) -> bool {
        let cell = radio.position.map(|v| v.div_euclid(width));
        let [x, y, z] = cell;
        for i in x.saturating_sub(1)..=x.saturating_add(1) {
            for j in y.saturating_sub(1)..=y.saturating_add(1) {
                for k in z.saturating_sub(1)..=z.saturating_add(1) {
                    if self
                        .cells
                        .get(&(world, channel, [i, j, k]))
                        .is_some_and(|peers| peers.iter().any(|p| p.quality(radio, 0) > 0))
                    {
                        return false;
                    }
                }
            }
        }
        self.cells
            .entry((world, channel, cell))
            .or_default()
            .push(radio);
        true
    }
}

#[test]
fn carrier_sensing_is_local_and_obstacles_spend_margin() {
    let mut air = Air::default();
    let at = |x| Radio::builtin([x, 0, 0]);
    assert!(air.acquire(1, 1, at(-1), 64));
    assert!(!air.acquire(1, 1, at(63), 64));
    assert!(air.acquire(1, 1, at(64), 64));
    assert!(air.acquire(2, 1, at(63), 64));
    assert!(air.acquire(1, 2, at(63), 64));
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
