//! Validate a one-shot triage reply before anything is stored or displayed.

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Value, json};
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

use super::{TriageCategory, TriageClassification, TriagePriority};
use crate::notes::{MAX_SUGGESTIONS, Suggestion, display_safe};
use crate::{ContextItem, ContextRole, Error, MessageId, Result, ThreadId};

const MAX_EXPLANATION_CHARS: usize = 160;
const MAX_ACTION_CHARS: usize = 128;
const MAX_CITATIONS: usize = 8;
const MAX_CITATION_KEY_CHARS: usize = 16;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireReply {
    category: String,
    priority: String,
    needs_reply: bool,
    actions: Vec<String>,
    explanation: String,
    citations: Vec<String>,
}

/// A validated classification and the suggestions available for user review.
pub struct TriageReply {
    classification: TriageClassification,
    actions: Vec<Suggestion>,
    explanation: String,
    citations: Vec<MessageId>,
    dropped_actions: usize,
}

impl TriageReply {
    /// The runner accepts action strings so an unknown action can be dropped
    /// without discarding the classification.
    pub fn output_schema() -> Value {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["category", "priority", "needs_reply", "actions", "explanation", "citations"],
            "properties": {
                "category": {"enum": TriageCategory::ALL.map(TriageCategory::as_str)},
                "priority": {"enum": TriagePriority::ALL.map(TriagePriority::as_str)},
                "needs_reply": {"type": "boolean"},
                "actions": {
                    "type": "array",
                    "maxItems": MAX_SUGGESTIONS,
                    "items": {"type": "string", "maxLength": MAX_ACTION_CHARS}
                },
                "explanation": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": MAX_EXPLANATION_CHARS
                },
                "citations": {
                    "type": "array",
                    "maxItems": MAX_CITATIONS,
                    "items": {"type": "string", "maxLength": MAX_CITATION_KEY_CHARS}
                }
            }
        })
    }

    /// Labels and citation keys come from the account and the scoped task input.
    pub fn parse(
        value: Value,
        thread: &ThreadId,
        labels: &[String],
        input: &[ContextItem],
    ) -> Result<Self> {
        let reply: WireReply = serde_json::from_value(value).map_err(|_| invalid_reply())?;
        let category = TriageCategory::ALL
            .into_iter()
            .find(|category| category.as_str() == reply.category)
            .ok_or_else(invalid_reply)?;
        let priority = TriagePriority::ALL
            .into_iter()
            .find(|priority| priority.as_str() == reply.priority)
            .ok_or_else(invalid_reply)?;
        if reply.actions.len() > MAX_SUGGESTIONS
            || reply.citations.len() > MAX_CITATIONS
            || reply.explanation.chars().count() > MAX_EXPLANATION_CHARS
            || reply
                .actions
                .iter()
                .any(|action| action.chars().count() > MAX_ACTION_CHARS)
            || reply
                .citations
                .iter()
                .any(|key| key.chars().count() > MAX_CITATION_KEY_CHARS)
        {
            return Err(invalid_reply());
        }
        // The shared sanitizer also removes default-ignorable letters and marks.
        let explanation = display_safe(&reply.explanation, false).trim().to_owned();
        if !explanation.chars().any(|ch| {
            // The Braille blank is a symbol with no dots.
            ch != '\u{2800}'
                && matches!(
                    ch.general_category_group(),
                    GeneralCategoryGroup::Letter
                        | GeneralCategoryGroup::Number
                        | GeneralCategoryGroup::Punctuation
                        | GeneralCategoryGroup::Symbol
                )
        }) {
            return Err(invalid_reply());
        }
        let mut seen_actions = HashSet::new();
        let actions: Vec<_> = reply
            .actions
            .iter()
            .filter_map(|raw| Suggestion::parse(raw).ok())
            .filter_map(|action| match action {
                Suggestion::Label(label) => {
                    allowed_label(&label, labels).map(|name| Suggestion::Label(name.to_owned()))
                }
                _ => Some(action),
            })
            .filter(|action| seen_actions.insert(action.clone()))
            .collect();

        let mut seen_citations = HashSet::new();
        let citations = reply
            .citations
            .iter()
            .filter_map(|key| {
                input
                    .iter()
                    .find(|item| {
                        item.role == ContextRole::Thread
                            && &item.thread_id == thread
                            && item.citation_key == *key
                    })
                    .map(|item| &item.message_id)
            })
            .filter(|id| seen_citations.insert(*id))
            .cloned()
            .collect();
        Ok(Self {
            classification: TriageClassification {
                category,
                priority,
                needs_reply: reply.needs_reply,
            },
            dropped_actions: reply.actions.len() - actions.len(),
            actions,
            explanation,
            citations,
        })
    }

    pub fn classification(&self) -> TriageClassification {
        self.classification
    }

    pub fn actions(&self) -> &[Suggestion] {
        &self.actions
    }

    pub fn explanation(&self) -> &str {
        &self.explanation
    }

    pub fn citations(&self) -> &[MessageId] {
        &self.citations
    }

    pub fn dropped_actions(&self) -> usize {
        self.dropped_actions
    }
}

fn allowed_label<'a>(label: &str, labels: &'a [String]) -> Option<&'a str> {
    if let Some(exact) = labels.iter().find(|name| *name == label) {
        return Some(exact);
    }
    let mut matches = labels
        .iter()
        .filter(|name| name.eq_ignore_ascii_case(label));
    let unique = matches.next()?;
    matches.next().is_none().then_some(unique.as_str())
}

fn invalid_reply() -> Error {
    Error::Invalid("Invalid triage reply".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BodyState;

    fn reply() -> Value {
        json!({
            "category": "finance",
            "priority": "urgent",
            "needs_reply": true,
            "actions": ["archive", "mark_read"],
            "explanation": "Payment is due today.",
            "citations": []
        })
    }

    fn message(key: &str, id: &str, role: ContextRole) -> ContextItem {
        ContextItem {
            citation_key: key.into(),
            message_id: MessageId(id.into()),
            thread_id: ThreadId("fixture".into()),
            sender: String::new(),
            date_unix: 0,
            role,
            reasons: Vec::new(),
            draft: false,
            body_state: BodyState::Stored,
            text: String::new(),
            truncated: false,
        }
    }

    #[test]
    fn triage_reply_drops_unknown_actions_new_labels_and_forged_citations() {
        let mut value = reply();
        value["actions"] = json!([
            "archive",
            "label:bills",
            "label:New",
            "request_send",
            "archive",
            "snooze:-1"
        ]);
        value["citations"] = json!(["m1", "m1", "m2", "m3", "unknown"]);
        value["explanation"] = json!("\u{202e}Payment is due today.");
        let mut other = message("m3", "other@example.test", ContextRole::Thread);
        other.thread_id = ThreadId("other".into());
        let input = [
            message("m1", "bill@example.test", ContextRole::Thread),
            message("m2", "related@example.test", ContextRole::Related),
            other,
        ];
        let thread = ThreadId("fixture".into());
        let reply = TriageReply::parse(value, &thread, &["Bills".into()], &input).unwrap();
        assert_eq!(
            reply.classification(),
            TriageClassification {
                category: TriageCategory::Finance,
                priority: TriagePriority::Urgent,
                needs_reply: true,
            }
        );
        assert_eq!(
            reply.actions(),
            [Suggestion::Archive, Suggestion::Label("Bills".into())]
        );
        assert_eq!(reply.dropped_actions(), 4);
        assert_eq!(reply.explanation(), "Payment is due today.");
        assert_eq!(reply.citations(), [MessageId("bill@example.test".into())]);
    }

    #[test]
    fn triage_reply_uses_exact_label_names_when_case_is_ambiguous() {
        let mut value = reply();
        value["actions"] = json!(["label:Bills", "label:bills"]);
        let thread = ThreadId("fixture".into());
        let labels = ["Bills".into(), "BILLS".into()];
        let reply = TriageReply::parse(value, &thread, &labels, &[]).unwrap();
        assert_eq!(reply.actions(), [Suggestion::Label("Bills".into())]);
        assert_eq!(reply.dropped_actions(), 1);
    }

    #[test]
    fn triage_reply_rejects_invalid_fields_and_unbounded_content() {
        for (key, replacement) in [
            ("category", json!("personal")),
            ("priority", json!("high")),
            ("needs_reply", json!("yes")),
            ("explanation", json!("x".repeat(MAX_EXPLANATION_CHARS + 1))),
            ("actions", json!(vec!["archive"; MAX_SUGGESTIONS + 1])),
            ("actions", json!([{"type": "archive"}])),
            ("citations", json!(vec!["m1"; MAX_CITATIONS + 1])),
            ("send", json!(true)),
        ] {
            let mut value = reply();
            value[key] = replacement;
            assert!(
                TriageReply::parse(value, &ThreadId("fixture".into()), &[], &[]).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn triage_reply_rejects_invisible_explanations() {
        let thread = ThreadId("fixture".into());
        for explanation in [
            " \u{200b}\n ",
            "\u{2800}",
            "\u{0301}",
            "\u{115f}",
            "\u{1160}",
            "\u{17b4}",
            "\u{17b5}",
            "\u{3164}",
            "\u{ffa0}",
        ] {
            let mut value = reply();
            value["explanation"] = json!(explanation);
            assert!(
                TriageReply::parse(value, &thread, &[], &[]).is_err(),
                "{explanation:?}"
            );
        }
    }
}
