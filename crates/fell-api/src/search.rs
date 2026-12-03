//! Ranked search results and on-demand preview and completion reads.

use crate::ai::{TriageCategory, TriagePriority};
use crate::mailbox::{LabelSummary, ListScope, Person};
use crate::{AccountId, ApiError, AtState, MessageId, ThreadId};

/// Character limit for free text in a translated search plan.
pub const MAX_QUERY_TEXT_CHARS: usize = 4096;

/// Blocking search reads. Ranking, excerpts, and locations can run on the
/// same lane, with the caller checking whether it still needs each result.
pub trait Search {
    fn search(&self, request: SearchRequest) -> Result<AtState<SearchOutcome>, ApiError>;

    fn search_previews(
        &self,
        request: SearchPreviewsRequest,
    ) -> Result<AtState<Vec<SearchMatch>>, ApiError>;

    fn search_locations(
        &self,
        request: SearchLocationsRequest,
    ) -> Result<AtState<Vec<SearchLocation>>, ApiError>;

    fn search_thread_matches(
        &self,
        request: SearchThreadRequest,
    ) -> Result<AtState<Vec<SearchMatch>>, ApiError>;

    fn message_snippet(
        &self,
        account: AccountId,
        message: MessageId,
    ) -> Result<AtState<Option<String>>, ApiError>;

    fn complete_search(
        &self,
        request: SearchCompletionRequest,
    ) -> Result<AtState<Vec<String>>, ApiError>;

    fn complete_addresses(
        &self,
        request: AddressCompletionRequest,
    ) -> Result<AtState<Vec<Person>>, ApiError>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SearchRequest {
    pub account: AccountId,
    pub query: String,
    pub mode: SearchMode,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum SearchMode {
    Keyword,
    /// Include semantic ranking when a provider is available for the account.
    /// The first search may wait for it to load.
    #[default]
    Hybrid,
}

/// A ranked result or a query the client can help the user correct.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum SearchOutcome {
    Results(SearchResults),
    Rejected(QueryRejection),
}

/// A query syntax problem. Supplied spans refer to the original query so
/// the caller can use its own input to show which text to correct.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum QueryRejection {
    EmptyPhrase,
    UnterminatedQuote,
    MissingValue {
        /// The operator name as typed. The span ends at the colon.
        operator: TextSpan,
    },
    InvalidDate {
        /// The trimmed value inside any enclosing quotes.
        value: TextSpan,
    },
    InvalidTimestamp,
}

/// A half-open range on UTF-8 byte boundaries in the associated text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TextSpan {
    pub start: u32,
    pub end: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SearchResults {
    /// Ranked hits with at most one message per thread.
    pub hits: Vec<SearchHit>,
    /// When a corrected query matched, the hits are for this correction.
    pub did_you_mean: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SearchHit {
    pub message: MessageId,
    pub thread: ThreadId,
    pub subject: String,
    pub snippet: String,
    pub sender_email: String,
    pub date_unix: i64,
    /// A related thread with no keyword match.
    pub semantic_only: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SearchPreviewsRequest {
    pub account: AccountId,
    /// Use the corrected query when the ranked search supplied one.
    pub query: String,
    pub messages: Vec<MessageId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SearchMatch {
    pub message: MessageId,
    /// Operator-only matches may have no excerpt.
    pub preview: Option<SearchPreview>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SearchPreview {
    pub text: String,
    pub highlights: Vec<TextSpan>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SearchLocationsRequest {
    pub account: AccountId,
    /// Use the same effective query as for the excerpts.
    pub query: String,
    pub origin: ListScope,
    pub messages: Vec<MessageId>,
}

/// Action scope and thread flags for an individual result.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SearchLocation {
    pub message: MessageId,
    pub scope: Option<ListScope>,
    pub muted: bool,
    pub unread: bool,
    pub starred: bool,
    pub sender_name: Option<String>,
    pub message_count: u32,
    pub labels: Vec<LabelSummary>,
    pub has_attachment: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SearchThreadRequest {
    pub account: AccountId,
    pub query: String,
    pub thread: ThreadId,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SearchCompletionRequest {
    pub account: AccountId,
    pub field: CompletionField,
    pub prefix: String,
    pub limit: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum CompletionField {
    Folder,
    Label,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AddressCompletionRequest {
    pub account: AccountId,
    pub prefix: String,
    /// Addresses already present in the client entry.
    pub excluded: Vec<String>,
}

/// Fixed values for a lowercase search operator, used by spelling correction,
/// plan validation and completion.
pub fn operator_values(operator: &str) -> &'static [&'static str] {
    const PRIORITIES: &[&str] = &[
        TriagePriority::Urgent.as_str(),
        TriagePriority::Normal.as_str(),
        TriagePriority::Low.as_str(),
    ];
    const CATEGORIES: &[&str] = &[
        TriageCategory::People.as_str(),
        TriageCategory::Work.as_str(),
        TriageCategory::Finance.as_str(),
        TriageCategory::Travel.as_str(),
        TriageCategory::Orders.as_str(),
        TriageCategory::Newsletters.as_str(),
        TriageCategory::Notifications.as_str(),
        TriageCategory::Other.as_str(),
    ];
    match operator {
        "has" => &["attachment", "suggestions"],
        "is" => &["unread", "needs-reply"],
        "priority" => PRIORITIES,
        "category" => CATEGORIES,
        _ => &[],
    }
}
