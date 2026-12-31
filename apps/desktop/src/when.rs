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
#[cfg(any(test, feature = "demo"))]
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

/// Eight in the evening, as an example of how to write a time.
pub fn evening() -> String {
    if here(|h| h.twelve) { format!("8:00 {}", t!("PM")) } else { "20:00".into() }
}

/// A day the way files are named, such as `2026-12-28`.
pub fn file_day(ms: i64) -> String {
    let z = at(ms);
    format!("{:04}-{:02}-{:02}", z.year(), z.month(), z.day())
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

/// A moment that may still come, such as `Tomorrow, 8:00 PM`. [`read`] understands it.
pub fn moment(ms: i64, now: i64) -> String {
    format!("{}, {}", day_ahead(ms, now), clock(ms))
}

/// The same without the time.
pub fn day_ahead(ms: i64, now: i64) -> String {
    let z = at(ms);
    match -days(ms, now) {
        1 => t!("Tomorrow"),
        2..=6 => weekday(&z),
        7.. if z.year() == at(now).year() => t!("{month} {day}", month = month(&z), day = z.day()),
        7.. => t!("{month} {day}, {year}", month = month(&z), day = z.day(), year = z.year()),
        _ => day(ms, now),
    }
}

/// Reads what someone typed for a time: `8 pm`, `tomorrow 20:00`, `Friday, 9:30`, `December 31, 23:00` or
/// `2027-01-31 20:00`. Without a day, it is the next time that the clock says this.
pub fn read(text: &str, now: i64) -> Option<i64> {
    let text = text.trim().to_lowercase();
    let words: Vec<&str> = text.split([' ', ',']).filter(|w| !w.is_empty()).collect();
    let halves = [(t!("AM").to_lowercase(), 0), (t!("PM").to_lowercase(), 12)];
    // The half of the day is a word of its own, or sticks to the hour.
    let (mut days, last) = (words.as_slice(), words.last()?);
    let (mut half, mut time) = (None, *last);
    for (h, add) in &halves {
        if let Some(rest) = last.strip_suffix(h.as_str()) {
            (half, time) = (Some(*add), rest);
        }
    }
    days = &days[..days.len() - 1];
    if time.is_empty() {
        time = days.last()?;
        days = &days[..days.len() - 1];
    }
    let (h, m) = time.split_once(':').unwrap_or((time, "0"));
    let (h, m): (i8, i8) = (h.parse().ok()?, m.parse().ok()?);
    let h = match half {
        Some(add) if (1..=12).contains(&h) => h % 12 + add,
        Some(_) => return None,
        // A lone number is more likely a day than an hour.
        None if !time.contains(':') => return None,
        None => h,
    };
    let time = jiff::civil::Time::new(h, m, 0, 0).ok()?;
    let today = at(now).date();
    let on = |d: jiff::civil::Date| {
        let z = here(|h| d.to_datetime(time).to_zoned_datetime(h.zone.clone())).ok()?;
        Some(z.timestamp().as_millisecond())
    };
    if days.is_empty() {
        return on(today).filter(|t| *t > now).or_else(|| on(today.tomorrow().ok()?));
    }
    let day = days.join(" ");
    if let Ok(d) = day.parse() {
        return on(d);
    }
    let mut d = today;
    for n in 0..366 {
        let z = d.to_zoned_datetime(TimeZone::UTC).ok()?;
        let month = month(&z).to_lowercase();
        let short: String = month.chars().take(3).collect();
        let date = |m: &str| t!("{month} {day}", month = m, day = z.day()).to_lowercase();
        let all = [date(&month), date(&short), format!("{} {}", date(&month), z.year())];
        let near = match n {
            0 => vec![t!("Today")],
            1 => vec![t!("Tomorrow"), weekday(&z)],
            2..=7 => vec![weekday(&z)],
            _ => vec![],
        };
        if all.contains(&day) || near.iter().any(|n| n.to_lowercase() == day) {
            return on(d);
        }
        d = d.tomorrow().ok()?;
    }
    None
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

/// A long time in whole days, but at least one.
pub fn whole_days(ms: u64) -> String {
    match (ms + 43_200_000) / 86_400_000 {
        0 | 1 => t!("a day"),
        n => t!("{n} days", n = n),
    }
}

/// How big a file is.
pub fn size(bytes: u64) -> String {
    let b = bytes as f64;
    if bytes == 0 {
        "0 KB".into()
    } else if b < 1e6 {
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
    fn reads_times_the_way_people_write_them() {
        set(TimeZone::UTC, true);
        // A Monday.
        let now = ms("2026-12-28T18:00:00Z");
        for (s, t) in [
            ("8 pm", "2026-12-28T20:00:00Z"),
            ("8:30PM", "2026-12-28T20:30:00Z"),
            ("5:00 pm", "2026-12-29T17:00:00Z"),
            ("today 9:15", "2026-12-28T09:15:00Z"),
            ("Tomorrow, 20:00", "2026-12-29T20:00:00Z"),
            ("friday 12 am", "2027-01-01T00:00:00Z"),
            ("Monday, 9:00 AM", "2027-01-04T09:00:00Z"),
            ("December 31, 23:00", "2026-12-31T23:00:00Z"),
            ("jan 31 8pm", "2027-01-31T20:00:00Z"),
            ("January 5, 2027, 8:00 PM", "2027-01-05T20:00:00Z"),
            ("2028-02-29 20:00", "2028-02-29T20:00:00Z"),
        ] {
            assert_eq!(read(s, now), Some(ms(t)), "{s}");
        }
        for s in ["", "tomorrow", "25:00", "13 pm", "8", "someday 8 pm", "2027-02-30 20:00", "pm"] {
            assert_eq!(read(s, now), None, "{s}");
        }
        for hours in [1, 5, 30, 100, 170, 2000, 8000] {
            let t = now + hours * 3_600_000;
            assert_eq!(read(&moment(t, now), now), Some(t), "{}", moment(t, now));
        }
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
