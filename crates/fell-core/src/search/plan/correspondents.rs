use std::ops::Range;

use jiff::Zoned;

use super::{Operator, QueryPlan, scan_query};
use crate::notes::display_safe;
use crate::search::read_quoted;
use crate::{AccountId, Result, Store};

#[derive(Debug, PartialEq, Eq)]
pub struct PlanOutcome {
    pub plan: QueryPlan,
    pub explanation: Option<String>,
    /// Matches that need confirmation before they become a filter.
    pub candidates: Vec<PlanCandidate>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PlanCandidate {
    pub display: String,
    pub filter: Operator,
    /// The byte range in the returned plan's text that this filter replaces.
    pub replace_text: Range<usize>,
}

/// Interpret common search phrases with the local clock and correspondent index.
pub fn plan(query: &str, now: &Zoned, store: &Store, account: &AccountId) -> Result<PlanOutcome> {
    let mut outcome = PlanOutcome {
        plan: query.parse()?,
        explanation: None,
        candidates: Vec::new(),
    };
    // An explicit operator is already a search in the user's chosen syntax.
    if !outcome.plan.filters.is_empty() {
        return Ok(outcome);
    }
    outcome.explanation = interpret_date_phrase(&mut outcome.plan, now)?;
    let Some((sender, mut start, phrase)) = correspondent_phrase(&outcome.plan.text)? else {
        return Ok(outcome);
    };

    if outcome.explanation.is_none() {
        let clause = outcome.plan.text.split_off(start);
        outcome
            .plan
            .text
            .truncate(outcome.plan.text.trim_end().len());
        outcome.explanation = interpret_date_phrase(&mut outcome.plan, now)?;
        if !outcome.plan.text.is_empty() {
            outcome.plan.text.push(' ');
        }
        start = outcome.plan.text.len();
        outcome.plan.text.push_str(&clause);
    }
    let range = start..outcome.plan.text.len();
    let matches = store.correspondent_phrase_matches(account, &phrase, sender)?;
    let exact_match = matches!(matches.as_slice(), [matched] if matched.is_exact);
    for matched in matches {
        if display_safe(&matched.filter_value, false) != matched.filter_value {
            continue;
        }
        let display = match matched.name {
            Some(name) => {
                let name: String = display_safe(&name, false).chars().take(80).collect();
                format!("{name} <{}>", matched.filter_value)
            }
            None => matched.filter_value.clone(),
        };
        let filter = if sender {
            Operator::From(matched.filter_value)
        } else {
            Operator::To(matched.filter_value)
        };
        if filter.validate().is_ok() {
            outcome.candidates.push(PlanCandidate {
                display,
                filter,
                replace_text: range.clone(),
            });
        }
    }
    if exact_match && outcome.candidates.len() == 1 {
        let chosen = outcome.candidates.pop().expect("one candidate");
        outcome.plan.text.replace_range(chosen.replace_text, "");
        outcome
            .plan
            .text
            .truncate(outcome.plan.text.trim_end().len());
        let explanation = outcome.explanation.get_or_insert_with(String::new);
        if !explanation.is_empty() {
            explanation.push(' ');
        }
        let phrase = display_safe(&phrase, false);
        explanation.push_str(&format!("Interpreted “{phrase}” as {}.", chosen.filter));
        outcome.plan.filters.push(chosen.filter);
    }
    Ok(outcome)
}

fn interpret_date_phrase(plan: &mut QueryPlan, now: &Zoned) -> Result<Option<String>> {
    Ok(plan
        .interpret_dates(now)?
        .map(|phrase| format!("Interpreted “{phrase}” as a local date range.")))
}

fn correspondent_phrase(text: &str) -> Result<Option<(bool, usize, String)>> {
    let mut connector = None;
    scan_query(text, |token| {
        let raw = &text[token.source.clone()];
        if raw.eq_ignore_ascii_case("from") || raw.eq_ignore_ascii_case("to") {
            connector = Some((raw.eq_ignore_ascii_case("from"), token.source));
        }
        Ok(())
    })?;
    let Some((sender, span)) = connector else {
        return Ok(None);
    };
    let suffix = text[span.end..].trim();
    let phrase = if suffix.starts_with('"') {
        let (end, value) = read_quoted(suffix, 0)?;
        if end != suffix.len() {
            return Ok(None);
        }
        value.trim().to_owned()
    } else if suffix.contains('"') || suffix.split_whitespace().count() > 4 {
        return Ok(None);
    } else {
        suffix.to_owned()
    };
    Ok((!phrase.is_empty()).then_some((sender, span.start, phrase)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn mailbox() -> Store {
        let store = Store::open_in_memory().unwrap();
        store
            .connection()
            .execute_batch(
                "INSERT INTO accounts VALUES ('a', 'Test', 'test@example.test', 'bridge'),
                                         ('b', 'Other', 'other@example.test', 'bridge');",
            )
            .unwrap();
        for (account, address, name, sent, received) in [
            ("a", "Billing@Acme.test", "Billing", 0, 1),
            ("a", "sales@acme.test", "Sales", 0, 1),
            ("a", "ada@example.test", "Ada Lovelace", 0, 1),
            ("a", "ada@other.test", "Ada Lovelace", 0, 1),
            ("a", "grace@example.test", "Grace Hopper", 1, 0),
            ("a", "notifications@github.com", "GitHub", 0, 1),
            ("b", "alerts@acme.invalid", "Alerts", 0, 1),
        ] {
            store
                .connection()
                .execute(
                    "INSERT INTO correspondents VALUES (?1, ?2, ?3, ?4, 0, ?5, ?6, 1)",
                    params![
                        account,
                        address.to_lowercase(),
                        address,
                        name,
                        sent,
                        received
                    ],
                )
                .unwrap();
        }
        store
    }

    #[test]
    fn resolves_domain_and_unambiguous_recipient_with_existing_syntax() {
        let store = mailbox();
        let account = AccountId("a".into());
        let now = "2026-07-02T12:00:00+00:00[UTC]".parse().unwrap();
        for (query, expected) in [
            (
                "invoices from Acme last quarter",
                "invoices after:2026-04-01 before:2026-07-01 from:acme.test",
            ),
            (
                "invoices last quarter from Acme",
                "invoices after:2026-04-01 before:2026-07-01 from:acme.test",
            ),
            (
                "invoices from last quarter",
                "invoices after:2026-04-01 before:2026-07-01",
            ),
            ("welcome to GitHub", "welcome to GitHub"),
            (
                "letters from Billing@Acme.test",
                "letters from:billing@acme.test",
            ),
            ("letters from GitHub", "letters from:github.com"),
            (
                r#"letters to "Grace Hopper""#,
                "letters to:grace@example.test",
            ),
            ("letters from Grace", "letters from Grace"),
            ("from unknown person", "from unknown person"),
            (
                "subject:today from:ada@example.test",
                "subject:today from:ada@example.test",
            ),
        ] {
            let result = plan(query, &now, &store, &account).unwrap();
            assert_eq!(result.plan.to_string(), expected);
            assert!(result.candidates.is_empty());
            assert_eq!(
                plan(expected, &now, &store, &account).unwrap().plan,
                result.plan,
            );
        }
    }

    #[test]
    fn a_single_prefix_match_requires_confirmation() {
        let store = mailbox();
        let account = AccountId("a".into());
        let now = "2026-07-02T12:00:00+00:00[UTC]".parse().unwrap();
        for (input, expected) in [
            ("letters to Gra", "letters to Gra"),
            (
                "letters last quarter to Gra",
                "letters to Gra after:2026-04-01 before:2026-07-01",
            ),
        ] {
            let result = plan(input, &now, &store, &account).unwrap();
            assert_eq!(result.plan.to_string(), expected);
            let [candidate] = result.candidates.as_slice() else {
                panic!("expected one candidate");
            };
            assert_eq!(candidate.filter.to_string(), "to:grace@example.test");
            assert_eq!(&result.plan.text[candidate.replace_text.clone()], "to Gra");
        }
    }

    #[test]
    fn tied_names_remain_text_and_offer_filters_for_confirmation() {
        let store = mailbox();
        let account = AccountId("a".into());
        let now = "2026-07-02T12:00:00+00:00[UTC]".parse().unwrap();
        let result = plan("letters from Ada Lovelace", &now, &store, &account).unwrap();
        assert_eq!(result.plan.text, "letters from Ada Lovelace");
        assert!(result.plan.filters.is_empty());
        assert_eq!(
            result
                .candidates
                .iter()
                .map(|candidate| candidate.filter.to_string())
                .collect::<Vec<_>>(),
            ["from:ada@example.test", "from:ada@other.test"]
        );
        for candidate in result.candidates {
            assert_eq!(
                &result.plan.text[candidate.replace_text],
                "from Ada Lovelace"
            );
        }
    }
}
