// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Days and times the way people write them.

use std::cell::RefCell;

use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

use crate::t;

struct Here {
    zone: TimeZone,
    /// Counts hours to twelve, twice a day.
    twelve: bool,
}

thread_local! {
    static HERE: RefCell<Option<Here>> = const { RefCell::new(None) };
}

/// Whether people there say 8:30 PM instead of 20:30, going by a locale such as `en_US.UTF-8`.
fn twelve(locale: &str) -> bool {
    let place = locale.split(['.', '@']).next().unwrap_or_default().rsplit(['_', '-']).next().unwrap_or_default();
    matches!(
        place,
        "US" | "CA" | "AU" | "NZ" | "IN" | "PH" | "PK" | "EG" | "SA" | "CO" | "MX" | "MY" | "C" | "POSIX" | ""
    )
}

/// Uses this time zone and this way to write the time instead of the system's.
pub fn set(zone: TimeZone, twelve: bool) {
    HERE.set(Some(Here { zone, twelve }));
}

fn here<R>(f: impl FnOnce(&Here) -> R) -> R {
    HERE.with_borrow_mut(|h| {
        f(h.get_or_insert_with(|| Here {
            zone: TimeZone::system(),
            twelve: twelve(&sys_locale::get_locale().unwrap_or_default()),
        }))
    })
}

pub fn now() -> i64 {
    Timestamp::now().as_millisecond()
}

fn at(ms: i64) -> ZonedDateTime {
    here(|h| Timestamp::from_millisecond(ms).unwrap_or_default().to_zoned_datetime(h.zone.clone()))
}

/// The hour of the day, from 0 to 23.
pub fn hour(ms: i64) -> i8 {
    at(ms).hour()
}

/// The time of day, such as `8:12 PM`.
pub fn clock(ms: i64) -> String {
    let z = at(ms);
    if here(|h| h.twelve) {
        let h = if z.hour() % 12 == 0 { 12 } else { z.hour() % 12 };
        let half = if z.hour() < 12 { t!("AM") } else { t!("PM") };
        format!("{h}:{:02} {half}", z.minute())
    } else {
        format!("{:02}:{:02}", z.hour(), z.minute())
    }
}

/// A day the way files are named, such as `2026-12-28`.
pub fn file_day(ms: i64) -> String {
    let z = at(ms);
    format!("{:04}-{:02}-{:02}", z.year(), z.month(), z.day())
}

/// A moment the way files are named, such as `2026-12-28 20.12.05`.
pub fn file_name(ms: i64) -> String {
    let z = at(ms);
    format!("{} {:02}.{:02}.{:02}", file_day(ms), z.hour(), z.minute(), z.second())
}

/// The time of day without its half, for tight places.
pub fn short(ms: i64) -> String {
    let t = clock(ms);
    t.split(' ').next().unwrap_or_default().to_owned()
}

/// How many days ago something was. Zero is today.
pub fn days(ms: i64, now: i64) -> i64 {
    let (a, b) = (at(ms).date(), at(now).date());
    i64::from(a.until(b).map(|s| s.get_days()).unwrap_or_default())
}

/// `Today`, `Yesterday`, a weekday, or a date.
pub fn day(ms: i64, now: i64) -> String {
    let z = at(ms);
    match days(ms, now) {
        ..=0 => t!("Today"),
        1 => t!("Yesterday"),
        2..=6 => weekday(&z),
        _ if z.year() == at(now).year() => t!("{month} {day}", month = month(&z), day = z.day()),
        _ => t!("{month} {day}, {year}", month = month(&z), day = z.day(), year = z.year()),
    }
}

/// When someone was last around, in the middle of a sentence.
pub fn ago(ms: i64, now: i64) -> String {
    match days(ms, now) {
        ..=0 => t!("earlier today"),
        1 => t!("yesterday"),
        n @ 2..=59 => t!("{n} days ago", n = n),
        n => t!("{n} months ago", n = n / 30),
    }
}

fn weekday(z: &ZonedDateTime) -> String {
    use jiff::civil::Weekday::*;
    match z.weekday() {
        Monday => t!("Monday"),
        Tuesday => t!("Tuesday"),
        Wednesday => t!("Wednesday"),
        Thursday => t!("Thursday"),
        Friday => t!("Friday"),
        Saturday => t!("Saturday"),
        Sunday => t!("Sunday"),
    }
}

fn month(z: &ZonedDateTime) -> String {
    match z.month() {
        1 => t!("January"),
        2 => t!("February"),
        3 => t!("March"),
        4 => t!("April"),
        5 => t!("May"),
        6 => t!("June"),
        7 => t!("July"),
        8 => t!("August"),
        9 => t!("September"),
        10 => t!("October"),
        11 => t!("November"),
        _ => t!("December"),
    }
}

/// How long something plays, such as `14:32`.
pub fn length(seconds: f64) -> String {
    let s = seconds.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// How long a call was, in words.
pub fn lasted(seconds: f64) -> String {
    let m = (seconds / 60.0).round() as u64;
    match m {
        0 => t!("under a minute"),
        1..=59 => t!("{n} min", n = m),
        _ if m % 60 == 0 => t!("{n} h", n = m / 60),
        _ => t!("{h} h {m} min", h = m / 60, m = m % 60),
    }
}

/// How big a file is.
pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    if b < 1e6 {
        format!("{} KB", (b / 1e3).round().max(1.0))
    } else if b < 1e9 {
        let m = b / 1e6;
        if m >= 100.0 || (m - m.round()).abs() < 0.05 { format!("{} MB", m.round()) } else { format!("{m:.1} MB") }
    } else {
        let g = b / 1e9;
        if g >= 100.0 { format!("{} GB", g.round()) } else { format!("{g:.1} GB") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(s: &str) -> i64 {
        s.parse::<Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn writes_times_the_way_people_do() {
        set(TimeZone::UTC, true);
        assert_eq!(clock(ms("2026-12-03T20:05:00Z")), "8:05 PM");
        assert_eq!(clock(ms("2026-12-03T00:05:00Z")), "12:05 AM");
        assert_eq!(short(ms("2026-12-03T12:30:00Z")), "12:30");
        set(TimeZone::UTC, false);
        assert_eq!(clock(ms("2026-12-03T20:05:00Z")), "20:05");
    }

    #[test]
    fn names_days_by_the_calendar() {
        set(TimeZone::UTC, true);
        let now = ms("2026-12-03T00:30:00Z");
        assert_eq!(day(ms("2026-12-03T00:01:00Z"), now), "Today");
        assert_eq!(day(ms("2026-12-02T23:59:00Z"), now), "Yesterday");
        assert_eq!(day(ms("2026-11-28T12:00:00Z"), now), "Saturday");
        assert_eq!(day(ms("2026-11-26T12:00:00Z"), now), "November 26");
        assert_eq!(day(ms("2025-11-26T12:00:00Z"), now), "November 26, 2025");
    }

    #[test]
    fn knows_who_counts_to_twelve() {
        assert!(twelve("en_US.UTF-8") && twelve("en-US") && twelve(""));
        assert!(!twelve("de_DE.UTF-8") && !twelve("en-GB"));
    }

    #[test]
    fn writes_sizes_and_lengths() {
        assert_eq!(size(300), "1 KB");
        assert_eq!(size(1_800_000), "1.8 MB");
        assert_eq!(size(214_000_000), "214 MB");
        assert_eq!(size(18_000_000), "18 MB");
        assert_eq!(length(872.0), "14:32");
        assert_eq!(length(3700.0), "1:01:40");
        assert_eq!(lasted(42.0 * 60.0), "42 min");
        assert_eq!(lasted(20.0), "under a minute");
    }
}
