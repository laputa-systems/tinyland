//! How far local time is from UTC, by a time zone file (RFC 9636).
//!
//! The C library could tell, but musl reads the file only once, so a changed zone would not show until the next session.

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

/// The seconds that local time is ahead of UTC at `now`, or nothing if this is no time zone file.
pub fn offset(file: &[u8], now: i64) -> Option<i64> {
    let (first, rest) = Block::read(file, 4)?;
    if file[4] == 0 {
        return first.offset(now).or_else(|| first.last_offset());
    }
    // The first block is for old readers and often empty.
    let (block, rest) = Block::read(rest, 8)?;
    let rule = rest.strip_prefix(b"\n")?.split(|byte| *byte == b'\n').next()?;
    // What comes after the last change stands only in the rule.
    block.offset(now).or_else(|| if rule.is_empty() { block.last_offset() } else { Rule::read(rule)?.offset(now) })
}

/// The changes that a file lists, in order.
struct Block<'a> {
    times: Vec<i64>,
    /// For each time, the number of the type that starts then.
    starts: &'a [u8],
    /// Six bytes for each type. The first four are its offset.
    types: &'a [u8],
}

impl<'a> Block<'a> {
    /// Reads a header and what it announces. Returns what follows, too.
    fn read(file: &'a [u8], time_size: usize) -> Option<(Self, &'a [u8])> {
        let (header, rest) = file.split_at_checked(44)?;
        if !header.starts_with(b"TZif") {
            return None;
        }
        let count = |index: usize| header[20 + 4 * index..].first_chunk().map(|bytes| u32::from_be_bytes(*bytes) as usize);
        let [utc_marks, standard_marks, leaps, times, kinds, names] = [count(0)?, count(1)?, count(2)?, count(3)?, count(4)?, count(5)?];
        let (listed, rest) = rest.split_at_checked(times.checked_mul(time_size)?)?;
        let (starts, rest) = rest.split_at_checked(times)?;
        let (types, rest) = rest.split_at_checked(kinds.checked_mul(6)?)?;
        let unused = names.checked_add(leaps.checked_mul(time_size + 4)?)?.checked_add(standard_marks)?.checked_add(utc_marks)?;
        let times = listed.chunks_exact(time_size).map(|time| match time {
            [a, b, c, d] => i32::from_be_bytes([*a, *b, *c, *d]).into(),
            _ => i64::from_be_bytes(time.try_into().unwrap()),
        });
        Some((Block { times: times.collect(), starts, types }, rest.get(unused..)?))
    }

    fn of_type(&self, number: u8) -> Option<i64> {
        Some(i32::from_be_bytes(*self.types.get(6 * usize::from(number)..)?.first_chunk()?).into())
    }

    /// The offset at a time before the last change.
    fn offset(&self, now: i64) -> Option<i64> {
        match self.times.partition_point(|time| *time <= now) {
            after if after == self.times.len() => None,
            0 => self.of_type(0),
            after => self.of_type(self.starts[after - 1]),
        }
    }

    fn last_offset(&self) -> Option<i64> {
        self.of_type(self.starts.last().copied().unwrap_or(0))
    }
}

/// A rule such as `CET-1CEST,M3.5.0,M10.5.0/3`, which holds for every year.
struct Rule {
    standard: i64,
    /// The offset in summer, and when it starts and ends.
    summer: Option<(i64, Change, Change)>,
}

/// A day of the year and the seconds from its start.
type Change = (Date, i64);

enum Date {
    /// From 1 to 365: February 29 is not counted.
    Day(i64),
    /// From 0, with February 29.
    DayOfAny(i64),
    /// The month, which one of the weekdays in it (5 is the last), and the weekday from Sunday.
    Weekday(i64, i64, i64),
}

impl Rule {
    fn read(text: &[u8]) -> Option<Self> {
        let mut text = Text(text);
        text.name()?;
        let standard = -text.time()?;
        if text.0.is_empty() {
            return Some(Rule { standard, summer: None });
        }
        text.name()?;
        let summer = if text.0.starts_with(b",") { standard + HOUR } else { -text.time()? };
        let summer = Some((summer, text.change()?, text.change()?));
        text.0.is_empty().then_some(Rule { standard, summer })
    }

    fn offset(&self, now: i64) -> Option<i64> {
        let Some((summer, start, end)) = &self.summer else { return Some(self.standard) };
        // The estimate may be a year off, and a change may be some days before or after its year.
        let year = 1970 + now.div_euclid(DAY) * 400 / DAYS_IN_400_YEARS;
        let changes = (year - 2..=year + 2).flat_map(|year| {
            // Each change is in the time that was used before it.
            [(in_year(start, year) - self.standard, *summer), (in_year(end, year) - summer, self.standard)]
        });
        // If one summer ends when the next one starts, it is always summer.
        changes.filter(|(time, _)| *time <= now).max_by_key(|(time, offset)| (*time, offset == summer)).map(|(_, offset)| offset)
    }
}

const DAYS_IN_400_YEARS: i64 = 146_097;

fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// The seconds from 1970 to a change, without an offset from UTC.
fn in_year((date, time): &Change, year: i64) -> i64 {
    let before = year - 1;
    let new_year = before * 365 + before.div_euclid(4) - before.div_euclid(100) + before.div_euclid(400) - 719_162;
    let february = 28 + i64::from(is_leap(year));
    let day = match *date {
        Date::Day(day) => day - 1 + i64::from(is_leap(year) && day > 59),
        Date::DayOfAny(day) => day,
        Date::Weekday(month, which, weekday) => {
            let lengths = [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
            let first = lengths[..month as usize - 1].iter().sum::<i64>();
            // January 1, 1970 was a Thursday.
            let first_weekday = (new_year + first + 4).rem_euclid(7);
            let mut day = (weekday - first_weekday).rem_euclid(7) + 7 * (which - 1);
            if day >= lengths[month as usize - 1] {
                day -= 7;
            }
            first + day
        }
    };
    (new_year + day) * DAY + time
}

/// What is left of a rule to read.
struct Text<'a>(&'a [u8]);

impl Text<'_> {
    fn take(&mut self, byte: u8) -> bool {
        let found = self.0.first() == Some(&byte);
        self.0 = &self.0[usize::from(found)..];
        found
    }

    fn name(&mut self) -> Option<()> {
        let length = if self.take(b'<') { self.0.iter().position(|byte| *byte == b'>')? + 1 } else { self.0.iter().take_while(|byte| byte.is_ascii_alphabetic()).count() };
        self.0 = &self.0[length..];
        (length >= 3).then_some(())
    }

    fn number(&mut self, least: i64, most: i64) -> Option<i64> {
        let digits = self.0.iter().take(3).take_while(|byte| byte.is_ascii_digit()).count();
        let number = std::str::from_utf8(&self.0[..digits]).ok()?.parse().ok()?;
        self.0 = &self.0[digits..];
        (least..=most).contains(&number).then_some(number)
    }

    /// Hours, and minutes and seconds if there are any, as seconds.
    fn time(&mut self) -> Option<i64> {
        let sign = if self.take(b'-') { -1 } else { 1 };
        if sign == 1 {
            self.take(b'+');
        }
        let mut seconds = self.number(0, 167)? * HOUR;
        for unit in [60, 1] {
            if self.take(b':') {
                seconds += self.number(0, 59)? * unit;
            }
        }
        Some(sign * seconds)
    }

    fn change(&mut self) -> Option<Change> {
        if !self.take(b',') {
            return None;
        }
        let date = if self.take(b'J') {
            Date::Day(self.number(1, 365)?)
        } else if self.take(b'M') {
            let month = self.number(1, 12)?;
            let which = self.take(b'.').then(|| self.number(1, 5))??;
            Date::Weekday(month, which, self.take(b'.').then(|| self.number(0, 6))??)
        } else {
            Date::DayOfAny(self.number(0, 365)?)
        };
        Some((date, if self.take(b'/') { self.time()? } else { 2 * HOUR }))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A file as `zic -b slim` writes it, with changes at these times to these offsets, and a first type at -1 second.
    pub fn slim(changes: &[(i64, i32)], rule: &str) -> Vec<u8> {
        let header = |types: u32, times: u32| [&b"TZif2"[..], &[0; 15], &[[0; 4], [0; 4], [0; 4], times.to_be_bytes(), types.to_be_bytes(), 4u32.to_be_bytes()].concat()].concat();
        let kinds = |offsets: &[i32]| offsets.iter().flat_map(|offset| [&offset.to_be_bytes()[..], &[0, 0]].concat()).collect::<Vec<u8>>();
        let offsets: Vec<i32> = std::iter::once(-1).chain(changes.iter().map(|(_, offset)| *offset)).collect();
        [
            header(1, 0), kinds(&[0]), b"LMT\0".to_vec(),
            header(offsets.len() as u32, changes.len() as u32),
            changes.iter().flat_map(|(time, _)| time.to_be_bytes()).collect(),
            (1..=changes.len() as u8).collect(), kinds(&offsets), b"LMT\0".to_vec(),
            format!("\n{rule}\n").into_bytes(),
        ].concat()
    }

    fn by_rule(rule: &str, now: i64) -> Option<i64> {
        offset(&slim(&[], rule), now)
    }

    #[test]
    fn the_list_counts_until_its_last_change_and_then_the_rule() {
        let file = slim(&[(100, 3600), (200, 7200)], "XYZ-3");
        assert_eq!([99, 100, 199, 200, 201].map(|now| offset(&file, now)), [Some(-1), Some(3600), Some(3600), Some(10800), Some(10800)]);
        let file = slim(&[(100, 3600), (200, 7200)], "");
        assert_eq!([99, 199, 200].map(|now| offset(&file, now)), [Some(-1), Some(3600), Some(7200)]);
        assert_eq!(offset(&slim(&[], ""), 0), Some(-1));
    }

    #[test]
    fn an_old_file_has_only_short_times_and_no_rule() {
        let mut file = [&b"TZif"[..], &[0; 16], &[[0; 4], [0; 4], [0; 4], 1u32.to_be_bytes(), 2u32.to_be_bytes(), 4u32.to_be_bytes()].concat()].concat();
        file.extend(100i32.to_be_bytes());
        file.push(1);
        for offset in [60i32, -60] { file.extend(offset.to_be_bytes()); file.extend([0, 0]); }
        assert_eq!(offset(&file, 0), None, "the names are missing");
        file.extend(b"ABC\0");
        assert_eq!([99, 100].map(|now| offset(&file, now)), [Some(60), Some(-60)]);
        file[31] = 1;
        assert_eq!(offset(&file, 0), None, "the leap second is missing");
        file.extend([0; 8]);
        assert_eq!(offset(&file, 0), Some(60));
    }

    /// The times are those of GNU date.
    #[test]
    fn summer_time_starts_and_ends_on_the_second() {
        for (rule, start, end, winter, summer) in [
            ("CET-1CEST,M3.5.0,M10.5.0/3", 1_806_195_600, 1_824_944_400, 1, 2),
            ("EST5EDT,M3.2.0,M11.1.0", 1_805_007_600, 1_825_567_200, -5, -4),
            ("AEST-10AEDT,M10.1.0,M4.1.0/3", 1_822_492_800, 1_838_217_600, 10, 11),
            ("IST-1GMT0,M10.5.0,M3.5.0/1", 1_824_944_400, 1_837_645_200, 1, 0),
        ] {
            let at = |now| by_rule(rule, now).unwrap();
            assert_eq!([at(start - 1), at(start), at(end - 1), at(end)], [winter, summer, summer, winter].map(|hours| hours * HOUR), "{rule}");
        }
        // There is no fifth Sunday in October 2026.
        assert_eq!([1_792_889_999, 1_792_890_000].map(|now| by_rule("CET-1CEST,M3.5.0,M10.5.0/3", now)), [Some(2 * HOUR), Some(HOUR)]);
        // The last day of February 2032 is a Sunday.
        assert_eq!([1_962_860_399, 1_962_860_400].map(|now| by_rule("EST5EDT,M3.2.0,M11.1.0", now)), [Some(-5 * HOUR), Some(-4 * HOUR)]);
        assert_eq!(by_rule("EST+5", 0), Some(-5 * HOUR));
        let half = by_rule("<+1030>-10:30<+11>-11,M10.1.0,M4.1.0", 1_798_345_000);
        assert_eq!(half, Some(11 * HOUR));
    }

    #[test]
    fn days_are_counted_with_and_without_the_leap_day() {
        let noon = |year: i64, day: i64| in_year(&(Date::DayOfAny(day), 12 * HOUR), year);
        // March 1 is day 60 of both kinds of year with J, and moves without it.
        for (year, first_of_march) in [(2027, 59), (2028, 60), (2100, 59), (2000, 60)] {
            assert_eq!(in_year(&(Date::Day(60), 12 * HOUR), year), noon(year, first_of_march), "{year}");
            assert_eq!(in_year(&(Date::Day(59), 12 * HOUR), year), noon(year, 58), "{year}");
        }
        assert_eq!(noon(1970, 0), 12 * HOUR);
        assert_eq!(noon(2027, 0), 1_798_804_800);
    }

    #[test]
    fn a_summer_that_never_ends_is_one() {
        // From RFC 9636: permanent summer time, as a rule.
        for now in [1_798_345_000, 1_798_761_599, 1_798_761_600, 1_798_779_600, 1_798_776_000, 1_810_000_000] {
            assert_eq!(by_rule("EST5EDT,0/0,J365/25", now), Some(-4 * HOUR), "{now}");
        }
    }

    #[test]
    fn what_is_no_zone_file_gives_none_and_never_a_panic() {
        for rule in ["X", "CET", "CET-1CEST", "CET-1CEST,M3.5.0", "CET-1CEST,M13.5.0,M10.5.0", "CET-1CEST,M3.0.0,M10.5.0", "CET-1CEST,M3.5.7,M10.5.0", "CET-1CEST,M3,M4", "CET-1CEST,J0,J5", "CET-1CEST,M3.5.0,M10.5.0,", "CET-200", "CET-1:60", "<+01", "CET-1CEST,366,5"] {
            assert_eq!(by_rule(rule, 0), None, "{rule}");
        }
        let whole = slim(&[(100, 3600), (200, 7200)], "CET-1CEST,M3.5.0,M10.5.0/3");
        for length in 0..whole.len() - 1 {
            assert_eq!(offset(&whole[..length], 150).is_some(), length > whole.len() - 28, "{length}");
        }
        for at in 0..whole.len() {
            for byte in [0, 1, 0x7f, 0xff] {
                let mut broken = whole.clone();
                broken[at] = byte;
                for now in [-1 << 50, -1, 150, 1_798_345_000, 1 << 50] { offset(&broken, now); }
            }
        }
    }
}
