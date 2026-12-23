// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright 2026 Cave Runtime contributors
//! The schedules of CronJobs: five fields as cron has them, `@daily` and its
//! like, and `@every 1h30m`. An hour that a time zone leaves out does not
//! count; one that is there twice counts twice for schedules of every hour.

use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp, ToSpan, Zoned};

/// Why a schedule cannot be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct BadSchedule(String);

/// One field: the values it has, and whether it was written as `*`.
#[derive(Clone, Copy, Debug)]
struct Field {
    bits: u64,
    star: bool,
}

impl Field {
    fn has(&self, n: i8) -> bool {
        self.bits & (1 << n) != 0
    }
}

#[derive(Clone, Debug)]
pub enum Schedule {
    Every(SignedDuration),
    Fields(Fields),
}

#[derive(Clone, Copy, Debug)]
pub struct Fields {
    minute: Field,
    hour: Field,
    day: Field,
    month: Field,
    weekday: Field,
}

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

fn field(text: &str, low: u64, high: u64, names: &[&str]) -> Result<Field, BadSchedule> {
    let bad = |why: &str| BadSchedule(format!("{why}: {text}"));
    let value = |s: &str| -> Result<u64, BadSchedule> {
        let lower = s.to_ascii_lowercase();
        if let Some(i) = names.iter().position(|n| *n == lower) {
            return Ok(i as u64 + low);
        }
        s.parse().map_err(|_| bad("not a number"))
    };
    let mut f = Field {
        bits: 0,
        star: false,
    };
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, s)) => (r, Some(s.parse::<u64>().map_err(|_| bad("not a step"))?)),
            None => (part, None),
        };
        let (first, last) = match range {
            "*" | "?" => {
                f.star |= step.is_none_or(|s| s == 1);
                (low, high)
            }
            r => match r.split_once('-') {
                Some((a, b)) => (value(a)?, value(b)?),
                None if step.is_some() => (value(r)?, high),
                None => (value(r)?, value(r)?),
            },
        };
        // Sunday may be written as 7.
        let top = if names.len() == 7 { 7 } else { high };
        if first < low || last > top {
            return Err(bad("out of range"));
        }
        if first > last {
            return Err(bad("the beginning is after the end"));
        }
        let step = step.unwrap_or(1);
        if step == 0 {
            return Err(bad("a step has to be positive"));
        }
        for n in (first..=last).step_by(step as usize) {
            f.bits |= 1 << if n > high { low } else { n };
        }
    }
    Ok(f)
}

/// `1h30m10s`.
fn duration(s: &str) -> Option<SignedDuration> {
    let (mut total, mut n) = (0i64, String::new());
    for c in s.chars() {
        if c.is_ascii_digit() {
            n.push(c);
            continue;
        }
        let unit = match c {
            'h' => 3600,
            'm' => 60,
            's' => 1,
            _ => return None,
        };
        total = total.checked_add(n.parse::<i64>().ok()?.checked_mul(unit)?)?;
        n.clear();
    }
    (n.is_empty() && total > 0).then(|| SignedDuration::from_secs(total))
}

impl Schedule {
    pub fn parse(text: &str) -> Result<Self, BadSchedule> {
        let text = text.trim();
        if let Some(d) = text.strip_prefix("@every ") {
            let d =
                duration(d.trim()).ok_or_else(|| BadSchedule(format!("not a duration: {d}")))?;
            return Ok(Schedule::Every(d));
        }
        let fields = match text {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            t => t,
        };
        let f: Vec<&str> = fields.split_whitespace().collect();
        let [minute, hour, day, month, weekday] = f[..] else {
            return Err(BadSchedule(format!(
                "expected exactly 5 fields, found {}: {text}",
                f.len()
            )));
        };
        Ok(Schedule::Fields(Fields {
            minute: field(minute, 0, 59, &[])?,
            hour: field(hour, 0, 23, &[])?,
            day: field(day, 1, 31, &[])?,
            month: field(month, 1, 12, &MONTHS)?,
            weekday: field(weekday, 0, 6, &DAYS)?,
        }))
    }

    /// The first time after `t`, or `None` when there is none in five years.
    pub fn next(&self, t: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
        match self {
            Schedule::Every(d) => {
                let whole = Timestamp::from_second(t.as_second()).ok()?;
                whole.checked_add(*d).ok()
            }
            Schedule::Fields(f) => f.next(t, zone),
        }
    }
}

impl Fields {
    fn day_fits(&self, z: &Zoned) -> bool {
        let day = self.day.has(z.day());
        let weekday = self.weekday.has(z.weekday().to_sunday_zero_offset());
        if self.day.star || self.weekday.star {
            day && weekday
        } else {
            day || weekday
        }
    }

    fn next(&self, t: Timestamp, zone: &TimeZone) -> Option<Timestamp> {
        let minute = t.as_second().div_euclid(60) + 1;
        let mut z = Timestamp::from_second(minute * 60)
            .ok()?
            .to_zoned(zone.clone());
        let last = z.year() + 5;
        while z.year() <= last {
            if !self.month.has(z.month()) {
                let first = z.date().first_of_month().checked_add(1.month()).ok()?;
                z = first
                    .to_datetime(Time::midnight())
                    .to_zoned(zone.clone())
                    .ok()?;
            } else if !self.day_fits(&z) {
                let next = z.date().tomorrow().ok()?;
                z = next
                    .to_datetime(Time::midnight())
                    .to_zoned(zone.clone())
                    .ok()?;
            } else if !self.hour.has(z.hour()) {
                // Real minutes, not those of the clock on the wall.
                let left = 60 - i64::from(z.minute());
                z = z.checked_add(SignedDuration::from_mins(left)).ok()?;
            } else if !self.minute.has(z.minute()) {
                z = z.checked_add(SignedDuration::from_mins(1)).ok()?;
            } else {
                return Some(z.timestamp());
            }
        }
        None
    }
}

/// A time zone by its name; UTC for an empty one.
pub fn zone(name: &str) -> Option<TimeZone> {
    if name.is_empty() {
        return Some(TimeZone::UTC);
    }
    TimeZone::get(name).ok()
}
