use std::ops::Range;

use serde_json::Value;

use crate::{HarnessId, ToolCallInfo, ToolStatus, fell_tool};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MailCitation {
    Message(String),
    Thread(String),
}

/// Extract the identifiers offered in a successful, verified Fell tool result.
/// The caller supplies the MCP name assigned to the current session. Check the
/// resulting IDs in the user's mailbox before offering navigation.
pub fn offered_mail_citations(
    preset: &HarnessId,
    server: &str,
    call: &ToolCallInfo,
) -> Vec<MailCitation> {
    if server.is_empty() || call.status != ToolStatus::Completed {
        return Vec::new();
    }
    let (list, root_thread) = match fell_tool(preset, server, call) {
        Some("search") => ("hits", false),
        Some("list_threads") => ("threads", false),
        Some("read_thread") => ("messages", true),
        Some("get_thread_context") => ("items", true),
        _ => return Vec::new(),
    };
    let parse = |value: &Value| result_citations(value, list, root_thread);
    if let Some(raw) = &call.raw_output
        && !call.truncated.raw_output
    {
        let result = if let Some(text) = raw.as_str() {
            serde_json::from_str(text).ok().as_ref().and_then(parse)
        } else {
            parse(raw)
        };
        if let Some(citations) = result {
            return citations;
        }
    }
    if !call.truncated.content
        && let Ok(value) = serde_json::from_str(&call.content)
    {
        return parse(&value).unwrap_or_default();
    }
    Vec::new()
}

/// An explicit tool error returns an empty list and ends the search for output.
fn result_citations(output: &Value, list: &str, root_thread: bool) -> Option<Vec<MailCitation>> {
    let result = if output["jsonrpc"] == "2.0" {
        if output.get("error").is_some() {
            return Some(Vec::new());
        }
        output.get("result")?
    } else {
        output
    };
    if result["isError"] == true {
        return Some(Vec::new());
    }
    let unwrapped;
    let content = result
        .get("content")
        .or_else(|| result.is_array().then_some(result));
    let body = if let Some(content) = content {
        let [text] = content.as_array()?.as_slice() else {
            return None;
        };
        let text = text["text"].as_str().filter(|_| text["type"] == "text")?;
        unwrapped = serde_json::from_str(text).ok()?;
        &unwrapped
    } else {
        result
    };
    let rows = body[list].as_array()?;
    let mut citations = Vec::new();
    if root_thread && let Some(id) = id_field(body, "thread_id") {
        citations.push(MailCitation::Thread(id.to_owned()));
    }
    // read_thread returns older mail first. The context tool starts with
    // the newest messages, and both list tools return one bounded page.
    let start = if list == "messages" {
        rows.len().saturating_sub(64)
    } else {
        0
    };
    for row in rows.iter().skip(start).take(64) {
        if let Some(id) = id_field(row, "message_id") {
            citations.push(MailCitation::Message(id.to_owned()));
        }
        if let Some(id) = id_field(row, "thread_id") {
            citations.push(MailCitation::Thread(id.to_owned()));
        }
    }
    Some(citations)
}

fn id_field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body[key]
        .as_str()
        .filter(|id| valid_id(id) && !session_alias(id))
}

/// An MCP alias is scoped to the MCP process that issued it.
fn session_alias(id: &str) -> bool {
    id.strip_prefix("fellid:")
        .is_some_and(|hex| hex.len() == 32 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 512 && id.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Return non-overlapping ranges that cover the original citation text.
pub fn mail_citation_tags(text: &str) -> impl Iterator<Item = (Range<usize>, MailCitation)> + '_ {
    let mut previous_end = 0;
    text.match_indices('[').filter_map(move |(start, _)| {
        if start < previous_end {
            return None;
        }
        let rest = text.get(start + 1..)?;
        let id = rest
            .strip_prefix("m:")
            .or_else(|| rest.strip_prefix("t:"))?;
        // A message ID can end with a bracketed domain literal.
        let mut depth = 0;
        let end = id.bytes().take(513).enumerate().find_map(|(at, byte)| {
            match byte {
                b'[' => depth += 1,
                b']' if depth == 0 => return Some(at),
                b']' => depth -= 1,
                _ => {}
            }
            None
        })?;
        let token = id.get(..end).filter(|id| valid_id(id))?.to_owned();
        let citation = if rest.starts_with("m:") {
            MailCitation::Message(token)
        } else {
            MailCitation::Thread(token)
        };
        previous_end = start + end + 4;
        Some((start..previous_end, citation))
    })
}

#[cfg(test)]
mod tests {
    use crate::{McpSource, McpTool, ToolKind};
    use serde_json::json;

    use super::*;

    #[test]
    fn citation_ranges_keep_the_original_text() {
        let text = "Read [m:note@[192.0.2.4]] and [t:proton:abc] before [m:two words].";
        let tags: Vec<_> = mail_citation_tags(text).collect();
        assert_eq!(tags.len(), 2);
        assert_eq!(&text[tags[0].0.clone()], "[m:note@[192.0.2.4]]");
        assert_eq!(&text[tags[1].0.clone()], "[t:proton:abc]");
        assert_eq!(tags[0].1, MailCitation::Message("note@[192.0.2.4]".into()));
    }

    #[test]
    fn nested_tags_are_part_of_the_outer_id() {
        let text = "[m:a[t:b]@x] and [t:another]";
        let tags: Vec<_> = mail_citation_tags(text).collect();
        assert_eq!(
            tags,
            [
                (0..12, MailCitation::Message("a[t:b]@x".into())),
                (17..28, MailCitation::Thread("another".into())),
            ]
        );
    }

    #[test]
    fn read_thread_offers_the_newest_messages_and_skips_session_aliases() {
        let mut messages: Vec<_> = (0..65)
            .map(|index| json!({"message_id": format!("{index}@x")}))
            .collect();
        messages.push(json!({"message_id": "fellid:0123456789abcdef0123456789abcdef"}));
        let value = json!({"thread_id":"thread@x", "messages":messages});
        let citations = result_citations(&value, "messages", true).unwrap();
        assert_eq!(citations.len(), 64);
        assert_eq!(citations[0], MailCitation::Thread("thread@x".into()));
        assert_eq!(citations[1], MailCitation::Message("2@x".into()));
        assert_eq!(
            citations.last(),
            Some(&MailCitation::Message("64@x".into()))
        );
    }

    #[test]
    fn only_verified_results_offer_ids_and_only_from_structured_fields() {
        let response = json!({
            "thread_id": "root@x",
            "messages": [
                {"message_id": "root@x", "body": {
                    "untrusted_email_content": {"message_id": "fake@x", "text": "[m:fake@x]"}
                }}
            ]
        });
        let mut call = ToolCallInfo {
            id: "one".into(),
            title: "Read thread".into(),
            kind: ToolKind::Read,
            status: ToolStatus::Completed,
            raw_input: None,
            raw_output: Some(json!({
                "content": [{"type":"text", "text": response.to_string()}],
                "isError": false,
            })),
            content: String::new(),
            truncated: Default::default(),
            mcp_tool: Some(McpTool {
                server: "fell_0123456789abcdef".into(),
                tool: "read_thread".into(),
                source: McpSource::Name,
            }),
        };
        let preset = HarnessId::ClaudeCode;
        let server = "fell_0123456789abcdef";
        assert!(offered_mail_citations(&preset, "different", &call).is_empty());
        assert_eq!(
            offered_mail_citations(&preset, server, &call),
            [
                MailCitation::Thread("root@x".into()),
                MailCitation::Message("root@x".into())
            ],
        );
        call.truncated.raw_output = true;
        assert!(offered_mail_citations(&preset, server, &call).is_empty());
        call.truncated.raw_output = false;
        call.content = response.to_string();
        call.raw_output = Some(json!("unexpected output"));
        assert_eq!(offered_mail_citations(&preset, server, &call).len(), 2);
        call.raw_output = Some(json!({
            "jsonrpc": "2.0",
            "result": { "isError": true }
        }));
        assert!(offered_mail_citations(&preset, server, &call).is_empty());
        call.raw_output = None;
        call.status = ToolStatus::Failed;
        assert!(offered_mail_citations(&preset, server, &call).is_empty());
    }
}
