use std::io;

use agent_client_protocol::v1::schema as wire;
use serde_json::Value;

use super::{LABEL_LIMIT, TEXT_LIMIT, capped, valid_id};
use crate::{
    McpSource, McpTool, ToolCallDelta, ToolCallInfo, ToolKind, ToolStatus, ToolTruncation,
};

const JSON_LIMIT: usize = 64 * 1024;

pub(super) fn tool_call(call: wire::ToolCall) -> ToolCallInfo {
    let mcp_tool = mcp_tool(call.meta.as_ref(), call.name.as_deref());
    let mut truncated = ToolTruncation::default();
    ToolCallInfo {
        id: call.tool_call_id.0.to_string(),
        title: capped(call.title, LABEL_LIMIT),
        kind: tool_kind(call.kind),
        status: tool_status(call.status),
        raw_input: bounded_json(call.raw_input, &mut truncated.input),
        raw_output: bounded_json(call.raw_output, &mut truncated.raw_output),
        content: tool_content(call.content, &mut truncated.content),
        truncated,
        mcp_tool,
    }
}

pub(super) fn tool_update(update: wire::ToolCallUpdate) -> ToolCallDelta {
    let fields = update.fields;
    let mcp_tool = mcp_tool(update.meta.as_ref(), fields.name.as_deref());
    let mut truncated = ToolTruncation::default();
    ToolCallDelta {
        id: update.tool_call_id.0.to_string(),
        title: fields.title.map(|title| capped(title, LABEL_LIMIT)),
        kind: fields.kind.map(tool_kind),
        status: fields.status.map(tool_status),
        raw_input: bounded_json(fields.raw_input, &mut truncated.input),
        raw_output: bounded_json(fields.raw_output, &mut truncated.raw_output),
        content: fields
            .content
            .map(|content| tool_content(content, &mut truncated.content)),
        truncated,
        mcp_tool,
    }
}

fn tool_kind(kind: wire::ToolKind) -> ToolKind {
    match kind {
        wire::ToolKind::Read => ToolKind::Read,
        wire::ToolKind::Edit => ToolKind::Edit,
        wire::ToolKind::Delete => ToolKind::Delete,
        wire::ToolKind::Move => ToolKind::Move,
        wire::ToolKind::Search => ToolKind::Search,
        wire::ToolKind::Execute => ToolKind::Execute,
        wire::ToolKind::Think => ToolKind::Think,
        wire::ToolKind::Fetch => ToolKind::Fetch,
        wire::ToolKind::SwitchMode => ToolKind::SwitchMode,
        _ => ToolKind::Other,
    }
}

fn tool_status(status: wire::ToolCallStatus) -> ToolStatus {
    match status {
        wire::ToolCallStatus::InProgress => ToolStatus::InProgress,
        wire::ToolCallStatus::Completed => ToolStatus::Completed,
        wire::ToolCallStatus::Failed => ToolStatus::Failed,
        _ => ToolStatus::Pending,
    }
}

fn tool_content(content: Vec<wire::ToolCallContent>, truncated: &mut bool) -> String {
    let mut text = String::new();
    for block in &content {
        let (heading, body) = match block {
            wire::ToolCallContent::Content(part)
                if let wire::ContentBlock::Text(part) = &part.content =>
            {
                (None, part.text.as_str())
            }
            wire::ToolCallContent::Diff(diff) => {
                // Show the resulting text without running a diff algorithm on
                // potentially large, harness-supplied inputs.
                *truncated |= diff.old_text.as_ref().is_some_and(|old| !old.is_empty());
                (
                    Some(format!("diff of {}\n", diff.path.display())),
                    diff.new_text.as_str(),
                )
            }
            wire::ToolCallContent::Terminal(_) => (None, "terminal output"),
            _ => {
                *truncated = true;
                continue;
            }
        };
        let separator = if text.is_empty() { "" } else { "\n" };
        if !append_content(&mut text, separator)
            || !append_content(&mut text, heading.as_deref().unwrap_or_default())
            || !append_content(&mut text, body)
        {
            *truncated = true;
            break;
        }
    }
    text
}

fn append_content(text: &mut String, part: &str) -> bool {
    let end = part.floor_char_boundary(TEXT_LIMIT - text.len());
    text.push_str(&part[..end]);
    end == part.len()
}

fn mcp_tool(meta: Option<&wire::Meta>, name: Option<&str>) -> Option<McpTool> {
    let extract_meta = || {
        let mcp = meta?.get("gemini-cli")?.get("mcp")?;
        Some((
            McpSource::Meta,
            mcp.get("server_name")?.as_str()?,
            mcp.get("tool_name")?.as_str()?,
        ))
    };
    let (source, server, tool) = extract_meta().or_else(|| {
        let (server, tool) = name?.strip_prefix("mcp__")?.split_once("__")?;
        Some((McpSource::Name, server, tool))
    })?;
    (valid_id(server) && valid_id(tool)).then(|| McpTool {
        server: server.to_owned(),
        tool: tool.to_owned(),
        source,
    })
}

fn bounded_json(value: Option<Value>, truncated: &mut bool) -> Option<Value> {
    struct Preview(Vec<u8>);
    impl io::Write for Preview {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let count = bytes.len().min(JSON_LIMIT - self.0.len());
            if count == 0 && !bytes.is_empty() {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            self.0.extend_from_slice(&bytes[..count]);
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    value.map(|value| {
        let mut preview = Preview(Vec::new());
        if serde_json::to_writer(&mut preview, &value).is_ok() {
            value
        } else {
            *truncated = true;
            let preview = match String::from_utf8(preview.0) {
                Ok(text) => text,
                Err(error) => {
                    let valid = error.utf8_error().valid_up_to();
                    let mut bytes = error.into_bytes();
                    bytes.truncate(valid);
                    String::from_utf8(bytes).expect("valid UTF-8 prefix")
                }
            };
            Value::String(preview)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_tool_name_with_a_per_session_fell_server() {
        let tool = mcp_tool(None, Some("mcp__fell_ab1234567890cdef__archive")).unwrap();
        assert_eq!(tool.server, "fell_ab1234567890cdef");
        assert_eq!(tool.tool, "archive");
        assert_eq!(tool.source, McpSource::Name);
    }
}
