//! Bounded input hints and the reply contract for plain-English search.

use std::collections::HashSet;

use fell_api::ai::is_text_shaping_control;
use serde_json::{Value, json};

use super::{MAX_FILTER_VALUE_CHARS, MAX_FILTERS, MAX_TEXT_CHARS, OPERATORS, QueryPlan};
use crate::notes::display_safe_character;
use crate::{AccountId, Error, Result, Store};

const MAX_HINTS: usize = 32;
const MAX_HINT_BYTES: usize = 80;

/// Names that can be supplied to an opted-in translation task.
pub struct SearchPlanHints {
    pub labels: Vec<String>,
    pub senders: Vec<String>,
}

impl QueryPlan {
    /// The same operator names used by the literal search parser.
    pub const fn allowed_operators() -> &'static [&'static str] {
        OPERATORS
    }

    /// Bound the reply's shape before validating values with the search grammar.
    pub fn translation_schema() -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["text", "filters"],
            "properties": {
                "text": {
                    "type": "string",
                    "maxLength": MAX_TEXT_CHARS
                },
                "filters": {
                    "type": "array",
                    "maxItems": MAX_FILTERS,
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["operator", "value"],
                        "properties": {
                            "operator": {"enum": Self::allowed_operators()},
                            "value": {
                                "type": "string",
                                "minLength": 1,
                                "maxLength": MAX_FILTER_VALUE_CHARS
                            }
                        }
                    }
                }
            }
        })
    }

    /// Decode a task reply without including its text in errors.
    pub fn from_translation(value: Value) -> Result<Self> {
        let plan: Self = serde_json::from_value(value).map_err(|_| invalid_translation())?;
        if (plan.filters.is_empty() && !has_search_text(&plan.text))
            || !safe_search_text(&plan.text)
            || plan.filters.iter().any(|filter| {
                let (_, value) = filter.parts();
                !has_search_text(value) || !safe_search_text(value)
            })
        {
            return Err(invalid_translation());
        }
        plan.validate().map_err(|_| invalid_translation())?;
        Ok(plan)
    }
}

impl Store {
    /// Read existing labels in name order and sender names ranked by received mail count.
    pub fn search_plan_hints(&self, account: &AccountId) -> Result<SearchPlanHints> {
        let read = self.connection().unchecked_transaction()?;
        let labels = bounded_names(
            crate::store::label_names(&read, account)?
                .into_iter()
                .map(Ok),
        )?;
        let senders = {
            let mut query = read.prepare_cached(
                "SELECT name FROM correspondents
                 WHERE account_id = ?1 AND received_from > 0 AND name IS NOT NULL
                 ORDER BY received_from DESC, last_contacted DESC, address",
            )?;
            let names = query.query_map([account.as_str()], |row| row.get(0))?;
            bounded_names(names)?
        };
        read.commit()?;
        Ok(SearchPlanHints { labels, senders })
    }
}

fn bounded_names(
    names: impl IntoIterator<Item = rusqlite::Result<String>>,
) -> rusqlite::Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    for name in names {
        let name = name?;
        if name.len() <= MAX_HINT_BYTES
            && has_search_text(&name)
            && safe_search_text(&name)
            && seen.insert(name.to_lowercase())
        {
            selected.push(name);
            if selected.len() == MAX_HINTS {
                break;
            }
        }
    }
    Ok(selected)
}

fn has_search_text(text: &str) -> bool {
    text.chars()
        .any(|ch| !ch.is_whitespace() && !is_text_shaping_control(ch))
}

fn safe_search_text(text: &str) -> bool {
    text.chars()
        .all(|ch| is_text_shaping_control(ch) || display_safe_character(ch, false))
}

fn invalid_translation() -> Error {
    Error::Search("AI returned an invalid search plan".into())
}

#[cfg(test)]
mod tests {
    use rusqlite::params;

    use super::*;

    #[test]
    fn search_translation_accepts_a_typed_plan_and_rejects_untrusted_values() {
        let plan = QueryPlan::from_translation(json!({
            "text": "quarterly invoice",
            "filters": [
                {"operator": "from", "value": "Ada Lovelace"},
                {"operator": "after", "value": "2026-07-01"},
                {"operator": "is", "value": "needs-reply"}
            ]
        }))
        .unwrap();
        assert_eq!(
            plan.to_string(),
            r#"quarterly invoice from:"Ada Lovelace" after:2026-07-01 is:needs-reply"#
        );

        for invalid in [
            json!({"text": "", "filters": []}),
            json!({"text": "\u{200c}", "filters": []}),
            json!({"text": "invoice is:unread", "filters": []}),
            json!({"text": "invoice\u{202e}", "filters": []}),
            json!({"text": "", "filters": [{"operator": "archive", "value": "all"}]}),
            json!({"text": "", "filters": [{"operator": "before", "value": "2026-02-29"}]}),
            json!({"text": "", "filters": [{"operator": "priority", "value": "high"}]}),
            json!({"text": "invoice", "filters": [], "action": "mark_read"}),
        ] {
            assert!(QueryPlan::from_translation(invalid).is_err());
        }
    }

    #[test]
    fn search_translation_counts_characters_in_multibyte_fields() {
        let text = "信".repeat(MAX_TEXT_CHARS);
        let value = "🚀".repeat(MAX_FILTER_VALUE_CHARS);
        let valid = json!({"text": text, "filters": [{"operator": "subject", "value": value}]});
        QueryPlan::from_translation(valid.clone()).unwrap();
        let mut long_text = valid.clone();
        long_text["text"] = json!("信".repeat(MAX_TEXT_CHARS + 1));
        assert!(QueryPlan::from_translation(long_text).is_err());
        let mut long_value = valid;
        long_value["filters"][0]["value"] = json!("🚀".repeat(MAX_FILTER_VALUE_CHARS + 1));
        assert!(QueryPlan::from_translation(long_value).is_err());
    }

    #[test]
    fn search_translation_preserves_text_shaping() {
        let text = "نامه\u{200c}ها ❤\u{fe0f}";
        let sender = "علی\u{200c}رضا";
        let plan = QueryPlan::from_translation(json!({
            "text": text,
            "filters": [{"operator": "from", "value": sender}]
        }))
        .unwrap();
        assert_eq!(plan.text, text);
        assert_eq!(plan.to_string().parse::<QueryPlan>().unwrap(), plan);
        assert_eq!(bounded_names([Ok(sender.into())]).unwrap(), [sender]);
    }

    #[test]
    fn search_translation_hints_are_bounded_and_scoped_to_the_account() {
        let store = Store::open_in_memory().unwrap();
        store
            .connection()
            .execute_batch(
                "INSERT INTO accounts VALUES ('a', 'One', 'a@example.test', 'bridge'),
                                         ('b', 'Two', 'b@example.test', 'bridge');
             INSERT INTO correspondents VALUES
                ('a', 'a@one.test', 'a@one.test', 'Ada', 10, 1, 4, 1),
                ('a', 'b@one.test', 'b@one.test', 'ada', 10, 1, 3, 1),
                ('a', 'c@one.test', 'c@one.test', 'Carol', 10, 1, 2, 1),
                ('a', 'd@one.test', 'd@one.test', 'Sent only', 10, 1, 0, 1),
                ('b', 'e@two.test', 'e@two.test', 'Different account', 10, 1, 20, 1);
             INSERT INTO messages (
                 account_id, message_id, remote_id, thread_id, references_header,
                 from_email, subject, date_unix, snippet, labels, folders
             ) VALUES
                ('a', 'first', 'first', 't', '', 'ada@one.test', 'Private subject', 10,
                 'Secret mail text', 'Bills', 'INBOX'),
                ('b', 'first', 'first', 't', '', 'ada@one.test', 'Different subject', 10,
                 'Different mail text', 'Travel', 'INBOX');",
            )
            .unwrap();
        for n in 0..130 {
            store
                .connection()
                .execute(
                    "INSERT INTO correspondents VALUES ('a', ?1, ?1, 'ADA', 0, 0, 3, 1)",
                    [format!("duplicate{n}@one.test")],
                )
                .unwrap();
        }
        for n in 0..MAX_HINTS + 2 {
            let name = format!("Name {n:02}");
            store
                .connection()
                .execute(
                    "INSERT INTO correspondents VALUES ('a', ?1, ?1, ?2, 0, 0, 1, 0)",
                    params![format!("{n}@one.test"), name],
                )
                .unwrap();
        }
        let hints = store.search_plan_hints(&AccountId("a".into())).unwrap();
        assert_eq!(hints.labels, ["Bills"]);
        assert_eq!(hints.senders.len(), MAX_HINTS);
        assert_eq!(hints.senders[..3], ["Ada", "Carol", "Name 00"]);
        assert!(
            hints.senders[2..]
                .iter()
                .all(|name| name.starts_with("Name "))
        );
        assert_eq!(
            bounded_names([
                Ok("\u{200b}hidden".into()),
                Ok("x".repeat(MAX_HINT_BYTES + 1)),
                Ok("Safe".into())
            ])
            .unwrap(),
            ["Safe"]
        );
    }
}
