//! Shared AI feature and harness metadata.

use crate::{MessageId, ThreadId};

/// An account-scoped target resolved from a key in the task's input context.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SummaryCitation {
    pub citation_key: String,
    pub message_id: MessageId,
    pub thread_id: ThreadId,
}

/// Model-generated text with its resolved citations. An empty citation list
/// means the text is uncited.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CitedSummaryText {
    pub text: String,
    pub citations: Vec<SummaryCitation>,
}

#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SummaryActionItem {
    pub text: String,
    /// A model's guess from the mail. `None` means the owner is unclear.
    pub owner_guess: Option<String>,
}

/// AI-generated, untrusted text. Keep it out of diagnostic output.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ThreadSummary {
    pub headline: String,
    pub bullets: Vec<CitedSummaryText>,
    pub open_questions: Vec<String>,
    pub action_items: Vec<SummaryActionItem>,
    pub background: Option<CitedSummaryText>,
}

impl std::fmt::Debug for ThreadSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadSummary").finish_non_exhaustive()
    }
}

/// A validated, locally saved summary and the context it was generated from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedThreadSummary {
    pub context_hash: [u8; 32],
    pub harness_id: String,
    pub generated_unix: i64,
    pub summary: ThreadSummary,
}

impl CachedThreadSummary {
    /// Compare with a fresh context. The saved text and citation targets stay
    /// available even when the context has changed.
    pub fn is_stale(&self, current_context_hash: [u8; 32]) -> bool {
        self.context_hash != current_context_hash
    }
}

/// A local summary compared to the mailbox context available now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadSummaryStatus {
    pub cached: CachedThreadSummary,
    pub stale: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum AiFeature {
    Summary,
    Ask,
    Triage,
    PlainEnglishSearch,
    DraftAssist,
}

impl AiFeature {
    pub const ALL: [Self; 5] = [
        Self::Summary,
        Self::Ask,
        Self::Triage,
        Self::PlainEnglishSearch,
        Self::DraftAssist,
    ];

    /// Stable key used for per-feature policy.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::Ask => "ask",
            Self::Triage => "triage",
            Self::PlainEnglishSearch => "plain_english_search",
            Self::DraftAssist => "draft_assist",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Locality {
    /// The user declares that this harness runs a local model.
    Local,
    #[default]
    Remote,
}

/// The grammar used for preset and custom harness IDs in `agents.toml`.
pub fn valid_harness_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriageCategory {
    People,
    Work,
    Finance,
    Travel,
    Orders,
    Newsletters,
    Notifications,
    Other,
}

impl TriageCategory {
    pub const ALL: [Self; 8] = [
        Self::People,
        Self::Work,
        Self::Finance,
        Self::Travel,
        Self::Orders,
        Self::Newsletters,
        Self::Notifications,
        Self::Other,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::People => "people",
            Self::Work => "work",
            Self::Finance => "finance",
            Self::Travel => "travel",
            Self::Orders => "orders",
            Self::Newsletters => "newsletters",
            Self::Notifications => "notifications",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriagePriority {
    Urgent,
    Normal,
    Low,
}

impl TriagePriority {
    pub const ALL: [Self; 3] = [Self::Urgent, Self::Normal, Self::Low];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Urgent => "urgent",
            Self::Normal => "normal",
            Self::Low => "low",
        }
    }
}

/// Controls and selectors needed to shape ordinary text in some scripts and emoji.
pub fn is_text_shaping_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{180b}'..='\u{180d}'
            | '\u{180f}'
            | '\u{200c}'
            | '\u{200d}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{e0100}'..='\u{e01ef}'
    )
}
