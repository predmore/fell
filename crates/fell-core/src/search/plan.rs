use std::{fmt, str::FromStr};

use fell_api::search::MAX_QUERY_TEXT_CHARS as MAX_TEXT_CHARS;
use serde::{Deserialize, Serialize};

use super::{operator_values, parse_date_bound, scan_query};
use crate::{Error, Result};

mod assistance;
mod correspondents;
mod dates;

pub use assistance::SearchPlanHints;
pub use correspondents::{PlanCandidate, PlanOutcome, plan};

pub(super) const OPERATORS: &[&str] = &[
    "from", "to", "subject", "in", "label", "has", "is", "before", "after", "priority", "category",
];

const MAX_FILTERS: usize = 32;
const MAX_FILTER_VALUE_CHARS: usize = 512;

/// A query in the same grammar used by keyword, hybrid and MCP search.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryPlan {
    /// Free text, including any quoted phrases. Operators belong in `filters`.
    pub text: String,
    pub filters: Vec<Operator>,
}

/// A supported search filter. Validate a plan after decoding it from JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "operator",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Operator {
    From(String),
    To(String),
    Subject(String),
    In(String),
    Label(String),
    Has(String),
    Is(String),
    Before(String),
    After(String),
    Priority(String),
    Category(String),
}

impl Operator {
    fn parse(key: &str, value: &str) -> Result<Self> {
        let value = value.to_owned();
        Ok(match key.to_ascii_lowercase().as_str() {
            "from" => Self::From(value),
            "to" => Self::To(value),
            "subject" => Self::Subject(value),
            "in" => Self::In(value),
            "label" => Self::Label(value),
            "has" => Self::Has(value),
            "is" => Self::Is(value),
            "before" => Self::Before(value),
            "after" => Self::After(value),
            "priority" => Self::Priority(value),
            "category" => Self::Category(value),
            _ => return Err(Error::Search("unknown search operator".into())),
        })
    }

    fn parts(&self) -> (&'static str, &str) {
        match self {
            Self::From(value) => ("from", value),
            Self::To(value) => ("to", value),
            Self::Subject(value) => ("subject", value),
            Self::In(value) => ("in", value),
            Self::Label(value) => ("label", value),
            Self::Has(value) => ("has", value),
            Self::Is(value) => ("is", value),
            Self::Before(value) => ("before", value),
            Self::After(value) => ("after", value),
            Self::Priority(value) => ("priority", value),
            Self::Category(value) => ("category", value),
        }
    }

    fn validate(&self) -> Result<()> {
        let (key, value) = self.parts();
        if value.is_empty()
            || value.chars().take(MAX_FILTER_VALUE_CHARS + 1).count() > MAX_FILTER_VALUE_CHARS
            || value.trim() != value
            || value.chars().any(char::is_control)
        {
            return Err(Error::Search("invalid search filter value".into()));
        }
        match self {
            Self::Has(_) | Self::Is(_) | Self::Priority(_) | Self::Category(_)
                if !operator_values(key)
                    .iter()
                    .any(|choice| value.eq_ignore_ascii_case(choice)) =>
            {
                Err(Error::Search(format!("unknown {key}: filter")))
            }
            Self::Before(_) | Self::After(_) => parse_date_bound(value)
                .map(|_| ())
                .map_err(|_| Error::Search("invalid search filter date".into())),
            _ => Ok(()),
        }
    }
}

impl QueryPlan {
    /// Validate a plan from an untrusted source before using its rendered query.
    pub fn validate(&self) -> Result<()> {
        if self.text.chars().take(MAX_TEXT_CHARS + 1).count() > MAX_TEXT_CHARS
            || self.filters.len() > MAX_FILTERS
            || self.text.chars().any(char::is_control)
        {
            return Err(Error::Search("invalid search plan size or text".into()));
        }
        scan_query(&self.text, |token| {
            if token.operator.is_some() {
                Err(Error::Search("search text contains a filter".into()))
            } else {
                Ok(())
            }
        })?;
        for filter in &self.filters {
            filter.validate()?;
        }
        Ok(())
    }
}

impl FromStr for QueryPlan {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self> {
        let mut plan = Self::default();
        scan_query(input, |token| {
            if let Some(key) = token.operator {
                plan.filters.push(Operator::parse(key, &token.value)?);
            } else {
                if !plan.text.is_empty() {
                    plan.text.push(' ');
                }
                plan.text.push_str(&input[token.source]);
            }
            Ok(())
        })?;
        Ok(plan)
    }
}

impl fmt::Display for QueryPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)?;
        for (index, filter) in self.filters.iter().enumerate() {
            if index > 0 || !self.text.is_empty() {
                f.write_str(" ")?;
            }
            filter.fmt(f)?;
        }
        Ok(())
    }
}

impl fmt::Display for Operator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (key, value) = self.parts();
        if value.chars().any(|ch| ch.is_whitespace() || ch == '"') {
            write!(f, "{key}:\"{}\"", value.replace('"', "\"\""))
        } else {
            write!(f, "{key}:{value}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_existing_operators_and_free_text() {
        let input = r#"IN:Archive "from: text" FROM:"Ada ""A""" invoice after:2024-02-29 to:bo@example.test subject:Payment label:work has:suggestions has:attachment is:unread before:2025-01-01 is:needs-reply priority:urgent category:finance"#;
        let plan: QueryPlan = input.parse().unwrap();
        assert_eq!(plan.text, r#""from: text" invoice"#);
        assert_eq!(plan.filters[1], Operator::From("Ada \"A\"".into()));
        plan.validate().unwrap();
        assert_eq!(plan.to_string().parse::<QueryPlan>().unwrap(), plan);
    }

    #[test]
    fn validates_decoded_plans_before_execution() {
        for invalid in [
            r#"{"text":"","filters":[{"operator":"archive","value":"all"}]}"#,
            r#"{"text":"","filters":[{"operator":"before","value":"2025-02-29"}]}"#,
            r#"{"text":"invoice is:unread","filters":[]}"#,
            r#"{"text":"","filters":[{"operator":"is","value":"read"}]}"#,
            r#"{"text":"","filters":[{"operator":"priority","value":"important"}]}"#,
            r#"{"text":"","filters":[{"operator":"category","value":"misc"}]}"#,
            r#"{"text":"","filters":[],"instructions":"do something else"}"#,
        ] {
            assert!(
                serde_json::from_str::<QueryPlan>(invalid)
                    .and_then(|plan| plan.validate().map_err(serde::de::Error::custom))
                    .is_err()
            );
        }
    }
}
