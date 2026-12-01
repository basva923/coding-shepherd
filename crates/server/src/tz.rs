//! Time zones, read from the system's zone files.
//!
//! A routine's schedule is in the owner's time zone: "every day at nine" has
//! to stay at nine when the clocks change. That takes the zone's rules, and
//! every Unix system has them as TZif files (RFC 8536) under
//! `/usr/share/zoneinfo`. Reading one is a page of code: a list of moments at
//! which the offset from UTC changed, and a rule for the time after the last
//! of them. A date-and-time crate with its own copy of the database would be
//! the usual way; this server needs two questions answered.
//!
//! The name of a zone comes from a browser and becomes a path, so only names
//! made of the characters zone names are made of are looked up.

use std::path::PathBuf;

const DAY: i64 = 86_400;

/// A time zone: what the clocks there read at any moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Zone {
    /// `(moment, seconds east of UTC from then on)`, in order.
    transitions: Vec<(i64, i32)>,
    /// The offset before the first transition.
    initial: i32,
    /// What holds after the last transition.
    rule: Option<Rule>,
}

/// The repeating part of a zone, as a POSIX `TZ` string says it:
/// `CET-1CEST,M3.5.0,M10.5.0/3`.
#[derive(Debug, Clone, PartialEq)]
struct Rule {
    std: i32,
    /// Daylight saving time: its offset, when it starts and when it ends.
    dst: Option<(i32, Change, Change)>,
}

/// A moment in a year at which the clocks change, in local time.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Change {
    day: Day,
    /// Seconds after midnight; may be negative or beyond a day.
    time: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Day {
    /// `Mm.w.d`: weekday `d` (0 = Sunday) of week `w` (5 = the last) of month `m`.
    Month(u32, u32, u32),
    /// `Jn`: day 1–365, February 29 never counted.
    Julian(u32),
    /// `n`: day 0–365, February 29 counted.
    Zero(u32),
}

/// Days since 1970-01-01 of a date in the proleptic Gregorian calendar.
pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = (month as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date `days` after 1970-01-01: year, month (1–12), day (1–31).
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// The day of the week of a day count: 0 = Sunday.
pub fn weekday(days: i64) -> u32 {
    (days + 4).rem_euclid(7) as u32
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        4 | 6 | 9 | 11 => 30,
        2 => 28 + u32::from(is_leap(year)),
        _ => 31,
    }
}

impl Change {
    /// The moment of this change in `year`, as local seconds since the epoch
    /// (to be corrected by the offset in force before it).
    fn local(&self, year: i64) -> i64 {
        let day = match self.day {
            Day::Month(month, week, wanted) => {
                let first = days_from_civil(year, month, 1);
                let mut day = first + (wanted + 7 - weekday(first)) as i64 % 7 + 7 * (week as i64 - 1);
                // Week 5 is the last one that has that weekday.
                while day >= first + days_in_month(year, month) as i64 {
                    day -= 7;
                }
                day
            }
            Day::Julian(n) => days_from_civil(year, 1, 1) + n as i64 - 1 + i64::from(is_leap(year) && n >= 60),
            Day::Zero(n) => days_from_civil(year, 1, 1) + n as i64,
        };
        day * DAY + self.time as i64
    }
}

impl Rule {
    fn offset_at(&self, moment: i64) -> i32 {
        let Some((dst, start, end)) = self.dst else { return self.std };
        // The year the moment is in, there. A change never falls close
        // enough to New Year for the choice of offset to matter.
        let (year, _, _) = civil_from_days((moment + self.std as i64).div_euclid(DAY));
        // Each change is said in the local time that holds before it.
        let start = start.local(year) - self.std as i64;
        let end = end.local(year) - dst as i64;
        let summer = if start < end { (start..end).contains(&moment) } else { moment >= start || moment < end };
        if summer { dst } else { self.std }
    }

    /// Parse a POSIX `TZ` string. `None` for anything that is not one.
    fn parse(text: &str) -> Option<Rule> {
        let mut rest = text.trim();
        take_name(&mut rest)?;
        // Offsets in a TZ string count west of Greenwich.
        let std = -take_offset(&mut rest)?;
        if rest.is_empty() {
            return Some(Rule { std, dst: None });
        }
        take_name(&mut rest)?;
        let dst = if rest.starts_with(',') || rest.is_empty() { std + 3600 } else { -take_offset(&mut rest)? };
        // Daylight saving time without dates is not something a zone file says.
        let dates = rest.strip_prefix(',')?;
        let (start, end) = dates.split_once(',')?;
        Some(Rule { std, dst: Some((dst, take_change(start)?, take_change(end)?)) })
    }
}

/// Step over a zone abbreviation: letters, or anything between `<` and `>`.
fn take_name(rest: &mut &str) -> Option<()> {
    let len = if rest.starts_with('<') { rest.find('>')? + 1 } else { rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len()) };
    if len < 3 {
        return None;
    }
    *rest = &rest[len..];
    Some(())
}

/// `[+-]hh[:mm[:ss]]` at the start of `rest`, in seconds.
fn take_offset(rest: &mut &str) -> Option<i32> {
    let len = rest.find(|c: char| !(c.is_ascii_digit() || matches!(c, '+' | '-' | ':'))).unwrap_or(rest.len());
    let (text, after) = rest.split_at(len);
    *rest = after;
    let (sign, digits) = match text.as_bytes().first()? {
        b'-' => (-1, &text[1..]),
        b'+' => (1, &text[1..]),
        _ => (1, text),
    };
    let mut parts = digits.split(':');
    let hours: i32 = parts.next()?.parse().ok()?;
    let minutes: i32 = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    let seconds: i32 = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    (hours <= 167 && minutes < 60 && seconds < 60 && parts.next().is_none()).then_some(sign * (hours * 3600 + minutes * 60 + seconds))
}

fn take_change(text: &str) -> Option<Change> {
    let (day, time) = text.split_once('/').unwrap_or((text, "2"));
    let mut time = time;
    let time = take_offset(&mut time)?;
    let day = if let Some(month) = day.strip_prefix('M') {
        let mut parts = month.split('.').map(|p| p.parse::<u32>().ok());
        let (m, w, d) = (parts.next()??, parts.next()??, parts.next()??);
        if !(1..=12).contains(&m) || !(1..=5).contains(&w) || d > 6 || parts.next().is_some() {
            return None;
        }
        Day::Month(m, w, d)
    } else if let Some(julian) = day.strip_prefix('J') {
        Day::Julian(julian.parse().ok().filter(|n| (1..=365).contains(n))?)
    } else {
        Day::Zero(day.parse().ok().filter(|n| *n <= 365)?)
    };
    Some(Change { day, time })
}

/// A cursor over the bytes of a zone file; every read is checked.
struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.bytes.split_at_checked(len)?;
        self.bytes = tail;
        Some(head)
    }

    fn u32(&mut self) -> Option<usize> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?) as usize)
    }
}

/// The six counts of a TZif header, after checking that it is one.
fn header(reader: &mut Reader<'_>) -> Option<(u8, [usize; 6])> {
    if reader.take(4)? != b"TZif" {
        return None;
    }
    let version = reader.take(1)?[0];
    reader.take(15)?;
    let mut counts = [0usize; 6];
    for count in &mut counts {
        *count = reader.u32()?;
    }
    Some((version, counts))
}

impl Zone {
    /// Coordinated Universal Time: needs no file.
    pub fn utc() -> Zone {
        Zone { transitions: Vec::new(), initial: 0, rule: None }
    }

    /// Read a zone from the bytes of a TZif file.
    pub fn parse(bytes: &[u8]) -> Option<Zone> {
        let mut reader = Reader { bytes };
        let (version, [isut, isstd, leap, times, types, chars]) = header(&mut reader)?;
        let mut width = 4;
        let (mut times, mut types, mut isut, mut isstd, mut leap, mut chars) = (times, types, isut, isstd, leap, chars);
        if version >= b'2' {
            // The first block is for readers from before 64-bit times: skip it.
            reader.take(times * 5 + types * 6 + chars + leap * 8 + isstd + isut)?;
            let (_, [isut2, isstd2, leap2, times2, types2, chars2]) = header(&mut reader)?;
            (times, types, isut, isstd, leap, chars, width) = (times2, types2, isut2, isstd2, leap2, chars2, 8);
        }
        // A file is a few kilobytes; one that claims more is not a zone file.
        if times > 100_000 || types == 0 || types > 256 {
            return None;
        }
        let moments = reader.take(times * width)?;
        let indexes = reader.take(times)?;
        let infos = reader.take(types * 6)?;
        reader.take(chars + leap * (width + 4) + isstd + isut)?;
        let offset = |index: usize| -> Option<i32> { Some(i32::from_be_bytes(infos.get(index * 6..index * 6 + 4)?.try_into().ok()?)) };
        let mut transitions = Vec::with_capacity(times);
        for (i, index) in indexes.iter().enumerate() {
            let raw = &moments[i * width..(i + 1) * width];
            let moment = if width == 8 { i64::from_be_bytes(raw.try_into().ok()?) } else { i32::from_be_bytes(raw.try_into().ok()?) as i64 };
            transitions.push((moment, offset(*index as usize)?));
        }
        if !transitions.is_sorted_by_key(|(moment, _)| *moment) {
            return None;
        }
        // After the data of a version 2 file: a line with the rule that holds from then on.
        let rule = (version >= b'2')
            .then(|| {
                let footer = reader.bytes.strip_prefix(b"\n")?;
                let end = footer.iter().position(|b| *b == b'\n')?;
                Rule::parse(std::str::from_utf8(&footer[..end]).ok()?)
            })
            .flatten();
        Some(Zone { transitions, initial: offset(0)?, rule })
    }

    /// Load a zone by its name in the time zone database ("Europe/Brussels").
    pub fn load(name: &str) -> Result<Zone, String> {
        if name == "UTC" || name.is_empty() {
            return Ok(Zone::utc());
        }
        if !is_name(name) {
            return Err(format!("\"{}\" is not the name of a time zone", name.chars().take(60).collect::<String>()));
        }
        let dirs =
            std::env::var_os("TZDIR").map(PathBuf::from).into_iter().chain(["/usr/share/zoneinfo", "/usr/lib/zoneinfo", "/etc/zoneinfo"].map(PathBuf::from));
        for dir in dirs {
            // Zone files are small; whatever else has that name is not read whole.
            let Ok(file) = std::fs::File::open(dir.join(name)) else { continue };
            let mut bytes = Vec::new();
            if std::io::Read::read_to_end(&mut std::io::Read::take(file, 1 << 20), &mut bytes).is_ok()
                && let Some(zone) = Zone::parse(&bytes)
            {
                return Ok(zone);
            }
        }
        Err(format!("this server does not know the time zone \"{name}\" (it has no time zone data for it); use UTC"))
    }

    /// Seconds east of UTC at a moment (seconds since the epoch).
    pub fn offset_at(&self, moment: i64) -> i32 {
        match (self.transitions.last(), &self.rule) {
            (Some((last, _)), Some(rule)) if moment >= *last => rule.offset_at(moment),
            (None, Some(rule)) => rule.offset_at(moment),
            _ => match self.transitions.partition_point(|(at, _)| *at <= moment) {
                0 => self.initial,
                index => self.transitions[index - 1].1,
            },
        }
    }

    /// The moment at which the clocks of this zone read `local` (a time of
    /// day, written as if it were UTC). A time the clocks show twice — the
    /// hour repeated when they go back — is the first of the two; a time
    /// they skip is taken as the same time on the clock before the change,
    /// which lands as much later as was skipped.
    pub fn to_moment(&self, local: i64) -> i64 {
        let before = self.offset_at(local - DAY) as i64;
        let after = self.offset_at(local + DAY) as i64;
        let fits = |offset: i64| self.offset_at(local - offset) as i64 == offset;
        match (fits(before), fits(after)) {
            (true, true) => (local - before).min(local - after),
            (true, false) => local - before,
            (false, true) => local - after,
            (false, false) => local - before,
        }
    }
}

/// Whether text can be the name of a zone: parts of letters, digits, `_`,
/// `+` and `-`, separated by `/`. Nothing that leads out of a directory.
pub fn is_name(name: &str) -> bool {
    name.len() <= 64
        && name.split('/').all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
                && part.bytes().any(|b| b.is_ascii_alphabetic())
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Seconds since the epoch of a UTC date and time.
    pub(crate) fn utc(year: i64, month: u32, day: u32, hour: i64, minute: i64) -> i64 {
        days_from_civil(year, month, day) * DAY + hour * 3600 + minute * 60
    }

    /// Central European Time as a zone file would describe it today: no
    /// history, only the rule.
    pub(crate) fn brussels() -> Zone {
        Zone { transitions: Vec::new(), initial: 3600, rule: Rule::parse("CET-1CEST,M3.5.0,M10.5.0/3") }
    }

    #[test]
    fn dates_and_day_counts_agree() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(weekday(0), 4, "a Thursday");
        assert_eq!(days_from_civil(2026, 12, 1), 20_788);
        assert_eq!(weekday(days_from_civil(2026, 12, 1)), 2, "a Tuesday");
        for days in [-800_000, -1, 0, 59, 60, 11_016, 19_782, 20_788, 60_000, 2_000_000] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
        assert_eq!((days_in_month(2024, 2), days_in_month(2100, 2), days_in_month(2026, 11)), (29, 28, 30));
    }

    #[test]
    fn a_rule_says_when_the_clocks_change() {
        let zone = brussels();
        // 2026: summer time from 29 March 01:00 UTC to 25 October 01:00 UTC.
        assert_eq!(zone.offset_at(utc(2026, 3, 29, 0, 59)), 3600);
        assert_eq!(zone.offset_at(utc(2026, 3, 29, 1, 0)), 7200);
        assert_eq!(zone.offset_at(utc(2026, 10, 25, 0, 59)), 7200);
        assert_eq!(zone.offset_at(utc(2026, 10, 25, 1, 0)), 3600);
        assert_eq!(zone.offset_at(utc(2026, 12, 1, 12, 0)), 3600);

        // The southern half of the world has its summer over New Year.
        let sydney = Zone { transitions: Vec::new(), initial: 36_000, rule: Rule::parse("AEST-10AEDT,M10.1.0,M4.1.0/3") };
        assert_eq!(sydney.offset_at(utc(2026, 1, 15, 0, 0)), 39_600);
        assert_eq!(sydney.offset_at(utc(2026, 7, 15, 0, 0)), 36_000);
        assert_eq!(sydney.offset_at(utc(2026, 12, 31, 23, 0)), 39_600);

        // Other ways a rule is written.
        let new_york = Rule::parse("EST5EDT,M3.2.0,M11.1.0").unwrap();
        assert_eq!((new_york.offset_at(utc(2026, 7, 1, 0, 0)), new_york.offset_at(utc(2026, 1, 1, 12, 0))), (-4 * 3600, -5 * 3600));
        assert_eq!(Rule::parse("<+0330>-3:30").unwrap().offset_at(0), 12_600);
        assert_eq!(Rule::parse("UTC0").unwrap().offset_at(0), 0);
        let julian = Rule::parse("XXX3YYY2,J60/0,300/0").unwrap();
        assert_eq!(julian.dst.unwrap().1.local(2024), utc(2024, 3, 1, 0, 0), "day 60 is 1 March, leap year or not");
        assert_eq!(julian.dst.unwrap().2.local(2023), utc(2023, 10, 28, 0, 0));
        for bad in ["", "X", "CET", "CET-1CEST", "CET-1CEST,M13.1.0,M10.5.0", "CET-99:99", "CET-1CEST,M3.5.0", "../etc/passwd"] {
            assert_eq!(Rule::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_time_on_the_clock_is_one_moment() {
        let zone = brussels();
        assert_eq!(zone.to_moment(utc(2026, 12, 1, 9, 0)), utc(2026, 12, 1, 8, 0));
        assert_eq!(zone.to_moment(utc(2026, 7, 1, 9, 0)), utc(2026, 7, 1, 7, 0));
        // 02:30 on the night the clocks go forward does not exist: it runs an hour late on the clock.
        assert_eq!(zone.to_moment(utc(2026, 3, 29, 2, 30)), utc(2026, 3, 29, 1, 30));
        assert_eq!(zone.offset_at(utc(2026, 3, 29, 1, 30)), 7200, "which reads 03:30");
        // 02:30 on the night they go back happens twice: the first one counts.
        assert_eq!(zone.to_moment(utc(2026, 10, 25, 2, 30)), utc(2026, 10, 25, 0, 30));
        assert_eq!(Zone::utc().to_moment(1234), 1234);
    }

    #[test]
    fn zone_files_are_read() {
        // A version 2 file, written out by hand: one transition, two kinds
        // of local time, and the rule for afterwards.
        let block = |width: usize| {
            let mut data = Vec::new();
            let moment: i64 = 1_000_000;
            data.extend(if width == 8 { moment.to_be_bytes().to_vec() } else { (moment as i32).to_be_bytes().to_vec() });
            data.push(1);
            data.extend([3600i32.to_be_bytes().as_slice(), &[0, 0], 7200i32.to_be_bytes().as_slice(), &[1, 4]].concat());
            data.extend(b"CET\0CEST\0");
            data
        };
        let head = |version: u8| {
            let mut data = b"TZif".to_vec();
            data.push(version);
            data.extend([0u8; 15]);
            for count in [0u32, 0, 0, 1, 2, 9] {
                data.extend(count.to_be_bytes());
            }
            data
        };
        let mut file = [head(b'2'), block(4), head(b'2'), block(8)].concat();
        file.extend(b"\nCET-1CEST,M3.5.0,M10.5.0/3\n");
        let zone = Zone::parse(&file).unwrap();
        assert_eq!(zone.offset_at(999_999), 3600, "before the first transition");
        assert_eq!(zone.offset_at(utc(2026, 7, 1, 0, 0)), 7200, "after the last one the rule holds");
        assert_eq!(zone.rule, brussels().rule);
        // The old format has no rule: the last offset stays.
        let old = Zone::parse(&[head(0), block(4)].concat()).unwrap();
        assert_eq!((old.offset_at(0), old.offset_at(utc(2026, 1, 1, 0, 0))), (3600, 7200));
        // Anything else is refused, however it is cut off.
        assert_eq!(Zone::parse(b"not a zone file"), None);
        for len in 0..file.len() - 30 {
            assert_eq!(Zone::parse(&file[..len]), None, "cut at {len}");
        }
    }

    #[test]
    fn a_zone_name_cannot_be_a_path_out() {
        for good in ["Europe/Brussels", "America/Argentina/Buenos_Aires", "Etc/GMT+5", "UTC", "CET"] {
            assert!(is_name(good), "{good}");
        }
        for bad in ["", "../../etc/passwd", "/etc/passwd", "Europe/../../x", "Europe//Brussels", "Europe/Brussels\0", "a b", ".", "..", "123"] {
            assert!(!is_name(bad), "{bad:?}");
            if !bad.is_empty() {
                assert!(Zone::load(bad).is_err(), "{bad:?}");
            }
        }
        assert_eq!(Zone::load("UTC").unwrap(), Zone::utc());
        // The system's own files, where there are any.
        if let Ok(zone) = Zone::load("Europe/Brussels") {
            assert_eq!(zone.offset_at(utc(2026, 7, 1, 12, 0)), 7200);
            assert_eq!(zone.offset_at(utc(2026, 12, 1, 12, 0)), 3600);
            assert_eq!(zone.offset_at(utc(1995, 7, 1, 12, 0)), 7200, "history comes from the file");
        }
    }
}
