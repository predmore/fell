use std::collections::VecDeque;
use std::mem::size_of;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use futures::{Stream, task::AtomicWaker};
use serde_json::Value;

use crate::{HostEvent, McpTool, ToolCallInfo, TurnEndReason};

const BYTE_LIMIT: usize = 32 * 1024 * 1024;
const COALESCE_AT: usize = 256;
const CHUNK_LIMIT: usize = 64 * 1024;

/// A stream of events from an ACP host.
pub struct HostEvents(Arc<Channel>);

#[derive(Clone)]
pub(crate) struct EventSender(Arc<Sender>);

struct Sender {
    channel: Arc<Channel>,
}

#[derive(Default)]
struct Channel {
    queue: Mutex<Queue>,
    waker: AtomicWaker,
}

#[derive(Default)]
struct Queue {
    events: VecDeque<(HostEvent, usize)>,
    bytes: usize,
    sender_closed: bool,
    receiver_closed: bool,
}

pub(crate) fn channel() -> (EventSender, HostEvents) {
    let channel = Arc::new(Channel::default());
    (
        EventSender(Arc::new(Sender {
            channel: channel.clone(),
        })),
        HostEvents(channel),
    )
}

impl EventSender {
    pub(crate) fn send(&self, event: HostEvent) -> bool {
        self.push(event, false)
    }

    // Locally generated completion events must still arrive after overflow.
    pub(crate) fn send_terminal(&self, event: HostEvent) {
        self.push(event, true);
    }

    fn push(&self, event: HostEvent, terminal: bool) -> bool {
        let bytes = size_of::<(HostEvent, usize)>() + heap_bytes(&event);
        let channel = &self.0.channel;
        let mut queue = channel.queue.lock().unwrap();
        let available = BYTE_LIMIT.saturating_sub(queue.bytes);
        if queue.receiver_closed {
            return false;
        }
        if queue.events.len() >= COALESCE_AT
            && let Some((last, last_bytes)) = queue.events.back_mut()
            && let Some(growth) = coalesce(last, &event, available)
        {
            *last_bytes += growth;
            queue.bytes += growth;
        } else {
            if !terminal && bytes > available {
                return false;
            }
            queue.events.push_back((event, bytes));
            queue.bytes += bytes;
        }
        drop(queue);
        channel.waker.wake();
        true
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        self.channel.queue.lock().unwrap().sender_closed = true;
        self.channel.waker.wake();
    }
}

impl Stream for HostEvents {
    type Item = HostEvent;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<HostEvent>> {
        let channel = &self.0;
        channel.waker.register(cx.waker());
        let mut queue = channel.queue.lock().unwrap();
        if let Some((event, bytes)) = queue.events.pop_front() {
            queue.bytes -= bytes;
            Poll::Ready(Some(event))
        } else if queue.sender_closed {
            Poll::Ready(None)
        } else {
            Poll::Pending
        }
    }
}

impl Drop for HostEvents {
    fn drop(&mut self) {
        let mut queue = self.0.queue.lock().unwrap();
        queue.receiver_closed = true;
        queue.events.clear();
        queue.bytes = 0;
    }
}

fn coalesce(last: &mut HostEvent, next: &HostEvent, available: usize) -> Option<usize> {
    match (last, next) {
        (
            HostEvent::MessageChunk { turn, text },
            HostEvent::MessageChunk {
                turn: other,
                text: more,
            },
        )
        | (
            HostEvent::ThoughtChunk { turn, text },
            HostEvent::ThoughtChunk {
                turn: other,
                text: more,
            },
        ) if turn == other && text.len() + more.len() <= CHUNK_LIMIT => {
            let old = text.capacity();
            let needed = text.len() + more.len();
            if needed > old {
                if needed - old > available {
                    return None;
                }
                let capacity = (old * 2).min(CHUNK_LIMIT).min(old + available).max(needed);
                text.reserve_exact(capacity - text.len());
            }
            text.push_str(more);
            Some(text.capacity() - old)
        }
        _ => None,
    }
}

fn heap_bytes(event: &HostEvent) -> usize {
    let opt = |text: &Option<String>| text.as_ref().map_or(0, String::capacity);
    let modes = |modes: &Vec<crate::Mode>| {
        modes.capacity() * size_of::<crate::Mode>()
            + modes
                .iter()
                .map(|m| m.id.0.capacity() + m.name.capacity() + opt(&m.description))
                .sum::<usize>()
    };
    let auth = |methods: &Vec<crate::AuthMethod>| {
        methods.capacity() * size_of::<crate::AuthMethod>()
            + methods
                .iter()
                .map(|m| m.id.capacity() + m.name.capacity() + opt(&m.description))
                .sum::<usize>()
    };
    match event {
        HostEvent::Initialized {
            agent_name,
            agent_version,
            auth_methods,
        } => opt(agent_name) + opt(agent_version) + auth(auth_methods),
        HostEvent::Started {
            agent_name,
            agent_version,
            modes: available,
            current_mode,
        } => {
            opt(agent_name)
                + opt(agent_version)
                + modes(available)
                + current_mode.as_ref().map_or(0, |m| m.0.capacity())
        }
        HostEvent::NeedsAuth { methods } => auth(methods),
        HostEvent::IgnoredEnvironment { name } => name.capacity(),
        HostEvent::MessageChunk { text, .. } | HostEvent::ThoughtChunk { text, .. } => {
            text.capacity()
        }
        HostEvent::ToolCall(tool) => tool_bytes(tool),
        HostEvent::ToolCallUpdate(update) => {
            update.id.capacity()
                + opt(&update.title)
                + opt(&update.content)
                + details_bytes(&update.raw_input, &update.raw_output, &update.mcp_tool)
        }
        HostEvent::Plan(entries) => {
            entries.capacity() * size_of::<crate::PlanEntry>()
                + entries
                    .iter()
                    .map(|entry| entry.content.capacity())
                    .sum::<usize>()
        }
        HostEvent::Permission {
            tool_call, options, ..
        } => {
            tool_bytes(tool_call)
                + options.capacity() * size_of::<crate::PermissionOption>()
                + options
                    .iter()
                    .map(|o| o.id.0.capacity() + o.name.capacity())
                    .sum::<usize>()
        }
        HostEvent::ModeChanged { mode } => mode.0.capacity(),
        HostEvent::TurnEnded {
            reason: TurnEndReason::Error(error),
            ..
        } => error.capacity(),
        HostEvent::Exited { stderr_tail, .. } => stderr_tail.capacity(),
        HostEvent::Error(crate::HostError::Protocol(error)) => error.capacity(),
        _ => 0,
    }
}

fn tool_bytes(tool: &ToolCallInfo) -> usize {
    tool.id.capacity()
        + tool.title.capacity()
        + tool.content.capacity()
        + details_bytes(&tool.raw_input, &tool.raw_output, &tool.mcp_tool)
}

fn details_bytes(input: &Option<Value>, output: &Option<Value>, mcp: &Option<McpTool>) -> usize {
    input.as_ref().map_or(0, json_bytes)
        + output.as_ref().map_or(0, json_bytes)
        + mcp
            .as_ref()
            .map_or(0, |m| m.server.capacity() + m.tool.capacity())
}

fn json_bytes(value: &Value) -> usize {
    match value {
        Value::String(text) => text.capacity(),
        Value::Array(items) => {
            items.capacity() * size_of::<Value>() + items.iter().map(json_bytes).sum::<usize>()
        }
        Value::Object(items) => items
            .iter()
            .map(|(key, value)| {
                // Include space for the map's entries and links in the estimate.
                2 * size_of::<(String, Value)>() + key.capacity() + json_bytes(value)
            })
            .sum(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use futures::StreamExt;

    use super::*;
    use crate::TurnId;

    #[test]
    fn enforces_a_byte_limit_and_releases_budget_when_read() {
        let (sender, mut events) = channel();
        let event = || HostEvent::MessageChunk {
            turn: TurnId(1),
            text: "a".repeat(CHUNK_LIMIT),
        };
        let count = BYTE_LIMIT / (CHUNK_LIMIT + size_of::<(HostEvent, usize)>());
        for _ in 0..count {
            assert!(sender.send(event()));
        }
        assert!(!sender.send(event()));
        assert!(async_io::block_on(events.next()).is_some());
        assert!(sender.send(event()));
        sender.send_terminal(HostEvent::TurnEnded {
            turn: TurnId(1),
            reason: TurnEndReason::Cancelled,
        });
        drop(sender);
        let remaining: Vec<_> = async_io::block_on(events.collect());
        assert_eq!(remaining.len(), count + 1);
        assert!(matches!(
            remaining.last(),
            Some(HostEvent::TurnEnded { .. })
        ));
    }
}
