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
    let (rows, root_thread) = match fell_tool(preset, server, call) {
        Some("search") => ("hits", false),
        Some("list_threads") => ("threads", false),
        Some("read_thread") => ("messages", true),
        Some("get_thread_context") => ("items", true),
        _ => return Vec::new(),
    };

    let parsed;
    let output = if let Some(raw) = &call.raw_output
        && !call.truncated.raw_output
    {
        if let Some(text) = raw.as_str() {
            parsed = serde_json::from_str(text).ok();
            parsed.as_ref()
        } else {
            Some(raw)
        }
    } else if !call.truncated.content {
        parsed = serde_json::from_str(&call.content).ok();
        parsed.as_ref()
    } else {
        None
    };
    let Some(output) = output else {
        return Vec::new();
    };
    let result = if output["jsonrpc"] == "2.0" {
        &output["result"]
    } else {
        output
    };
    if result["isError"] == true {
        return Vec::new();
    }
    let unwrapped;
    let body = if let Some(content) = result.get("content") {
        let Some([text]) = content.as_array().map(Vec::as_slice) else {
            return Vec::new();
        };
        let Some(text) = text["text"].as_str().filter(|_| text["type"] == "text") else {
            return Vec::new();
        };
        let Ok(value) = serde_json::from_str(text) else {
            return Vec::new();
        };
        unwrapped = value;
        &unwrapped
    } else {
        result
    };
    let Some(rows) = body[rows].as_array() else {
        return Vec::new();
    };
    let mut citations = Vec::new();
    if root_thread && let Some(id) = id_field(body, "thread_id") {
        citations.push(MailCitation::Thread(id.to_owned()));
    }
    for row in rows.iter().take(64) {
        if let Some(id) = id_field(row, "message_id") {
            citations.push(MailCitation::Message(id.to_owned()));
        }
        if let Some(id) = id_field(row, "thread_id") {
            citations.push(MailCitation::Thread(id.to_owned()));
        }
    }
    citations
}

fn id_field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body[key].as_str().filter(|id| valid_id(id))
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 512 && id.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Ranges include the brackets so the rendered label and selections can
/// keep the original spelling of a citation.
pub fn mail_citation_tags(text: &str) -> impl Iterator<Item = (Range<usize>, MailCitation)> + '_ {
    text.match_indices('[').filter_map(|(start, _)| {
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
        Some((start..start + end + 4, citation))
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
        call.status = ToolStatus::Failed;
        assert!(offered_mail_citations(&preset, server, &call).is_empty());
    }
}
