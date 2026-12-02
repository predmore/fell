//! Conversation data and revision-aware reads of stored message bodies.

use crate::blobs::MessagePart;
use crate::mailbox::Person;
use crate::{AccountId, ApiError, FolderId, MessageId, ThreadId};

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ThreadReadRequest {
    pub account: AccountId,
    pub thread: ThreadId,
    /// The folder from which the conversation opened, when applicable.
    pub folder: Option<FolderId>,
    /// Optional hints for fetching small HTML bodies with the conversation.
    pub prefetch: Option<BodyPrefetch>,
}

/// Which bodies the reader can use immediately.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BodyPrefetch {
    /// Expanded messages from the last read, in addition to unread messages
    /// and the newest message.
    pub expanded: Vec<MessageId>,
    /// Bodies the client already has, keyed by message and revision.
    pub cached: Vec<BodySelector>,
    /// Include the newest message in normal prefetch. The reader may also
    /// request the web preview when opening a conversation.
    pub prepare_latest: bool,
    pub sender_web_preferences: Vec<SenderWebPreference>,
    /// Detect bulk delivery headers for senders without a preference.
    pub web_for_bulk: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SenderWebPreference {
    pub email: String,
    pub use_web: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ThreadView {
    /// Messages in chronological order.
    pub messages: Vec<ThreadMessage>,
    pub muted: bool,
    pub wake_at: Option<i64>,
    /// Text that fit the prefetch budget at the returned message revisions.
    pub prefetched: Vec<BodyRead>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ThreadMessage {
    pub message: MessageId,
    pub from: Person,
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    /// The mailbox owner's recorded Bcc recipients.
    pub bcc: Vec<Person>,
    pub subject: String,
    pub date_unix: i64,
    pub folders: Vec<FolderId>,
    pub unread: bool,
    pub snippet: String,
    /// Stored plain reader text, including fallback text for HTML-only mail.
    pub body_text: Option<String>,
    /// Editable draft text when reading a stored draft from Drafts.
    pub editable_draft: Option<String>,
    pub joined_by_subject: bool,
    pub merged_by_user: bool,
    pub body_state: BodyState,
    pub reader_parts: ReaderParts,
    /// Metadata for an existing stored body revision.
    pub stored_body: Option<StoredBody>,
    /// The web preview exceeded the remaining budget at this message's
    /// position, even if the message was collapsed. Set during prefetch.
    pub web_preview_over_budget: bool,
    /// MIME part metadata in message order.
    pub parts: Vec<MessagePart>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum BodyState {
    /// Body is stored, including mail sent without body text.
    Stored,
    Pending,
    TooLarge,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum ReaderParts {
    Ready,
    Unknown,
    Listed { html: bool },
    Unavailable { html: bool },
}

/// What the reader can request from a stored body.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StoredBody {
    pub revision: BodyRevision,
    pub html: bool,
    pub plain: bool,
}

/// Opaque, fixed-width validator for a stored body's revision. Providers
/// can derive it from their native revision and callers can store it inline.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct BodyRevision([u8; 16]);

impl BodyRevision {
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub const fn into_bytes(self) -> [u8; 16] {
        self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BodySelector {
    pub message: MessageId,
    pub revision: BodyRevision,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BodiesRequest {
    pub account: AccountId,
    pub bodies: Vec<BodySelector>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BodyRead {
    pub body: BodySelector,
    /// `Ok(None)` indicates a missing body or a superseded revision.
    pub content: Result<Option<BodyContent>, ApiError>,
}

/// Stored text parts and the message headers used by the renderer.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BodyContent {
    pub html: Option<String>,
    pub plain: Option<String>,
    pub headers: Vec<MessageHeader>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MessageHeader {
    pub name: String,
    pub value: String,
}
