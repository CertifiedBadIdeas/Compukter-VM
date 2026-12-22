/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */

use super::FleetTransport;
use crate::FfiStatus;
use compukter_vm::fleet_scheduler::{NetworkPort, NetworkTopology, Radio, SubmitError};

pub const NETWORK_USAGE: usize = 72;
pub const NETWORK_MAX_BYTES: usize = NETWORK_USAGE + 4096 * 3 * 60 + 65536 * 16;

pub fn network_v1(fleet: &FleetTransport, packet: &mut [u8]) -> FfiStatus {
    if !(NETWORK_USAGE..=NETWORK_MAX_BYTES).contains(&packet.len()) {
        return FfiStatus::InvalidArgument;
    }
    let word = |offset| u32::from_le_bytes(packet[offset..offset + 4].try_into().unwrap());
    let long = |offset| u64::from_le_bytes(packet[offset..offset + 8].try_into().unwrap());
    let result = match word(0) {
        0 if packet.len() == NETWORK_USAGE => Ok(fleet.scheduler.network_status()),
        1 if packet.len() == NETWORK_USAGE => fleet.scheduler.network_control(None),
        4 if packet.len() <= NETWORK_USAGE + 8192 * 8 && packet.len().is_multiple_of(8) => {
            let result = fleet.scheduler.network_control(None);
            if result.is_ok() {
                fleet
                    .scheduler
                    .network_activity(packet[NETWORK_USAGE..].as_chunks_mut::<8>().0);
            }
            result
        }
        6 if packet.len() <= NETWORK_USAGE + 8192 * 40
            && (packet.len() - NETWORK_USAGE).is_multiple_of(40) =>
        {
            let result = fleet.scheduler.network_control(None);
            if result.is_ok() {
                fleet
                    .scheduler
                    .network_traffic(packet[NETWORK_USAGE..].as_chunks_mut::<40>().0);
            }
            result
        }
        op @ (12..=14) if (packet.len() - NETWORK_USAGE).is_multiple_of(24) => fleet
            .scheduler
            .network_obstacles(op, packet[NETWORK_USAGE..].as_chunks_mut::<24>().0),
        op @ (8 | 9) if (packet.len() - NETWORK_USAGE).is_multiple_of(24) => fleet
            .scheduler
            .network_paths(packet[NETWORK_USAGE..].as_chunks_mut::<24>().0, op == 9),
        11 if (1..=4096).contains(&word(4))
            && packet.len() == NETWORK_USAGE + 20 * word(4) as usize =>
        {
            let moves: Vec<_> = (NETWORK_USAGE..packet.len())
                .step_by(20)
                .map(|offset| (long(offset), [8, 12, 16].map(|i| word(offset + i) as i32)))
                .collect();
            fleet.scheduler.network_move_radios(&moves)
        }
        2 | 3 | 5 | 7 | 10 => {
            let profiles = word(0) == 10;
            let radio = profiles || word(0) == 7;
            let extended = word(0) != 2;
            let trunks = if radio || word(0) == 5 {
                word(12) as usize
            } else {
                0
            };
            let stride = if profiles {
                60
            } else if radio {
                52
            } else if extended {
                40
            } else {
                32
            };
            let ports = word(4) as usize;
            let links = word(8) as usize;
            if ports
                > if radio {
                    4096 * 3
                } else if extended {
                    8192
                } else {
                    4096
                }
                || trunks > 16384
                || links > 65536 - trunks
                || packet.len() != NETWORK_USAGE + ports * stride + (links + trunks) * 16
            {
                return FfiStatus::InvalidArgument;
            }
            let mut input = NetworkTopology::default();
            let mut offset = NETWORK_USAGE;
            for _ in 0..ports {
                if long(offset) >= 1 << 62
                    || word(offset + 28) > 1
                    || (extended
                        && (word(offset + 32) > if radio { 2 } else { 1 } || word(offset + 36) > 4))
                {
                    return FfiStatus::InvalidArgument;
                }
                let wireless = radio && word(offset + 32) == 2;
                input.ports.push(NetworkPort {
                    radio: wireless.then(|| {
                        let position = [40, 44, 48].map(|i| word(offset + i) as i32);
                        if profiles {
                            Radio {
                                position,
                                power_mw: word(offset + 52),
                                sensitivity_pw: word(offset + 56),
                            }
                        } else {
                            Radio::builtin(position)
                        }
                    }),
                    machine: long(offset)
                        | if wireless {
                            1 << 62
                        } else if extended && word(offset + 32) == 1 {
                            1 << 63
                        } else {
                            0
                        },
                    branch: if extended { word(offset + 36) as u8 } else { 0 },
                    segment: long(offset + 8),
                    address: long(offset + 16),
                    delay: word(offset + 24),
                    directional: word(offset + 28) == 1,
                });
                offset += stride;
            }
            for _ in 0..links {
                input.links.push((long(offset), long(offset + 8)));
                offset += 16;
            }
            for _ in 0..trunks {
                input.trunks.push((long(offset), long(offset + 8)));
                offset += 16;
            }
            fleet.scheduler.network_control(Some(input))
        }
        _ => return FfiStatus::InvalidArgument,
    };
    match result {
        Ok(status) => {
            for (field, value) in packet.as_chunks_mut::<8>().0.iter_mut().zip(status) {
                field.copy_from_slice(&value.to_le_bytes());
            }
            FfiStatus::Ok
        }
        Err(SubmitError::Closed) => FfiStatus::StaleHandle,
        Err(_) => FfiStatus::InvalidArgument,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use compukter_vm::fleet_scheduler::{FleetConfig, FleetMemoryLimits, FleetScheduler};

    #[test]
    fn invalid_topology_and_truncated_packets_leave_tick_unchanged() {
        let fleet = FleetTransport::new(
            FleetScheduler::new_with_autonomous_frames(
                vec![],
                FleetConfig {
                    workers: 1,
                    mailbox_capacity: 8,
                    event_capacity: 8,
                    guest_budget: 8,
                    maintenance_budget: 8,
                    host_budget: 8,
                    maximum_advances_per_tick: 8,
                },
                vec![],
                FleetMemoryLimits::default(),
            )
            .unwrap(),
        );

        for size in [0, 71, 73, NETWORK_MAX_BYTES + 1] {
            assert_eq!(
                network_v1(&fleet, &mut vec![0; size]),
                FfiStatus::InvalidArgument
            );
        }
        let mut bytes = [0; NETWORK_USAGE];
        bytes[0] = 2;
        bytes[4] = 1;
        assert_eq!(network_v1(&fleet, &mut bytes), FfiStatus::InvalidArgument);
        bytes[4] = 0;
        assert_eq!(network_v1(&fleet, &mut bytes), FfiStatus::Ok);
        assert_eq!(bytes, [0; NETWORK_USAGE]);
        bytes[0] = 1;
        assert_eq!(network_v1(&fleet, &mut bytes), FfiStatus::Ok);
        assert_eq!(bytes[0], 1);
        let mut slot = [0xff; NETWORK_USAGE + 40];
        slot[..4].copy_from_slice(&6u32.to_le_bytes());
        assert_eq!(
            network_v1(&fleet, &mut slot[..NETWORK_USAGE + 39]),
            FfiStatus::InvalidArgument
        );
        assert_eq!(network_v1(&fleet, &mut slot), FfiStatus::Ok);
        assert_eq!(slot[0], 2);
        let mut profile = [0; NETWORK_USAGE + 60];
        profile[0] = 10;
        profile[4] = 1;
        profile[NETWORK_USAGE + 24] = 1;
        profile[NETWORK_USAGE + 28] = 1;
        profile[NETWORK_USAGE + 32] = 2;
        profile[NETWORK_USAGE + 52] = 100;
        // A missing receiver threshold or truncated profile cannot replace the topology.
        assert_eq!(network_v1(&fleet, &mut profile), FfiStatus::InvalidArgument);
        profile[NETWORK_USAGE + 56] = 100;
        assert_eq!(
            network_v1(&fleet, &mut profile[..NETWORK_USAGE + 52]),
            FfiStatus::InvalidArgument
        );
        let mut moves = [0; NETWORK_USAGE + 20];
        moves[0] = 11;
        for count in [0u32, 1, 4097, u32::MAX] {
            moves[4..8].copy_from_slice(&count.to_le_bytes());
            assert_eq!(network_v1(&fleet, &mut moves), FfiStatus::InvalidArgument);
        }
        moves[4..8].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(
            network_v1(&fleet, &mut moves[..NETWORK_USAGE + 19]),
            FfiStatus::InvalidArgument
        );
        let mut paths = [0; NETWORK_USAGE + 24];
        paths[0] = 8;
        assert_eq!(
            network_v1(&fleet, &mut paths[..NETWORK_USAGE + 23]),
            FfiStatus::InvalidArgument
        );
        assert_eq!(network_v1(&fleet, &mut paths), FfiStatus::Ok);
        assert_eq!(paths[0], 2);
        paths[0] = 9;
        paths[NETWORK_USAGE + 16] = 101;
        assert_eq!(network_v1(&fleet, &mut paths), FfiStatus::InvalidArgument);
        paths[0] = 12;
        assert_eq!(network_v1(&fleet, &mut paths), FfiStatus::Ok);
        assert_eq!(paths[NETWORK_USAGE..], [0; 24]);
        paths[0] = 13;
        assert_eq!(network_v1(&fleet, &mut paths), FfiStatus::InvalidArgument);
        paths[0] = 14;
        paths[NETWORK_USAGE + 20] = 6;
        assert_eq!(network_v1(&fleet, &mut paths), FfiStatus::InvalidArgument);
        paths[NETWORK_USAGE + 20] = 5;
        assert_eq!(network_v1(&fleet, &mut paths), FfiStatus::Ok);
        let mut oversized = vec![0; NETWORK_USAGE + 2049 * 24];
        oversized[0] = 12;
        assert_eq!(
            network_v1(&fleet, &mut oversized),
            FfiStatus::InvalidArgument
        );
        assert_eq!(slot[NETWORK_USAGE..], [0; 40]);
    }
}
