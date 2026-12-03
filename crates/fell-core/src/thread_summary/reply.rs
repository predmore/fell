//! Validate the harness reply and attach citations from the captured context.

use std::collections::HashSet;

use fell_api::ai::{CitedSummaryText, SummaryActionItem, SummaryCitation, ThreadSummary};
use serde::Deserialize;
use serde_json::{Value, json};
use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};
use unicode_segmentation::UnicodeSegmentation;

use crate::notes::display_safe;
use crate::store::context::format_context_hash;
use crate::{AiContext, ContextRole, Error, Result};

const MAX_HEADLINE: usize = 120;
const MAX_TEXT: usize = 360;
const MAX_OWNER: usize = 120;
const MAX_ITEMS: usize = 6;
const MAX_CITATIONS: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireReply {
    context_hash: String,
    headline: String,
    bullets: Vec<WireCitedText>,
    open_questions: Vec<String>,
    action_items: Vec<WireActionItem>,
    background: Option<WireCitedText>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireCitedText {
    text: String,
    citations: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireActionItem {
    text: String,
    owner_guess: Option<String>,
}

/// Schema for the headless runner. Citations carry short context keys only.
pub fn summary_output_schema() -> Value {
    let text = |max| json!({"type": "string", "minLength": 1, "maxLength": max});
    let list = |items, max| json!({"type": "array", "items": items, "maxItems": max});
    let cited = |text| {
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["text", "citations"],
            "properties": {
                "text": text,
                "citations": list(json!({"type": "string"}), MAX_CITATIONS),
            },
        })
    };
    let action_item = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["text", "owner_guess"],
        "properties": {
            "text": text(MAX_TEXT),
            "owner_guess": {"type": ["string", "null"], "maxLength": MAX_OWNER},
        },
    });
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["context_hash", "headline", "bullets", "open_questions", "action_items", "background"],
        "properties": {
            "context_hash": {"type": "string", "minLength": 64, "maxLength": 64, "pattern": "^[0-9a-f]{64}$"},
            "headline": text(MAX_HEADLINE),
            "bullets": list(cited(text(MAX_TEXT)), MAX_ITEMS),
            "open_questions": list(text(MAX_TEXT), MAX_ITEMS),
            "action_items": list(action_item, MAX_ITEMS),
            "background": {"anyOf": [cited(json!({"type": "string", "maxLength": MAX_TEXT})), {"type": "null"}]},
        },
    })
}

/// Resolve a reply against the exact context prepared for that task. The
/// harness copies the hash from the MCP response, and only the store supplies
/// citation targets.
pub fn parse_summary_reply(value: Value, context: &AiContext) -> Result<ThreadSummary> {
    let reply: WireReply = serde_json::from_value(value).map_err(|_| invalid_reply())?;
    if reply.context_hash != format_context_hash(context.content_hash())
        || reply.bullets.len() > MAX_ITEMS
        || reply.open_questions.len() > MAX_ITEMS
        || reply.action_items.len() > MAX_ITEMS
    {
        return Err(invalid_reply());
    }
    let headline = checked_text(&reply.headline, MAX_HEADLINE)?;
    let bullets = reply
        .bullets
        .into_iter()
        .map(|bullet| cited_text(bullet, context, ContextRole::Thread))
        .collect::<Result<_>>()?;
    let open_questions = reply
        .open_questions
        .iter()
        .map(|text| checked_text(text, MAX_TEXT))
        .collect::<Result<_>>()?;
    let action_items = reply
        .action_items
        .into_iter()
        .map(|item| {
            Ok(SummaryActionItem {
                text: checked_text(&item.text, MAX_TEXT)?,
                owner_guess: item
                    .owner_guess
                    .as_deref()
                    .and_then(|text| checked_text(text, MAX_OWNER).ok()),
            })
        })
        .collect::<Result<_>>()?;
    let background = reply
        .background
        .and_then(|background| cited_text(background, context, ContextRole::Related).ok())
        .filter(|section| {
            !section.citations.is_empty() && section.text.unicode_sentences().nth(2).is_none()
        });
    Ok(ThreadSummary {
        headline,
        bullets,
        open_questions,
        action_items,
        background,
    })
}

fn cited_text(
    wire: WireCitedText,
    context: &AiContext,
    role: ContextRole,
) -> Result<CitedSummaryText> {
    let text = checked_text(&wire.text, MAX_TEXT)?;
    if wire.citations.len() > MAX_CITATIONS {
        return Err(invalid_reply());
    }
    let mut seen = HashSet::new();
    let citations = wire
        .citations
        .iter()
        .filter(|key| seen.insert(key.as_str()))
        .filter_map(|key| {
            context
                .items
                .iter()
                .find(|item| item.citation_key == *key && item.role == role)
        })
        .map(|item| SummaryCitation {
            citation_key: item.citation_key.clone(),
            message_id: fell_api::MessageId::new(item.message_id.as_str()),
            thread_id: fell_api::ThreadId::new(item.thread_id.as_str()),
        })
        .collect();
    Ok(CitedSummaryText { text, citations })
}

fn checked_text(text: &str, max_chars: usize) -> Result<String> {
    if text.chars().count() > max_chars {
        return Err(invalid_reply());
    }
    let joined = text.replace(['\n', '\r', '\t', '\u{0085}', '\u{2028}', '\u{2029}'], " ");
    let text = display_safe(&joined, false);
    let text = text.trim();
    if !text.chars().any(|ch| {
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
    Ok(text.to_owned())
}

fn invalid_reply() -> Error {
    Error::Invalid("Invalid thread summary reply".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BodyState, ContextItem, MessageId, ThreadId};

    fn reply(context: &AiContext) -> Value {
        json!({
            "context_hash": format_context_hash(context.content_hash()),
            "headline": "Lunch plans",
            "bullets": [
                {"text": "Ada suggested Tuesday.", "citations": ["fake", "m1", "m1", "m2"]},
                {"text": "The time is unclear.", "citations": ["m99", "m2"]},
            ],
            "open_questions": ["Where to meet?"],
            "action_items": [{"text": "Choose a place.", "owner_guess": "Ada"}],
            "background": {"text": "Lunch moved last week. The cafe was closed.", "citations": ["m1", "missing", "m2"]},
        })
    }

    fn item(key: &str, role: ContextRole) -> ContextItem {
        ContextItem {
            citation_key: key.into(),
            message_id: MessageId(format!("{key}@example.test")),
            thread_id: ThreadId(format!("thread-{key}")),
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

    fn context() -> AiContext {
        AiContext {
            items: vec![
                item("m1", ContextRole::Thread),
                item("m2", ContextRole::Related),
            ],
            ..AiContext::default()
        }
    }

    #[test]
    fn resolves_keys_preserves_uncited_bullets_and_limits_background_to_earlier_mail() {
        let context = context();
        let summary = parse_summary_reply(reply(&context), &context).unwrap();
        assert_eq!(summary.headline, "Lunch plans");
        assert_eq!(summary.bullets[0].citations.len(), 1);
        let citation = &summary.bullets[0].citations[0];
        assert_eq!(citation.citation_key, "m1");
        assert_eq!(citation.message_id.as_str(), "m1@example.test");
        assert_eq!(citation.thread_id.as_str(), "thread-m1");
        assert_eq!(summary.bullets[1].text, "The time is unclear.");
        assert!(summary.bullets[1].citations.is_empty());
        assert_eq!(summary.open_questions, ["Where to meet?"]);
        assert_eq!(summary.action_items[0].owner_guess.as_deref(), Some("Ada"));
        let background = summary.background.unwrap();
        assert_eq!(background.citations.len(), 1);
        assert_eq!(background.citations[0].citation_key, "m2");

        let mut thread_only = reply(&context);
        thread_only["background"]["citations"] = json!(["m1"]);
        let summary = parse_summary_reply(thread_only, &context).unwrap();
        assert!(summary.background.is_none());
    }

    #[test]
    fn rejects_changed_context_oversize_text_and_unknown_fields() {
        let context = context();
        let mut changed = context.clone();
        changed.items[0].message_id = MessageId("different@example.test".into());
        assert!(parse_summary_reply(reply(&context), &changed).is_err());
        let mut too_many = reply(&context);
        too_many["bullets"] = json!(vec![json!({"text": "Bullet", "citations": []}); 7]);
        assert!(parse_summary_reply(too_many, &context).is_err());
        let mut unsolicited = reply(&context);
        unsolicited["action_items"][0]["request_send"] = json!(true);
        assert!(parse_summary_reply(unsolicited, &context).is_err());
        let mut long = reply(&context);
        long["headline"] = json!("é".repeat(120));
        assert!(parse_summary_reply(long.clone(), &context).is_ok());
        long["headline"] = json!("é".repeat(121));
        assert!(parse_summary_reply(long, &context).is_err());
    }

    #[test]
    fn strips_invisible_controls_and_rejects_invisible_text() {
        let context = context();
        let mut raw = reply(&context);
        raw["headline"] = json!(" \u{202e}Lunch\nplans ");
        let summary = parse_summary_reply(raw.clone(), &context).unwrap();
        assert_eq!(summary.headline, "Lunch plans");
        raw["headline"] = json!("\u{200b}\u{2800}");
        assert!(parse_summary_reply(raw, &context).is_err());
    }

    #[test]
    fn retains_the_summary_when_optional_text_is_unusable() {
        let context = context();
        let mut raw = reply(&context);
        raw["action_items"][0]["owner_guess"] = json!(" \u{200b} ");
        raw["background"]["text"] = json!("First update.\nSecond update.\nThird update.");
        let summary = parse_summary_reply(raw, &context).unwrap();
        assert_eq!(summary.headline, "Lunch plans");
        assert_eq!(summary.action_items[0].text, "Choose a place.");
        assert_eq!(summary.action_items[0].owner_guess, None);
        assert!(summary.background.is_none());
    }
}
