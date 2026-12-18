//! The date line of a quoted mail header, as mail clients write it.
//!
//! A forward copies the original message's date into its header in the
//! forwarding client's own words: Gmail's "Nov 24, 2026, 2:40 PM", Outlook's
//! "Tuesday, November 17, 2026 3:12 PM", Apple Mail's "17 November 2026 at
//! 16:05:12 CET", or RFC 5322's "Tue, 17 Nov 2026 16:05:12 +0100".
//! [`parse_header_date`] reads the English forms of those into one
//! [`HeaderDate`] so the reader can show it like every other date. Anything
//! it can't read with certainty, such as a numeric "11/12/2026", a date with
//! no time, another language or an unknown zone, returns `None` and the
//! reader keeps the text.

/// A wall-clock time read from a header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderDate {
    /// The wall-clock time as written, in seconds since the epoch as if it
    /// were UTC.
    pub wall: i64,
    /// Seconds east of UTC, when the header names its zone. Without one,
    /// the time is in the writer's zone, which the header doesn't say.
    pub offset: Option<i64>,
}

impl HeaderDate {
    /// Seconds since the epoch. A time without a zone is read in the
    /// reader's zone: `local_offset` gives its offset at an instant. The
    /// offset is taken again at the first guess, so a time just after a
    /// daylight-saving change uses the offset in force then.
    pub fn unix(self, local_offset: impl Fn(i64) -> i64) -> i64 {
        match self.offset {
            Some(offset) => self.wall - offset,
            None => self.wall - local_offset(self.wall - local_offset(self.wall)),
        }
    }
}

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

const WEEKDAYS: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

/// Zone names that mean one offset in mail. Ambiguous ones, such as CST
/// (US Central or China), IST and BST, leave the date as written.
const ZONES: [(&str, i64); 12] = [
    ("UT", 0),
    ("UTC", 0),
    ("GMT", 0),
    ("Z", 0),
    ("CET", 60),
    ("CEST", 120),
    ("EST", -300),
    ("EDT", -240),
    ("MST", -420),
    ("MDT", -360),
    ("PST", -480),
    ("PDT", -420),
];

/// A full English name or its three-letter form ("Nov", "Nov.", "Sept").
fn named(word: &str, names: &[&str]) -> Option<usize> {
    let word = word.trim_end_matches('.').to_ascii_lowercase();
    if word.len() < 3 {
        return None;
    }
    names
        .iter()
        .position(|name| *name == word || (name.starts_with(&word) && word.len() <= 4))
}

/// "2:40", "16:05:12", "2:40PM".
fn clock(word: &str) -> Option<(i64, i64, i64, Option<bool>)> {
    let lower = word.to_ascii_lowercase();
    let (digits, pm) = match lower
        .strip_suffix("am")
        .or_else(|| lower.strip_suffix("a.m."))
    {
        Some(rest) => (rest.to_owned(), Some(false)),
        None => match lower
            .strip_suffix("pm")
            .or_else(|| lower.strip_suffix("p.m."))
        {
            Some(rest) => (rest.to_owned(), Some(true)),
            None => (lower, None),
        },
    };
    let mut parts = digits.split(':');
    let mut field = |max: i64| -> Option<Option<i64>> {
        let Some(part) = parts.next() else {
            return Some(None);
        };
        if part.is_empty() || part.len() > 2 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let value: i64 = part.parse().ok()?;
        (value <= max).then_some(Some(value))
    };
    let hour = field(23)??;
    let minute = field(59)??;
    let second = field(60)?.unwrap_or(0).min(59);
    parts.next().is_none().then_some((hour, minute, second, pm))
}

/// "+0100", "-0500", "+01:00", and Apple Mail's "GMT+8" or "GMT-05:30"
/// for a zone without a name.
fn numeric_zone(word: &str) -> Option<i64> {
    let (word, short) = match word
        .strip_prefix("GMT")
        .or_else(|| word.strip_prefix("UTC"))
    {
        Some(rest) => (rest, true),
        None => (word, false),
    };
    let sign = match word.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let rest = &word[1..];
    if !rest.is_ascii() {
        return None;
    }
    let (hours, minutes) = match rest.split_once(':') {
        Some((hours, minutes)) => (hours, minutes),
        None if short && rest.len() <= 2 => (rest, "00"),
        None if rest.len() == 4 => rest.split_at(2),
        None => return None,
    };
    let digits =
        |part: &str| (1..=2).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit());
    if !digits(hours) || minutes.len() != 2 || !digits(minutes) || (!short && hours.len() != 2) {
        return None;
    }
    let hours: i64 = hours.parse().ok()?;
    let minutes: i64 = minutes.parse().ok()?;
    (hours <= 14 && minutes < 60).then_some(sign * (hours * 60 + minutes))
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 for a proleptic Gregorian date.
fn civil_day(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Read a header's date. Every word must be part of the date: a weekday, a
/// month name, a day, a four-digit year, a clock time with an optional
/// AM/PM, an optional zone, and the joining "at" and commas.
pub fn parse_header_date(text: &str) -> Option<HeaderDate> {
    let mut month = None;
    let mut day = None;
    let mut year = None;
    let mut time = None;
    let mut meridiem: Option<bool> = None;
    let mut offset = None;
    let mut weekday = false;
    let words = text
        .split(|ch: char| ch.is_whitespace() || ch == ',')
        .filter(|word| !word.is_empty());
    for word in words {
        // "(CET)" after a numeric zone repeats it.
        if word.starts_with('(') && word.ends_with(')') && offset.is_some() {
            continue;
        }
        if word.eq_ignore_ascii_case("at") {
            continue;
        }
        if let Some(value) = clock(word)
            && time.is_none()
        {
            time = Some((value.0, value.1, value.2));
            meridiem = value.3;
            continue;
        }
        let lower = word.to_ascii_lowercase();
        if time.is_some()
            && meridiem.is_none()
            && matches!(lower.as_str(), "am" | "a.m." | "pm" | "p.m.")
        {
            meridiem = Some(lower.starts_with('p'));
            continue;
        }
        if word.bytes().all(|b| b.is_ascii_digit()) {
            match word.len() {
                1 | 2 if day.is_none() => day = word.parse::<i64>().ok(),
                4 if year.is_none() => year = word.parse::<i64>().ok(),
                _ => return None,
            }
            continue;
        }
        // Apple Mail and some European clients write the day as "17.".
        if let Some(number) = word.strip_suffix('.')
            && (1..=2).contains(&number.len())
            && number.bytes().all(|b| b.is_ascii_digit())
            && day.is_none()
        {
            day = number.parse::<i64>().ok();
            continue;
        }
        if let Some(index) = named(word, &MONTHS)
            && month.is_none()
        {
            month = Some(index as i64 + 1);
            continue;
        }
        if named(word, &WEEKDAYS).is_some() && !weekday && time.is_none() {
            weekday = true;
            continue;
        }
        if time.is_some() && offset.is_none() {
            if let Some(minutes) = numeric_zone(word) {
                offset = Some(minutes * 60);
                continue;
            }
            if let Some((_, minutes)) = ZONES.iter().find(|(name, _)| word == *name) {
                offset = Some(minutes * 60);
                continue;
            }
        }
        return None;
    }
    let (month, day, year) = (month?, day?, year?);
    let (mut hour, minute, second) = time?;
    match meridiem {
        Some(pm) if (1..=12).contains(&hour) => hour = hour % 12 + if pm { 12 } else { 0 },
        Some(_) => return None,
        None => {}
    }
    if !(1..=days_in_month(year, month)).contains(&day) {
        return None;
    }
    Some(HeaderDate {
        wall: civil_day(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second,
        offset,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> i64 {
        civil_day(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second
    }

    fn floating(wall: i64) -> Option<HeaderDate> {
        Some(HeaderDate { wall, offset: None })
    }

    fn zoned(wall: i64, minutes: i64) -> Option<HeaderDate> {
        Some(HeaderDate {
            wall,
            offset: Some(minutes * 60),
        })
    }

    #[test]
    fn gmail_dates() {
        let lunch = at(2026, 11, 24, 14, 40, 0);
        assert_eq!(parse_header_date("Nov 24, 2026, 2:40 PM"), floating(lunch));
        assert_eq!(
            parse_header_date("Tue, Nov 24, 2026 at 2:40 PM"),
            floating(lunch)
        );
        // Newer Gmail puts a narrow no-break space before the meridiem.
        assert_eq!(
            parse_header_date("Tue, Nov 24, 2026 at 2:40\u{202f}PM"),
            floating(lunch)
        );
        assert_eq!(
            parse_header_date("Mon, Nov 30, 2026, 10:16 AM"),
            floating(at(2026, 11, 30, 10, 16, 0))
        );
        assert_eq!(
            parse_header_date("Dec 1, 2026, 12:05 AM"),
            floating(at(2026, 12, 1, 0, 5, 0))
        );
        assert_eq!(
            parse_header_date("Dec 1, 2026, 12:05 PM"),
            floating(at(2026, 12, 1, 12, 5, 0))
        );
    }

    #[test]
    fn outlook_dates() {
        assert_eq!(
            parse_header_date("Tuesday, November 17, 2026 3:12 PM"),
            floating(at(2026, 11, 17, 15, 12, 0))
        );
        assert_eq!(
            parse_header_date("Tuesday, November 17, 2026 at 3:12 PM"),
            floating(at(2026, 11, 17, 15, 12, 0))
        );
        assert_eq!(
            parse_header_date("Friday, December 4, 2026 9:30 AM UTC"),
            zoned(at(2026, 12, 4, 9, 30, 0), 0)
        );
        // Outlook in a European locale.
        assert_eq!(
            parse_header_date("Tuesday, 17 November 2026 15:12"),
            floating(at(2026, 11, 17, 15, 12, 0))
        );
    }

    #[test]
    fn apple_mail_dates() {
        assert_eq!(
            parse_header_date("17 November 2026 at 16:05:12 CET"),
            zoned(at(2026, 11, 17, 16, 5, 12), 60)
        );
        assert_eq!(
            parse_header_date("November 17, 2026 at 4:05:12 PM PST"),
            zoned(at(2026, 11, 17, 16, 5, 12), -480)
        );
        assert_eq!(
            parse_header_date("17. November 2026 at 16:05:12 CEST"),
            zoned(at(2026, 11, 17, 16, 5, 12), 120)
        );
        // A zone without a name: China, India.
        assert_eq!(
            parse_header_date("17 November 2026 at 16:05:12 GMT+8"),
            zoned(at(2026, 11, 17, 16, 5, 12), 480)
        );
        assert_eq!(
            parse_header_date("17 November 2026 at 16:05:12 GMT+05:30"),
            zoned(at(2026, 11, 17, 16, 5, 12), 330)
        );
    }

    #[test]
    fn rfc_5322_dates() {
        assert_eq!(
            parse_header_date("Tue, 17 Nov 2026 16:05:12 +0100"),
            zoned(at(2026, 11, 17, 16, 5, 12), 60)
        );
        assert_eq!(
            parse_header_date("Tue, 17 Nov 2026 16:05:12 -0530 (IST)"),
            zoned(at(2026, 11, 17, 16, 5, 12), -330)
        );
        assert_eq!(
            parse_header_date("17 Nov 2026 16:05 GMT"),
            zoned(at(2026, 11, 17, 16, 5, 0), 0)
        );
        // Fell's own quote line.
        assert_eq!(
            parse_header_date("Wed, 18 Nov 2026 at 08:16"),
            floating(at(2026, 11, 18, 8, 16, 0))
        );
    }

    #[test]
    fn unsure_dates_keep_their_text() {
        for text in [
            "",
            "Mon",
            "Monday 9:00 AM",
            "5 Jan 2026",
            "11/24/2026 2:40 PM",
            "2026-11-24 14:40",
            "Dienstag, 17. November 2026 15:12",
            "17 novembre 2026 à 16:05",
            "17 November 2026 at 16:05:12 IST",
            "17 November 2026 at 16:05:12 BST",
            "17 November 2026 at 16:05:12 CST",
            "17 November 2026 at 16:05:12 GMT+",
            "17 November 2026 at 16:05:12 GMT+123",
            "Tue, 17 Nov 2026 16:05:12 +100",
            "Tue, 17 Nov 2026 16:05:12 +€1",
            "Nov 24, 2026, 2:40 PM and then some",
            "Nov 31, 2026, 2:40 PM",
            "Feb 29, 2026, 2:40 PM",
            "Nov 24, 2026, 13:40 PM",
            "Nov 24, 2026, 0:40 AM",
            "Nov 24, 2026, 24:00",
            "Nov 24, 2026, 2:60 PM",
            "Nov 24 2026 25 2:40 PM",
            "Nov Dec 24 2026 2:40 PM",
            "Nov 24, 2026, 2:40 PM 2:41 PM",
            "PST Nov 24, 2026, 2:40 PM",
            "Nov 24, 2026, 2:40 PM +0100 -0100",
        ] {
            assert_eq!(parse_header_date(text), None, "{text:?}");
        }
        assert_eq!(
            parse_header_date("Feb 29, 2028, 2:40 PM"),
            floating(at(2028, 2, 29, 14, 40, 0))
        );
    }

    #[test]
    fn a_floating_time_is_read_in_the_local_zone() {
        let wall = at(2026, 11, 24, 14, 40, 0);
        let date = parse_header_date("Nov 24, 2026, 2:40 PM").unwrap();
        assert_eq!(date.unix(|_| 3600), wall - 3600);
        let zoned = parse_header_date("Nov 24, 2026, 2:40 PM PST").unwrap();
        assert_eq!(zoned.unix(|_| 3600), wall + 8 * 3600);
        // New York springs forward at 07:00 UTC on March 8, 2026. A time
        // that morning takes the daylight offset in force then.
        let change = at(2026, 3, 8, 7, 0, 0);
        let new_york = |unix: i64| if unix < change { -5 * 3600 } else { -4 * 3600 };
        let morning = parse_header_date("Mar 8, 2026, 3:30 AM").unwrap();
        assert_eq!(morning.unix(new_york), at(2026, 3, 8, 7, 30, 0));
        let night = parse_header_date("Mar 7, 2026, 11:30 PM").unwrap();
        assert_eq!(night.unix(new_york), at(2026, 3, 8, 4, 30, 0));
    }

    #[test]
    fn civil_days_match_the_epoch() {
        assert_eq!(civil_day(1970, 1, 1), 0);
        assert_eq!(civil_day(2026, 11, 24), 1_795_478_400 / 86_400);
    }
}
