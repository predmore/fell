use jiff::civil::{Date, Time};
use jiff::fmt::temporal::DateTimePrinter;
use jiff::tz::{Offset, TimeZone};
use jiff::{Span, ToSpan, Zoned};

use super::{Operator, QueryPlan, scan_query};
use crate::Result;
use crate::search::parse_date_bound;

impl QueryPlan {
    /// Interpret a leading or trailing English date phrase. Return the matched
    /// phrase so the caller can show what was interpreted. `now` carries the
    /// user's time zone, which is applied separately at each range boundary.
    pub fn interpret_dates(&mut self, now: &Zoned) -> Result<Option<String>> {
        if self
            .filters
            .iter()
            .any(|filter| matches!(filter, Operator::After(_) | Operator::Before(_)))
        {
            return Ok(None);
        }
        let mut tokens = Vec::new();
        scan_query(&self.text, |token| {
            tokens.push(token.source);
            Ok(())
        })?;

        let longest = tokens.len().min(3);
        for count in (1..=longest).rev() {
            for first in [tokens.len() - count, 0] {
                let words = &tokens[first..first + count];
                let span = words[0].start..words[count - 1].end;
                let words: Vec<_> = words
                    .iter()
                    .map(|range| self.text[range.clone()].to_ascii_lowercase())
                    .collect();
                let words: Vec<_> = words.iter().map(String::as_str).collect();
                let Ok(Some((start, end))) = range(&words, now.date()) else {
                    continue;
                };

                let zone = now.time_zone();
                let Ok(after) = boundary(start, zone) else {
                    continue;
                };
                let Ok(before) = end.map(|end| boundary(end, zone)).transpose() else {
                    continue;
                };
                if parse_date_bound(&after).is_err()
                    || before
                        .as_deref()
                        .is_some_and(|value| parse_date_bound(value).is_err())
                {
                    continue;
                }
                let phrase = self.text[span.clone()].to_owned();
                let start = if first > 0
                    && first + count == tokens.len()
                    && self.text[tokens[first - 1].clone()].eq_ignore_ascii_case("from")
                {
                    tokens[first - 1].start
                } else {
                    span.start
                };
                self.text.replace_range(start..span.end, "");
                self.text = self.text.trim().to_owned();
                self.filters.push(Operator::After(after));
                self.filters.extend(before.map(Operator::Before));
                return Ok(Some(phrase));
            }
        }
        Ok(None)
    }
}

fn boundary(date: Date, zone: &TimeZone) -> std::result::Result<String, jiff::Error> {
    let time = date.to_zoned(zone.clone())?;
    let offset = time.offset();
    if offset == Offset::UTC && time.date() == date && time.time() == Time::midnight() {
        return Ok(date.to_string());
    }
    // Jiff's ISO timestamp formatter rounds non-minute offsets. Use UTC
    // when the local offset can't be printed without changing the instant.
    let timestamp = time.timestamp();
    if offset.seconds() % 60 != 0 {
        return Ok(timestamp.to_string());
    }
    Ok(DateTimePrinter::new().timestamp_with_offset_to_string(&timestamp, offset))
}

// All ranges are inclusive at the start and exclusive at the end, matching
// search's existing interpretation of after: and before:.
fn range(
    words: &[&str],
    today: Date,
) -> std::result::Result<Option<(Date, Option<Date>)>, jiff::Error> {
    let (start, end) = match words {
        ["today"] => (today, today.tomorrow()?),
        ["yesterday"] => (today.yesterday()?, today),
        ["last", "week"] => {
            let monday = today.checked_sub(today.weekday().to_monday_zero_offset().days())?;
            (monday.checked_sub(7.days())?, monday)
        }
        ["last", "month"] => {
            let start = today.first_of_month();
            (start.checked_sub(1.month())?, start)
        }
        ["last", "quarter"] => {
            let start = quarter_start(today.year(), (today.month() - 1) / 3)?;
            (start.checked_sub(3.months())?, start)
        }
        ["this", "year"] => {
            let start = today.first_of_year();
            (start, start.checked_add(1.year())?)
        }
        ["last", "year"] => {
            let start = today.first_of_year();
            (start.checked_sub(1.year())?, start)
        }
        ["in" | "since", name] => {
            let Some(month) = month_number(name) else {
                return Ok(None);
            };
            let year = today.year() - i16::from(month > today.month());
            let start = Date::new(year, month, 1)?;
            if words[0] == "since" {
                return Ok(Some((start, None)));
            }
            (start, start.checked_add(1.month())?)
        }
        ["past", count, "days"] => {
            let Ok(count) = count.parse::<i32>() else {
                return Ok(None);
            };
            if count < 1 {
                return Ok(None);
            }
            let days = Span::new().try_days(count - 1)?;
            (today.checked_sub(days)?, today.tomorrow()?)
        }
        [quarter, year] if year.len() == 4 && year.bytes().all(|byte| byte.is_ascii_digit()) => {
            let quarter = match *quarter {
                "q1" => 0,
                "q2" => 1,
                "q3" => 2,
                "q4" => 3,
                _ => return Ok(None),
            };
            let Ok(year) = year.parse::<i16>() else {
                return Ok(None);
            };
            let start = quarter_start(year, quarter)?;
            (start, start.checked_add(3.months())?)
        }
        _ => return Ok(None),
    };
    Ok(Some((start, Some(end))))
}

fn quarter_start(year: i16, quarter: i8) -> std::result::Result<Date, jiff::Error> {
    Date::new(year, 1 + quarter * 3, 1)
}

fn month_number(name: &str) -> Option<i8> {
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
    MONTHS
        .iter()
        .zip(1..=12)
        .find_map(|(month, number)| (*month == name).then_some(number))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::parse_query;

    #[test]
    fn date_phrases_keep_other_text_and_use_local_calendar_boundaries() {
        let now = "2026-01-04T23:00:00-08:00[America/Los_Angeles]"
            .parse()
            .unwrap();
        for (input, expected) in [
            (
                "invoice today",
                "invoice after:2026-01-04T00:00:00-08:00 before:2026-01-05T00:00:00-08:00",
            ),
            (
                "yesterday invoice",
                "invoice after:2026-01-03T00:00:00-08:00 before:2026-01-04T00:00:00-08:00",
            ),
            (
                "invoice last week",
                "invoice after:2025-12-22T00:00:00-08:00 before:2025-12-29T00:00:00-08:00",
            ),
            (
                "invoice last month",
                "invoice after:2025-12-01T00:00:00-08:00 before:2026-01-01T00:00:00-08:00",
            ),
            (
                "invoice last quarter",
                "invoice after:2025-10-01T00:00:00-07:00 before:2026-01-01T00:00:00-08:00",
            ),
            (
                "invoice this year",
                "invoice after:2026-01-01T00:00:00-08:00 before:2027-01-01T00:00:00-08:00",
            ),
            (
                "invoice last year",
                "invoice after:2025-01-01T00:00:00-08:00 before:2026-01-01T00:00:00-08:00",
            ),
            (
                "invoice in March",
                "invoice after:2025-03-01T00:00:00-08:00 before:2025-04-01T00:00:00-07:00",
            ),
            (
                "invoice since January",
                "invoice after:2026-01-01T00:00:00-08:00",
            ),
            (
                "invoice Q3 2026",
                "invoice after:2026-07-01T00:00:00-07:00 before:2026-10-01T00:00:00-07:00",
            ),
            (
                "invoice past 30 days",
                "invoice after:2025-12-06T00:00:00-08:00 before:2026-01-05T00:00:00-08:00",
            ),
        ] {
            let mut plan: QueryPlan = input.parse().unwrap();
            assert!(plan.interpret_dates(&now).unwrap().is_some(), "{input}");
            plan.validate().unwrap();
            assert_eq!(plan.to_string(), expected);
            assert_eq!(plan.interpret_dates(&now).unwrap(), None);
        }
    }

    #[test]
    fn unsupported_date_ranges_keep_the_search_text() {
        let now = "2026-01-04T23:00:00-08:00[America/Los_Angeles]"
            .parse()
            .unwrap();
        for input in [
            "invoice past 9999999 days",
            "invoice past 5000000 days",
            "report q4 9999",
            "report q1 -999",
        ] {
            let mut plan: QueryPlan = input.parse().unwrap();
            assert_eq!(plan.interpret_dates(&now).unwrap(), None, "{input}");
            assert_eq!(plan.to_string(), input);
            plan.validate().unwrap();
        }
    }

    #[test]
    fn a_historical_offset_keeps_the_exact_instant() {
        let offset = Offset::from_seconds(5 * 3600 + 41 * 60 + 16).unwrap();
        let date = Date::new(1900, 1, 1).unwrap();
        let rendered = boundary(date, &offset.to_time_zone()).unwrap();
        assert_eq!(rendered, "1899-12-31T18:18:44Z");
        assert_eq!(
            crate::search::parse_date_bound(&rendered).unwrap(),
            date.to_zoned(offset.to_time_zone())
                .unwrap()
                .timestamp()
                .as_second()
        );
    }

    #[test]
    fn search_uses_each_side_of_dst_and_keeps_explicit_utc_dates() {
        let now = "2026-03-08T12:00:00-07:00[America/Los_Angeles]"
            .parse()
            .unwrap();
        let mut plan: QueryPlan = "today".parse().unwrap();
        plan.interpret_dates(&now).unwrap();
        let search = parse_query(&plan.to_string()).unwrap();
        assert_eq!(search.before.unwrap() - search.after.unwrap(), 23 * 3600);

        for input in [
            r#"subject:"today" "last year""#,
            "invoice today after:2026-03-08",
        ] {
            let mut plan: QueryPlan = input.parse().unwrap();
            assert_eq!(plan.interpret_dates(&now).unwrap(), None);
            let search = parse_query(&plan.to_string()).unwrap();
            assert_eq!(search.after, parse_query(input).unwrap().after);
        }
    }
}
