/*
 * The Compukters Developers
 * Copyright 2026 Vsevolod Petrov (lazyhat)
 * Licensed under the Apache License, Version 2.0.
 */

use super::FleetTransport;
use crate::FfiStatus;
use compukter_vm::experimental_fleet_scheduler::{ClockMember, SubmitError};
use std::time::{Duration, Instant};

pub const CLOCK_HEADER: usize = 40;
pub const CLOCK_USAGE: usize = 24;
pub const CLOCK_MAX_BYTES: usize = CLOCK_HEADER + 4096 * 16;

/// A usage query has 24 bytes. A tick header carries four u64s (tick,
/// capacity, worker time and remaining authorization), u32 cap and i32 count.
/// Count -1 reuses the roster. Each record holds u64 machine and u64 flags.
pub fn clock_v1(fleet: &FleetTransport, packet: &mut [u8]) -> FfiStatus {
    if packet.len() == 32 {
        let machine = u64::from_le_bytes(packet[0..8].try_into().unwrap());
        let tick = u64::from_le_bytes(packet[8..16].try_into().unwrap());
        if machine > i64::MAX as u64
            || tick > i64::MAX as u64
            || packet[16..].iter().any(|&v| v != 0)
        {
            return FfiStatus::InvalidArgument;
        }
        return match fleet.scheduler.release_clock_member(machine, tick) {
            Ok(()) => FfiStatus::Ok,
            Err(SubmitError::Full) => FfiStatus::BusyHandle,
            Err(SubmitError::Closed) => FfiStatus::StaleHandle,
            Err(_) => FfiStatus::InvalidArgument,
        };
    }
    if packet.len() != CLOCK_USAGE {
        if !(CLOCK_HEADER..=CLOCK_MAX_BYTES).contains(&packet.len()) {
            return FfiStatus::InvalidArgument;
        }
        let word = |at| u64::from_le_bytes(packet[at..at + 8].try_into().unwrap());
        let tick = word(0);
        let capacity = word(8);
        let time = word(16);
        let lifetime = word(24);
        let cap = u32::from_le_bytes(packet[32..36].try_into().unwrap());
        let count = i32::from_le_bytes(packet[36..40].try_into().unwrap());
        if [tick, capacity, time, lifetime]
            .iter()
            .any(|v| *v > i64::MAX as u64)
            || cap == 0
            || cap > i32::MAX as u32
            || !(-1..=4096).contains(&count)
            || packet.len() != CLOCK_HEADER + count.max(0) as usize * 16
        {
            return FfiStatus::InvalidArgument;
        }
        let Some(deadline) = Instant::now().checked_add(Duration::from_nanos(lifetime)) else {
            return FfiStatus::InvalidArgument;
        };
        let mut members = Vec::with_capacity(count.max(0) as usize);
        for at in (CLOCK_HEADER..packet.len()).step_by(16) {
            let machine = word(at);
            let flags = word(at + 8);
            if machine > i64::MAX as u64 || flags > 7 {
                return FfiStatus::InvalidArgument;
            }
            members.push(ClockMember {
                machine,
                demand: flags & 1 != 0,
                receipt: flags & 2 != 0,
                gated: flags & 4 != 0,
            });
        }
        if let Err(error) = fleet.scheduler.publish_tick(
            tick,
            cap,
            capacity,
            Duration::from_nanos(time),
            deadline,
            (count != -1).then_some(members.as_slice()),
        ) {
            return match error {
                SubmitError::Full => FfiStatus::BusyHandle,
                SubmitError::Closed => FfiStatus::StaleHandle,
                _ => FfiStatus::InvalidArgument,
            };
        }
    }
    let (fields, _) = packet.as_chunks_mut::<8>();
    for (field, value) in fields.iter_mut().zip(fleet.scheduler.clock_usage()) {
        field.copy_from_slice(&value.min(i64::MAX as u64).to_le_bytes());
    }
    FfiStatus::Ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use compukter_vm::experimental_fleet_scheduler::{
        FleetConfig, FleetMemoryLimits, FleetScheduler,
    };

    #[test]
    fn rejects_invalid_packets_before_installing_a_tick() {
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
        let header = || {
            let mut bytes = vec![0; CLOCK_HEADER];
            bytes[32..36].copy_from_slice(&1u32.to_le_bytes());
            bytes
        };
        for size in [0, 23, 25, 39, 41, CLOCK_MAX_BYTES + 1] {
            assert_eq!(
                clock_v1(&fleet, &mut vec![0; size]),
                FfiStatus::InvalidArgument
            );
        }
        let mut bad = header();
        bad[36..40].copy_from_slice(&(-1i32).to_le_bytes());
        assert_eq!(clock_v1(&fleet, &mut bad), FfiStatus::InvalidArgument);
        let mut bad = header();
        bad[36..40].copy_from_slice(&1u32.to_le_bytes());
        bad.extend([0; 16]);
        bad[48] = 8;
        assert_eq!(clock_v1(&fleet, &mut bad), FfiStatus::InvalidArgument);
        assert_eq!(clock_v1(&fleet, &mut header()), FfiStatus::Ok);
        assert_eq!(clock_v1(&fleet, &mut header()), FfiStatus::InvalidArgument);
        assert_eq!(clock_v1(&fleet, &mut [0; 24]), FfiStatus::Ok);
    }
}
