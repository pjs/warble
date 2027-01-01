// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Days and times the way people write them.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

use crate::t;

struct Here {
    zone: TimeZone,
    /// Counts hours to twelve, twice a day.
    twelve: bool,
    /// When the system was asked for it, unless it was set here.
    asked: Option<Instant>,
}

impl Here {
    fn of_system() -> Self {
        Self { zone: TimeZone::system(), twelve: twelve_here(), asked: Some(Instant::now()) }
    }
}

/// How often to ask the system again. Whoever travels doesn't start Warble anew for that.
const AGAIN: Duration = Duration::from_secs(60);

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

/// Whether the pattern that a system has for the time, such as `h:mm tt` or `HH:mm`, counts to twelve.
#[cfg(any(test, windows, target_os = "macos"))]
fn twelve_in(pattern: &str) -> bool {
    // What stands between quotes is a word, as in `H 'h' mm`.
    pattern.split('\'').step_by(2).any(|p| p.contains(['h', 'K']))
}

/// The languages of the programs and the way to write a time are two settings, and many people who read English don't
/// count to twelve.
#[cfg(windows)]
fn twelve_here() -> bool {
    use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SSHORTTIME};
    let mut b = [0; 80];
    // SAFETY: It gets the whole buffer, and no name means the settings of whoever is signed in.
    let n = unsafe { GetLocaleInfoEx(windows::core::PCWSTR::null(), LOCALE_SSHORTTIME, Some(&mut b)) };
    let n = usize::try_from(n).unwrap_or(0);
    if n == 0 {
        twelve(&sys_locale::get_locale().unwrap_or_default())
    } else {
        twelve_in(&String::from_utf16_lossy(&b[..n]))
    }
}

#[cfg(target_os = "macos")]
fn twelve_here() -> bool {
    use objc2_foundation::{NSDateFormatter, NSLocale, ns_string};
    // `j` stands for the hours the way someone has set them.
    let now = NSLocale::currentLocale();
    match NSDateFormatter::dateFormatFromTemplate_options_locale(ns_string!("j"), 0, Some(&now)) {
        Some(p) => twelve_in(&p.to_string()),
        None => twelve(&sys_locale::get_locale().unwrap_or_default()),
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn twelve_here() -> bool {
    twelve(&for_times(|k| std::env::var(k).ok()))
}

/// The locale for days and times.
#[cfg(any(test, not(any(windows, target_os = "macos"))))]
fn for_times(get: impl Fn(&str) -> Option<String>) -> String {
    ["LC_ALL", "LC_TIME", "LANG"].into_iter().filter_map(get).find(|l| !l.is_empty()).unwrap_or_default()
}

/// Uses this time zone and this way to write the time instead of the system's.
#[cfg(any(test, feature = "demo"))]
pub fn set(zone: TimeZone, twelve: bool) {
    HERE.set(Some(Here { zone, twelve, asked: None }));
}

fn here<R>(f: impl FnOnce(&Here) -> R) -> R {
    HERE.with_borrow_mut(|h| {
        if h.as_ref().is_none_or(|h| h.asked.is_some_and(|t| t.elapsed() >= AGAIN)) {
            *h = Some(Here::of_system());
        }
        f(h.as_ref().expect("it was set just now"))
    })
}

/// Looks again which time zone this is. Someone may have travelled, or set the computer to another one.
pub fn look_again() {
    look(TimeZone::system);
}

fn look(zone: impl FnOnce() -> TimeZone) {
    HERE.with_borrow_mut(|h| {
        if let Some(h) = h.as_mut().filter(|h| h.asked.is_some()) {
            h.zone = zone();
        }
    });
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
        _ => full_day(&z, now),
    }
}

fn full_day(z: &ZonedDateTime, now: i64) -> String {
    if z.year() == at(now).year() {
        t!("{month} {day}", month = month(z), day = z.day())
    } else {
        t!("{month} {day}, {year}", month = month(z), day = z.day(), year = z.year())
    }
}

/// A day and a time in the middle of a sentence, such as `December 3, 8:12 PM`.
pub fn date(ms: i64, now: i64) -> String {
    format!("{}, {}", full_day(&at(ms), now), clock(ms))
}

/// The days for the headings in a chat, from one message to the next.
#[derive(Clone, Copy, Debug, Default)]
pub struct Headings(Option<(i64, i64)>);

impl Headings {
    /// The day of the next message, if it needs a new heading. What comes next in a chat was said later. So if it is dated
    /// some hours before, on the evening of the day before, the clock of whoever wrote it is only a little behind.
    pub fn next(&mut self, ms: i64, now: i64) -> Option<i64> {
        const BEHIND: i64 = 12 * 3_600_000;
        let d = days(ms, now).max(0);
        match &mut self.0 {
            Some((day, last)) if *day == d || (d > *day && *last - ms < BEHIND) => {
                *last = ms.max(*last);
                None
            }
            h => {
                *h = Some((d, ms));
                Some(d)
            }
        }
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
        7.. => full_day(&z, now),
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
    for n in 0..=7 {
        let z = d.to_zoned_datetime(TimeZone::UTC).ok()?;
        let near = match n {
            0 => vec![t!("Today")],
            1 => vec![t!("Tomorrow"), weekday(&z)],
            _ => vec![weekday(&z)],
        };
        if near.iter().any(|n| n.to_lowercase() == day) {
            return on(d);
        }
        d = d.tomorrow().ok()?;
    }
    let (day, year) = match days.split_last() {
        Some((y, rest)) if y.len() == 4 && !rest.is_empty() => match y.parse::<i16>() {
            Ok(y) => (rest.join(" "), Some(y)),
            Err(_) => (day, None),
        },
        _ => (day, None),
    };
    let (m, n) = month_and_day(&day)?;
    if let Some(y) = year {
        return on(jiff::civil::Date::new(y, m, n).ok()?);
    }
    // Around the turn of most centuries, it takes eight years until there is a February 29 again.
    let next = (today.year()..=today.year().saturating_add(8)).filter_map(|y| jiff::civil::Date::new(y, m, n).ok());
    next.filter(|d| *d >= today).find_map(on)
}

/// Finds `december 31` or `dec 31` among all the days that a year can have.
fn month_and_day(text: &str) -> Option<(i8, i8)> {
    // A year with a leap day has them all.
    let mut d = jiff::civil::date(2000, 1, 1);
    while d.year() == 2000 {
        let month = month(&d.to_zoned_datetime(TimeZone::UTC).ok()?).to_lowercase();
        let short: String = month.chars().take(3).collect();
        let is = |m: &str| t!("{month} {day}", month = m, day = d.day()).to_lowercase() == text;
        if is(&month) || is(&short) {
            return Some((d.month(), d.day()));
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
        _ if m.is_multiple_of(60) => t!("{n} h", n = m / 60),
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
        assert_eq!(date(ms("2026-12-03T00:12:00Z"), now), "December 3, 12:12 AM");
        assert_eq!(date(ms("2025-11-26T20:12:00Z"), now), "November 26, 2025, 8:12 PM");
    }

    #[test]
    fn a_traveller_gets_the_time_of_the_place() {
        HERE.set(None);
        look(|| TimeZone::UTC);
        let noon = ms("2026-12-03T12:00:00Z");
        here(|_| ());
        for (name, hour, day) in [
            ("Etc/GMT+12", 0, 3),
            ("America/St_Johns", 8, 3),
            ("Asia/Kathmandu", 17, 3),
            ("Pacific/Chatham", 1, 4),
            ("Pacific/Kiritimati", 2, 4),
        ] {
            look(|| TimeZone::get(name).unwrap());
            assert_eq!((at(noon).hour(), at(noon).day()), (hour, day), "{name}");
        }
        set(TimeZone::UTC, true);
        look(|| TimeZone::get("Asia/Tokyo").unwrap());
        assert_eq!(hour(noon), 12, "a test keeps the one it chose");
    }

    #[test]
    fn days_are_right_when_the_clocks_change() {
        // On March 29 the day has 23 hours in Berlin, and on October 25 it has 25.
        set(TimeZone::get("Europe/Berlin").unwrap(), false);
        for (then, now, n) in [
            ("2026-03-28T22:59:00Z", "2026-03-29T21:59:00Z", 1),
            ("2026-03-28T23:00:00Z", "2026-03-29T21:59:00Z", 0),
            ("2026-10-24T21:59:00Z", "2026-10-25T22:59:00Z", 1),
            ("2026-10-24T22:00:00Z", "2026-10-25T22:59:00Z", 0),
        ] {
            assert_eq!(days(ms(then), ms(now)), n, "{then} {now}");
        }
        assert_eq!(read("tomorrow 20:00", ms("2026-03-28T12:00:00Z")), Some(ms("2026-03-29T18:00:00Z")));
        // Samoa went from Thursday straight to Saturday, which was two days later by the calendar.
        set(TimeZone::get("Pacific/Apia").unwrap(), false);
        assert_eq!(day(ms("2011-12-30T09:59:00Z"), ms("2011-12-30T10:01:00Z")), "Thursday");
    }

    #[test]
    fn a_clock_that_is_behind_opens_no_day_again() {
        set(TimeZone::UTC, true);
        let now = ms("2026-12-03T09:00:00Z");
        let mut all = Headings::default();
        for (t, heading) in [
            ("2026-12-01T20:00:00Z", Some(2)),
            ("2026-12-02T23:58:00Z", Some(1)),
            ("2026-12-03T00:01:00Z", Some(0)),
            ("2026-12-02T20:40:00Z", None),
            ("2026-12-02T20:41:00Z", None),
            ("2026-12-03T00:02:00Z", None),
            // By a clock that is ahead.
            ("2026-12-04T00:30:00Z", None),
            // By one that is years behind.
            ("2024-12-02T00:00:00Z", Some(731)),
            ("2026-12-03T08:00:00Z", Some(0)),
        ] {
            assert_eq!(all.next(ms(t), now), heading, "{t}");
        }
    }

    #[test]
    fn knows_who_counts_to_twelve() {
        assert!(twelve("en_US.UTF-8") && twelve("en-US") && twelve(""));
        assert!(!twelve("de_DE.UTF-8") && !twelve("en-GB"));
    }

    #[test]
    fn the_language_does_not_tell_the_hours() {
        let set = |all: &'static [(&str, &str)]| {
            twelve(&for_times(|k| all.iter().find(|(n, _)| *n == k).map(|(_, v)| (*v).to_owned())))
        };
        assert!(set(&[("LANG", "en_US.UTF-8")]));
        assert!(!set(&[("LANG", "en_US.UTF-8"), ("LC_TIME", "de_DE.UTF-8"), ("LANGUAGE", "en_US")]));
        assert!(set(&[("LANG", "de_DE.UTF-8"), ("LC_TIME", "en_US.UTF-8"), ("LC_ALL", "")]));
        for (pattern, yes) in [
            ("h:mm tt", true),
            ("HH:mm", false),
            ("H:mm", false),
            ("h a", true),
            ("a K:mm", true),
            ("HH 'h' mm", false),
        ] {
            assert_eq!(twelve_in(pattern), yes, "{pattern}");
        }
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

    #[test]
    fn a_new_time_zone_counts_without_a_new_start() {
        let Some(before) = Instant::now().checked_sub(AGAIN) else { return };
        let far = TimeZone::fixed(jiff::tz::offset(-11));
        HERE.set(Some(Here { zone: far.clone(), twelve: true, asked: Some(Instant::now()) }));
        assert_eq!(at(0).time_zone(), &far);
        HERE.set(Some(Here { zone: far.clone(), twelve: true, asked: Some(before) }));
        assert_ne!(at(0).time_zone(), &far);
        // What was set by hand stays.
        set(far.clone(), true);
        assert_eq!(at(0).time_zone(), &far);
    }

    #[test]
    fn leap_days_are_days_like_any_other() {
        set(TimeZone::UTC, false);
        for (year, leap) in [(2000, true), (2026, false), (2027, false), (2028, true), (2100, false), (2400, true)] {
            let on = |d: &str| ms(&format!("{year}-{d}T12:00:00Z"));
            let (feb, mar) = (on("02-28"), on("03-01"));
            assert_eq!(days(feb, mar), if leap { 2 } else { 1 }, "{year}");
            assert_eq!(day(feb, mar) == "Yesterday", !leap, "{year}");
            assert_eq!(day_ahead(mar, feb) == "Tomorrow", !leap, "{year}");
            let next = if leap { format!("{year}-02-29T20:00:00Z") } else { format!("{year}-03-01T20:00:00Z") };
            assert_eq!(read("tomorrow 20:00", feb), Some(ms(&next)));
            assert_eq!(read(&format!("{year}-02-29 20:00"), feb).is_some(), leap);
            assert_eq!(read(&format!("February 29, {year}, 20:00"), feb).is_some(), leap);
            if leap {
                let between = on("02-29");
                assert_eq!((day(between, mar), day(feb, between)), ("Yesterday".into(), "Yesterday".into()));
                assert_eq!(day(between, on("03-20")), "February 29");
                assert_eq!(file_day(between), format!("{year}-02-29"));
            }
            let new_year = ms(&format!("{}-01-01T00:00:00Z", year + 1));
            assert_eq!(days(on("01-01"), new_year), if leap { 366 } else { 365 });
            assert_eq!(day(new_year - 1, new_year), "Yesterday");
        }
    }

    #[test]
    fn reads_days_that_are_years_away() {
        set(TimeZone::UTC, true);
        let now = ms("2027-01-01T18:00:00Z");
        for (s, now, t) in [
            ("February 29, 8 pm", "2027-02-28T12:00:00Z", "2028-02-29T20:00:00Z"),
            ("feb 29 8 pm", "2027-01-01T12:00:00Z", "2028-02-29T20:00:00Z"),
            ("feb 29 8 pm", "2096-03-01T12:00:00Z", "2104-02-29T20:00:00Z"),
            ("February 29, 2028, 8:00 PM", "2027-01-01T12:00:00Z", "2028-02-29T20:00:00Z"),
            ("January 1, 8 pm", "2028-01-02T12:00:00Z", "2029-01-01T20:00:00Z"),
        ] {
            assert_eq!(read(s, ms(now)), Some(ms(t)), "{s}");
        }
        assert_eq!(read("February 29, 2027, 8 pm", now), None);
        // What Warble writes itself can be read again.
        for days in [364, 365, 366, 424, 800, 5000] {
            let t = now + days * 86_400_000;
            assert_eq!(read(&moment(t, now), now), Some(t), "{}", moment(t, now));
        }
    }
}
