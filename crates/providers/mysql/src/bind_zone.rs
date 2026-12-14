//! The session time zone a bound zoned value is written in.
//!
//! MySQL keeps no offset, so a `DateTimeTz` parameter is turned into the session zone's local
//! time, as the dialect's literal does (`MySqlDialect::datetime_tz_literal`): the same instant
//! reads back the same whichever way it was written. **Proxy** (GoF) over the session's
//! `time_zone`: read when first needed, forgotten when a statement may have changed it, and,
//! for a zone named only by an abbreviation, the offsets the server computes are cached per hour.

use crate::dialect::{SessionZone, in_timestamp_range, twin_instant};
use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeDelta};
use std::collections::HashMap;

/// Hours whose offset is remembered before the cache starts again.
const OFFSET_CACHE_LIMIT: usize = 4096;

/// The session zone as far as it is known, and offsets read from the server.
#[derive(Default)]
pub struct BindZone {
    zone: Option<SessionZone>,
    /// Offset in seconds per UTC hour (Unix time / 3600 of the in-range instant asked).
    offsets: HashMap<i64, i64>,
}

impl BindZone {
    /// The zone may have changed (`SET time_zone`, a tracked change): read it again when needed.
    pub fn forget(&mut self) {
        self.zone = None;
        self.offsets.clear();
    }

    /// The session's local time of `value`. `read_zone` asks `server` the server for its zone variables
    /// (`@@session.time_zone`, `@@system_time_zone`); `server_offset(server, utc, epoch)` asks it for the
    /// offset its own rules give the in-range instant `epoch`, whose UTC time is `utc`. `None`
    /// when the server could not answer.
    pub fn local<C>(
        &mut self,
        value: &DateTime<FixedOffset>,
        server: &mut C,
        read_zone: impl FnOnce(&mut C) -> Option<(String, String)>,
        server_offset: impl FnOnce(&mut C, &NaiveDateTime, i64) -> Option<i64>,
    ) -> Option<NaiveDateTime> {
        let zone = match self.zone {
            Some(zone) => zone,
            None => {
                let (session, system) = read_zone(server)?;
                let zone = SessionZone::parse(&session, &system);
                self.zone = Some(zone);
                zone
            }
        };
        if let Some(local) = zone.local(value) {
            return Some(local);
        }
        // A zone the bundled database cannot name: the server's rules decide, at the value's
        // own instant when it is in range, else at its calendar twin's.
        let utc = value.naive_utc();
        let probe = if in_timestamp_range(utc.and_utc().timestamp()) {
            utc
        } else {
            twin_instant(&utc)?
        };
        let epoch = probe.and_utc().timestamp();
        let hour = epoch.div_euclid(3600);
        let offset = match self.offsets.get(&hour) {
            Some(offset) => *offset,
            None => {
                let offset = server_offset(server, &probe, epoch)?;
                if self.offsets.len() >= OFFSET_CACHE_LIMIT {
                    self.offsets.clear();
                }
                self.offsets.insert(hour, offset);
                offset
            }
        };
        utc.checked_add_signed(TimeDelta::seconds(offset))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(text).unwrap()
    }

    #[test]
    fn a_known_zone_converts_without_the_server() {
        let mut zone = BindZone::default();
        let local = zone.local(
            &at("2024-06-01T10:00:00+02:00"),
            &mut (),
            |_| Some(("+00:00".into(), String::new())),
            |_, _, _| panic!("no server offset needed"),
        );
        assert_eq!(local.unwrap().to_string(), "2024-06-01 08:00:00");
        // Read once, then kept.
        let local = zone.local(
            &at("1950-01-01T00:00:00+01:00"),
            &mut (),
            |_| panic!("the zone is known"),
            |_, _, _| panic!("no server offset needed"),
        );
        assert_eq!(local.unwrap().to_string(), "1949-12-31 23:00:00");
    }

    #[test]
    fn an_abbreviated_zone_asks_the_server_once_per_hour() {
        let mut zone = BindZone::default();
        let mut asked = 0;
        for minute in ["10:00", "10:30"] {
            let local = zone.local(
                &at(&format!("2024-06-01T{minute}:00+00:00")),
                &mut (),
                |_| Some(("SYSTEM".into(), "CEST".into())),
                |_, _, _| {
                    asked += 1;
                    Some(7200)
                },
            );
            assert!(local.unwrap().to_string().starts_with("2024-06-01 12:"));
        }
        assert_eq!(asked, 1);
        zone.forget();
        assert!(
            zone.local(
                &at("2024-06-01T10:00:00+00:00"),
                &mut (),
                |_| None,
                |_, _, _| None
            )
            .is_none()
        );
    }
}
