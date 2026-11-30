use std::io;

use agent_client_protocol::v1::schema as wire;
use serde_json::Value;

use super::{LABEL_LIMIT, TEXT_LIMIT, capped, valid_id};
use crate::{ToolCallDelta, ToolCallInfo, ToolKind, ToolStatus};

const JSON_LIMIT: usize = 32 * 1024;

pub(super) fn tool_call(call: wire::ToolCall) -> ToolCallInfo {
    let mcp_tool = mcp_tool(call.meta.as_ref(), call.name.as_deref(), Some(&call.title));
    ToolCallInfo {
        id: call.tool_call_id.0.to_string(),
        title: capped(call.title, LABEL_LIMIT),
        kind: tool_kind(call.kind),
        status: tool_status(call.status),
        raw_input: bounded_json(call.raw_input),
        raw_output: bounded_json(call.raw_output),
        content: tool_content(call.content),
        mcp_tool,
    }
}

pub(super) fn tool_update(update: wire::ToolCallUpdate) -> ToolCallDelta {
    let fields = update.fields;
    let mcp_tool = mcp_tool(
        update.meta.as_ref(),
        fields.name.as_deref(),
        fields.title.as_deref(),
    );
    ToolCallDelta {
        id: update.tool_call_id.0.to_string(),
        title: fields.title.map(|title| capped(title, LABEL_LIMIT)),
        kind: fields.kind.map(tool_kind),
        status: fields.status.map(tool_status),
        raw_input: bounded_json(fields.raw_input),
        raw_output: bounded_json(fields.raw_output),
        content: fields.content.map(tool_content),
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

fn tool_content(content: Vec<wire::ToolCallContent>) -> String {
    let mut text = String::new();
    for part in content {
        if let wire::ToolCallContent::Content(part) = part
            && let wire::ContentBlock::Text(part) = part.content
        {
            if !text.is_empty() {
                text.push('\n');
            }
            let remaining = TEXT_LIMIT - text.len();
            text.push_str(&part.text[..part.text.floor_char_boundary(remaining)]);
            if part.text.len() >= remaining {
                break;
            }
        }
    }
    text
}

fn mcp_tool(
    meta: Option<&wire::Meta>,
    name: Option<&str>,
    title: Option<&str>,
) -> Option<(String, String)> {
    let extract_meta = || {
        let mcp = meta?.get("gemini-cli")?.get("mcp")?;
        Some((
            mcp.get("server_name")?.as_str()?,
            mcp.get("tool_name")?.as_str()?,
        ))
    };
    let (server, tool) = extract_meta().or_else(|| {
        [name, title]
            .into_iter()
            .flatten()
            .find_map(|name| name.strip_prefix("mcp__")?.split_once("__"))
    })?;
    (valid_id(server) && valid_id(tool)).then(|| (server.to_owned(), tool.to_owned()))
}

fn bounded_json(value: Option<Value>) -> Option<Value> {
    // Measure serialized JSON without allocating a second copy of the payload.
    struct Budget(usize);
    impl io::Write for Budget {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or(io::ErrorKind::FileTooLarge)?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    value.map(|value| {
        if serde_json::to_writer(Budget(JSON_LIMIT), &value).is_ok() {
            value
        } else {
            Value::Null
        }
    })
}
