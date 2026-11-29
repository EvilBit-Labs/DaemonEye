//! The hashed projection of an event procmond wrote to its WAL.

use std::time::{SystemTime, UNIX_EPOCH};

use collector_core::event::ProcessEvent;
use daemoneye_lib::audit::event_hash::{EventProjection, EventType};

fn unix_ns(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_nanos()).unwrap_or(i64::MAX),
        Err(before) => {
            i64::try_from(before.duration().as_nanos()).map_or(i64::MIN, i64::saturating_neg)
        }
    }
}

/// The WAL's event type string; `None` for one procmond never writes.
#[must_use]
pub fn event_type(wal_type: &str) -> Option<EventType> {
    match wal_type {
        "start" => Some(EventType::Start),
        "stop" => Some(EventType::Stop),
        "modify" => Some(EventType::Modify),
        _ => None,
    }
}

/// Projects an already sanitised event. The command line is joined as it is on the wire, so a
/// reader holding the delivered event computes the same hash.
#[must_use]
pub fn projection(
    wal_sequence: u64,
    event: &ProcessEvent,
    event_type: EventType,
) -> EventProjection {
    EventProjection {
        wal_sequence,
        event_type,
        pid: event.pid,
        ppid: event.ppid,
        name: event.name.clone(),
        executable_path: event.executable_path.clone(),
        command_line: Some(event.command_line.join(" ")),
        start_time_ns: event.start_time.map(unix_ns),
        executable_hash: event.executable_hash.clone(),
        hash_algorithm: event.hash_algorithm.clone(),
        collection_time_ns: unix_ns(event.timestamp),
    }
}
