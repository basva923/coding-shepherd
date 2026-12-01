//! Cron schedules: when a routine runs.
//!
//! Five fields — minute, hour, day of the month, month, day of the week —
//! as cron has had them since the seventies, because that is what people
//! who schedule things already know how to write and to read. Supported:
//! `*`, lists (`1,15`), ranges (`1-5`), steps (`*/10`, `8-18/2`), names
//! (`mon`, `jan`), `7` for Sunday, and the shorthands `@hourly`, `@daily`,
//! `@weekly`, `@monthly` and `@yearly`. When both the day of the month and
//! the day of the week are given, a day that matches either one counts, as
//! in cron.
//!
//! A schedule is read in a time zone ([`crate::tz`]): nine o'clock stays
//! nine o'clock when the clocks change.

use crate::tz::{Zone, civil_from_days, weekday};

const DAY: i64 = 86_400;
/// How far ahead a next run is looked for. A schedule that names a date
/// that exists (29 February) runs within this; one that does not, never.
const HORIZON_DAYS: i64 = 366 * 9;

/// A parsed schedule: for each field, the values that match, as bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
    /// Whether the day of the month and the day of the week were given
    /// (not `*`): when both are, either may match.
    day_given: bool,
    weekday_given: bool,
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const WEEKDAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// One number of a field: digits, or a name where the field has names.
fn value(text: &str, names: &[&str], first: u32) -> Option<u32> {
    if !text.is_empty() && text.len() <= 2 && text.bytes().all(|b| b.is_ascii_digit()) {
        return text.parse().ok();
    }
    let lower = text.to_ascii_lowercase();
    names.iter().position(|name| *name == lower).map(|index| index as u32 + first)
}

/// Parse one field into the set of values it matches.
fn field(text: &str, what: &str, min: u32, max: u32, names: &[&str]) -> Result<u64, String> {
    let bad = || format!("the {what} \"{text}\" is not valid: use {min}-{max}, *, lists (1,2), ranges (1-5) and steps (*/2)");
    let mut set = 0u64;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, step.parse::<u32>().ok().filter(|step| (1..=max).contains(step)).ok_or_else(bad)?),
            None => (part, 1),
        };
        let (from, to) = if range == "*" {
            (min, max)
        } else if let Some((from, to)) = range.split_once('-') {
            (value(from, names, min).ok_or_else(bad)?, value(to, names, min).ok_or_else(bad)?)
        } else {
            let single = value(range, names, min).ok_or_else(bad)?;
            // `5/15` means from 5 on, every 15.
            (single, if part.contains('/') { max } else { single })
        };
        if from < min || to > max || from > to {
            return Err(bad());
        }
        let mut at = from;
        while at <= to {
            set |= 1 << at;
            at += step;
        }
    }
    Ok(set)
}

impl Schedule {
    pub fn parse(text: &str) -> Result<Schedule, String> {
        let text = text.trim();
        let expanded = match text.to_ascii_lowercase().as_str() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            "@yearly" | "@annually" => "0 0 1 1 *",
            _ => text,
        };
        let parts: Vec<&str> = expanded.split_whitespace().collect();
        let [minute, hour, day, month, week] = parts.as_slice() else {
            return Err(
                "a schedule has five parts: minute, hour, day of the month, month and day of the week — for example \"0 9 * * 1-5\" for weekdays at nine"
                    .into(),
            );
        };
        // Sunday is 0, and 7 as well.
        let weekdays = field(week, "day of the week", 0, 7, &WEEKDAYS)?;
        Ok(Schedule {
            minutes: field(minute, "minute", 0, 59, &[])?,
            hours: field(hour, "hour", 0, 23, &[])?,
            days: field(day, "day of the month", 1, 31, &[])?,
            months: field(month, "month", 1, 12, &MONTHS)?,
            weekdays: (weekdays | (weekdays >> 7)) & 0x7f,
            day_given: !day.starts_with('*'),
            weekday_given: !week.starts_with('*'),
        })
    }

    fn day_matches(&self, month: u32, day: u32, weekday: u32) -> bool {
        if self.months & (1 << month) == 0 {
            return false;
        }
        let (by_date, by_weekday) = (self.days & (1 << day) != 0, self.weekdays & (1 << weekday) != 0);
        if self.day_given && self.weekday_given { by_date || by_weekday } else { by_date && by_weekday }
    }

    /// The first run after `after` (milliseconds since the epoch), or
    /// `None` when the schedule names a date that never comes.
    pub fn next_after(&self, after: i64, zone: &Zone) -> Option<i64> {
        let after = after.div_euclid(1000);
        let first = (after + zone.offset_at(after) as i64).div_euclid(DAY);
        // A day earlier too: around a clock change a time of that day can
        // still lie ahead.
        for days in first - 1..first + HORIZON_DAYS {
            let (_, month, day) = civil_from_days(days);
            if !self.day_matches(month, day, weekday(days)) {
                continue;
            }
            // Clock times do not map to moments in order on the day the
            // clocks change, so the earliest is taken from all of the day.
            let mut next: Option<i64> = None;
            for hour in (0..24).filter(|hour| self.hours & (1 << hour) != 0) {
                for minute in (0..60).filter(|minute| self.minutes & (1 << minute) != 0) {
                    let moment = zone.to_moment(days * DAY + hour * 3600 + minute * 60);
                    if moment > after && next.is_none_or(|best| moment < best) {
                        next = Some(moment);
                    }
                }
            }
            if let Some(moment) = next {
                return Some(moment * 1000);
            }
        }
        None
    }

    /// The shortest time between two runs, in milliseconds, looking at the
    /// runs of the coming time. `None` when it never runs.
    pub fn shortest_gap(&self, from: i64, zone: &Zone) -> Option<i64> {
        let mut at = self.next_after(from, zone)?;
        let mut shortest = i64::MAX;
        // Dense schedules repeat within a day and show their shortest gap
        // at once; sparse ones have none worth finding.
        for _ in 0..400 {
            let Some(next) = self.next_after(at, zone) else { break };
            shortest = shortest.min(next - at);
            at = next;
        }
        Some(shortest)
    }
}

/// The date and time of a moment in a zone, for messages: `2026-12-01 09:00`.
pub fn local_time(moment: i64, zone: &Zone) -> String {
    let local = moment.div_euclid(1000) + zone.offset_at(moment.div_euclid(1000)) as i64;
    let (year, month, day) = civil_from_days(local.div_euclid(DAY));
    let of_day = local.rem_euclid(DAY);
    format!("{year}-{month:02}-{day:02} {:02}:{:02}", of_day / 3600, of_day % 3600 / 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tz::days_from_civil;
    use crate::tz::tests::brussels;

    /// The moment of a date and time in UTC, in milliseconds.
    fn at(year: i64, month: u32, day: u32, hour: i64, minute: i64) -> i64 {
        (days_from_civil(year, month, day) * DAY + hour * 3600 + minute * 60) * 1000
    }

    fn runs(schedule: &str, zone: &Zone, from: i64, count: usize) -> Vec<String> {
        let schedule = Schedule::parse(schedule).unwrap();
        let mut at = from;
        (0..count)
            .map(|_| {
                at = schedule.next_after(at, zone).unwrap();
                local_time(at, zone)
            })
            .collect()
    }

    #[test]
    fn schedules_are_parsed_as_cron_writes_them() {
        let utc = Zone::utc();
        let from = at(2026, 12, 1, 8, 30); // a Tuesday
        assert_eq!(runs("0 9 * * *", &utc, from, 2), ["2026-12-01 09:00", "2026-12-02 09:00"]);
        assert_eq!(runs("*/20 * * * *", &utc, from, 3), ["2026-12-01 08:40", "2026-12-01 09:00", "2026-12-01 09:20"]);
        assert_eq!(runs("0 9 * * 1-5", &utc, at(2026, 12, 4, 10, 0), 2), ["2026-12-07 09:00", "2026-12-08 09:00"], "the weekend is skipped");
        assert_eq!(runs("30 7 * * mon,THU", &utc, from, 2), ["2026-12-03 07:30", "2026-12-07 07:30"]);
        assert_eq!(runs("0 0 1 jan *", &utc, from, 1), ["2027-01-01 00:00"]);
        assert_eq!(runs("0 12 * * 7", &utc, from, 1), ["2026-12-06 12:00"], "7 is Sunday too");
        assert_eq!(runs("15 8-18/5 * * *", &utc, from, 3), ["2026-12-01 13:15", "2026-12-01 18:15", "2026-12-02 08:15"]);
        assert_eq!(runs("5/25 6 * * *", &utc, from, 3), ["2026-12-02 06:05", "2026-12-02 06:30", "2026-12-02 06:55"]);
        assert_eq!(runs("@daily", &utc, from, 1), ["2026-12-02 00:00"]);
        assert_eq!(runs("@weekly", &utc, from, 1), ["2026-12-06 00:00"]);
        assert_eq!(runs("0 0 29 2 *", &utc, from, 1), ["2028-02-29 00:00"], "a date that only exists in leap years");
        // Day of the month and day of the week together: either one.
        assert_eq!(runs("0 0 13 * fri", &utc, from, 3), ["2026-12-04 00:00", "2026-12-11 00:00", "2026-12-13 00:00"]);
        // The run after a run is the next one, not the same.
        assert_eq!(runs("0 9 * * *", &utc, at(2026, 12, 1, 9, 0), 1), ["2026-12-02 09:00"]);
    }

    #[test]
    fn what_is_not_a_schedule_is_refused_with_a_reason() {
        for bad in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * 32 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "5-1 * * * *",
            "a * * * *",
            "1,,2 * * * *",
            "* * * mon *",
            "@reboot",
            "1.5 * * * *",
            "-1 * * * *",
            "* * * * mon-",
        ] {
            assert!(Schedule::parse(bad).is_err(), "{bad:?}");
        }
        assert!(Schedule::parse("x * * * *").unwrap_err().contains("minute"));
        assert!(Schedule::parse("every day").unwrap_err().contains("five parts"));
        // A date that never comes is a schedule, but never runs.
        let never = Schedule::parse("0 0 31 2 *").unwrap();
        assert_eq!(never.next_after(0, &Zone::utc()), None);
        assert_eq!(never.shortest_gap(0, &Zone::utc()), None);
    }

    #[test]
    fn a_schedule_follows_the_clocks_of_its_zone() {
        let zone = brussels();
        // Nine in Brussels is eight UTC in winter and seven in summer.
        let nine = Schedule::parse("0 9 * * *").unwrap();
        assert_eq!(nine.next_after(at(2026, 12, 1, 0, 0), &zone), Some(at(2026, 12, 1, 8, 0)));
        assert_eq!(nine.next_after(at(2026, 7, 1, 0, 0), &zone), Some(at(2026, 7, 1, 7, 0)));
        // The night the clocks go forward (29 March 2026, 02:00 becomes 03:00):
        // half past two does not exist and runs at half past three.
        assert_eq!(runs("30 2 * * *", &zone, at(2026, 3, 28, 12, 0), 2), ["2026-03-29 03:30", "2026-03-30 02:30"]);
        // Every half hour goes on every half hour, through the hour that is skipped.
        assert_eq!(runs("*/30 * * * *", &zone, at(2026, 3, 29, 0, 10), 4), ["2026-03-29 01:30", "2026-03-29 03:00", "2026-03-29 03:30", "2026-03-29 04:00"]);
        // The night they go back (25 October 2026): half past two comes twice and runs once.
        let half_past_two = Schedule::parse("30 2 * * *").unwrap();
        let first = half_past_two.next_after(at(2026, 10, 24, 12, 0), &zone).unwrap();
        assert_eq!(first, at(2026, 10, 25, 0, 30));
        assert_eq!(half_past_two.next_after(first, &zone), Some(at(2026, 10, 26, 1, 30)));
    }

    #[test]
    fn how_often_a_schedule_runs() {
        let utc = Zone::utc();
        let gap = |schedule: &str| Schedule::parse(schedule).unwrap().shortest_gap(0, &utc).unwrap() / 60_000;
        assert_eq!(gap("* * * * *"), 1);
        assert_eq!(gap("*/5 * * * *"), 5);
        assert_eq!(gap("0,3 9 * * *"), 3, "two runs close together count, however rare");
        assert_eq!(gap("0 9 * * *"), 24 * 60);
        assert_eq!(gap("0 9 * * 1-5"), 24 * 60);
        assert_eq!(gap("58 23,0 * * *"), 60, "across midnight too");
    }
}
