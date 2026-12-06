//! The thread's message rows and participant summary, independent of layout.

use std::collections::HashSet;
use std::ops::Range;

use crate::present::{ConvMessage, display_name, display_safe};

/// Keep one slot per message so scroll and selection locations use the
/// same indexes whether a run is folded or open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MessageRow {
    Expanded,
    Collapsed,
    Earlier(usize),
    Hidden,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ThreadFolds {
    revealed: HashSet<String>,
}

impl ThreadFolds {
    pub fn rows(&self, messages: &[ConvMessage]) -> Vec<MessageRow> {
        let mut rows: Vec<_> = messages
            .iter()
            .map(|m| {
                if m.expanded {
                    MessageRow::Expanded
                } else {
                    MessageRow::Collapsed
                }
            })
            .collect();
        let eligible = |m: &ConvMessage| !m.expanded && !self.revealed.contains(&m.id);
        let mut start = 0;
        for run in messages.chunk_by(|a, b| eligible(a) && eligible(b)) {
            let end = start + run.len();
            if run.len() > 4 {
                rows[start + 1] = MessageRow::Earlier(run.len() - 3);
                rows[start + 2..end - 2].fill(MessageRow::Hidden);
            }
            start = end;
        }
        rows
    }

    pub fn reveal(&mut self, messages: &[ConvMessage], run: Range<usize>) {
        self.revealed
            .extend(messages[run].iter().map(|message| message.id.clone()));
    }

    pub fn refold(&mut self, messages: &[ConvMessage], index: usize) -> bool {
        let start = messages[..index]
            .iter()
            .rposition(|message| message.expanded)
            .map_or(0, |previous| previous + 1);
        let end = index + messages[index..].iter().take_while(|m| !m.expanded).count();
        let run = &messages[start..end];
        if run.len() <= 4
            || !run
                .iter()
                .any(|message| self.revealed.contains(&message.id))
        {
            return false;
        }
        for message in run {
            self.revealed.remove(&message.id);
        }
        true
    }

    pub fn reset(&mut self) -> bool {
        let changed = !self.revealed.is_empty();
        self.revealed.clear();
        changed
    }
}

pub(crate) fn visible_slot(rows: &[MessageRow], mut index: usize) -> usize {
    while rows.get(index) == Some(&MessageRow::Hidden) {
        index -= 1;
    }
    index
}

pub(crate) fn earlier_run(rows: &[MessageRow], index: usize) -> Option<Range<usize>> {
    let start = visible_slot(rows, index);
    match rows.get(start)? {
        MessageRow::Earlier(count) => Some(start..start + count),
        _ => None,
    }
}

pub(crate) struct ThreadParticipants {
    count: usize,
    names: Vec<String>,
}

impl ThreadParticipants {
    pub fn new(messages: &[ConvMessage], me: &str) -> Option<Self> {
        if messages.len() < 2 {
            return None;
        }
        let mut seen = HashSet::new();
        let names = messages
            .iter()
            .filter(|message| seen.insert(message.email.to_ascii_lowercase()))
            .map(|message| display_safe(&display_name(&message.sender_name, &message.email, me)))
            .filter(|name| !name.is_empty())
            .collect();
        Some(Self {
            count: messages.len(),
            names,
        })
    }

    pub fn fit<T>(&self, mut fits: impl FnMut(&str) -> Option<T>) -> Option<T> {
        let count = format!("{} messages", self.count);
        let mut best = fits(&count);
        let mut prefix = count + " · ";
        if !self.names.is_empty() {
            best = fits(&format!("{prefix}+{}", self.names.len())).or(best);
        }
        for (index, name) in self.names.iter().enumerate() {
            if index > 0 {
                prefix.push_str(", ");
            }
            prefix.push_str(name);
            let remaining = self.names.len() - index - 1;
            let candidate = if remaining > 0 {
                fits(&format!("{prefix} +{remaining}"))
            } else {
                fits(&prefix)
            };
            if candidate.is_none() && fits(&prefix).is_none() {
                break;
            }
            best = candidate.or(best);
        }
        best
    }
}
