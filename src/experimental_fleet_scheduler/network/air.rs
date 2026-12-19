//! Carrier sensing for a single link tick. Only granted senders occupy space.
use std::collections::HashMap;

pub(super) fn quality(a: [i32; 3], b: [i32; 3], loss: u8) -> u8 {
    let mut squared = 0;
    for i in 0..3 {
        let delta = a[i].abs_diff(b[i]);
        if delta > 64 {
            return 0;
        }
        squared += delta * delta;
    }
    if squared > 4096 {
        return 0;
    }
    (100 - squared * 99 / 4096).saturating_sub(u32::from(loss)) as u8
}

#[derive(Default)]
pub(super) struct Air {
    cells: HashMap<(u64, u8, [i32; 3]), Vec<[i32; 3]>>,
}

impl Air {
    pub(super) fn acquire(&mut self, world: u64, channel: u8, pos: [i32; 3]) -> bool {
        let cell = pos.map(|v| v.div_euclid(64));
        let [x, y, z] = cell;
        for i in x - 1..=x + 1 {
            for j in y - 1..=y + 1 {
                for k in z - 1..=z + 1 {
                    if self
                        .cells
                        .get(&(world, channel, [i, j, k]))
                        .is_some_and(|peers| peers.iter().any(|&p| quality(pos, p, 0) > 0))
                    {
                        return false;
                    }
                }
            }
        }
        self.cells
            .entry((world, channel, cell))
            .or_default()
            .push(pos);
        true
    }
}

#[test]
fn carrier_sensing_is_local_and_obstacles_spend_margin() {
    let mut air = Air::default();
    assert!(air.acquire(1, 1, [-1, 0, 0]));
    assert!(!air.acquire(1, 1, [63, 0, 0]));
    assert!(air.acquire(1, 1, [64, 0, 0]));
    assert!(air.acquire(2, 1, [63, 0, 0]));
    assert!(air.acquire(1, 2, [63, 0, 0]));
    assert_eq!(quality([0; 3], [32, 0, 0], 36), 40);
    assert_eq!(quality([0; 3], [64, 0, 0], 0), 1);
    assert_eq!(quality([0; 3], [64, 0, 0], 1), 0);
    assert_eq!(quality([0; 3], [48, 48, 0], 0), 0);
    assert_eq!(quality([i32::MIN; 3], [i32::MAX; 3], 0), 0);
}
