use crate::{HarnessId, McpSource, ToolCallInfo};

/// Tool names served by fell-mcp. Its protocol tests check this against tools/list
/// with every scope enabled.
pub const FELL_MCP_TOOLS: &[&str] = &[
    "annotate_thread",
    "archive",
    "create_draft",
    "edit_draft",
    "get_compose_context",
    "get_draft",
    "get_thread_context",
    "label",
    "list_drafts",
    "list_folders",
    "list_labels",
    "list_threads",
    "mark_read",
    "mark_unread",
    "move",
    "read_thread",
    "replace_draft_body",
    "request_send",
    "search",
    "snooze",
    "star",
    "undo",
    "unsnooze",
];

/// Recognize a Fell tool from a preset's verified ACP identity fields.
/// `server` is this session's own MCP server name ([crate::AcpHost::fell_server]),
/// random per session, so only a call that names it exactly is Fell's.
pub fn fell_tool(preset: &HarnessId, server: &str, call: &ToolCallInfo) -> Option<&'static str> {
    let mcp = call.mcp_tool.as_ref()?;
    if mcp.server != server
        || !matches!(
            (preset, mcp.source),
            // Gemini CLI reports a trimmed server name, so a user-config
            // server keyed "fell " would read as Fell's; it gets cards.
            (HarnessId::ClaudeCode, McpSource::Name)
        )
    {
        return None;
    }
    FELL_MCP_TOOLS
        .iter()
        .copied()
        .find(|tool| *tool == mcp.tool)
}
