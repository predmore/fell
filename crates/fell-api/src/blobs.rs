//! Message part metadata and bounded reads of decoded part bytes.

use std::sync::Arc;

use crate::{AccountId, ApiError, AtState, MessageId, PartId, PartMetadataVersion, PartRevision};

/// Blocking reads of message part contents. Wait for fetch events and read
/// decoded chunks on a part worker.
pub trait Blobs {
    /// Validate the selection and queue a fetch on the part worker. The
    /// mailbox worker can continue serving reads while the fetch runs.
    fn fetch_part(&self, request: PartFetchRequest) -> Result<Arc<dyn PartFetch>, ApiError>;

    /// Read up to the requested length from prepared bytes, subject to
    /// the service's per-chunk limit. `None` indicates that this revision
    /// is unavailable. Resume at the end of the returned bytes using the
    /// same revision for every range.
    fn read_part(&self, request: PartReadRequest) -> Result<AtState<Option<PartChunk>>, ApiError>;
}

/// An attachment fetch whose events can be read independently of mailbox calls.
/// Keep the handle alive while reading ranges from its prepared content.
pub trait PartFetch: Send + Sync {
    /// Wait for the next event on the client's part worker. A ready event
    /// or an error ends the fetch.
    fn next_event(&self) -> Option<Result<PartFetchEvent, ApiError>>;

    /// Stop a queued fetch or interrupt an active fetch after its current
    /// download window. This can be called while the client awaits an event.
    fn cancel(&self);
}

/// One decoded MIME part, referenced by a service-issued ID.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MessagePart {
    /// Stable within the message when a size estimate becomes exact.
    pub id: PartId,
    /// Used to reject stale selections. Refining the size alone keeps a
    /// previously selected estimated part valid.
    pub version: PartMetadataVersion,
    pub role: PartRole,
    pub mime_type: String,
    /// A sender-supplied display name. Sanitize it before saving a file.
    pub filename: Option<String>,
    pub size: PartSize,
    pub content_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum PartRole {
    Attachment,
    Inline,
    Signature,
}

/// Number of bytes after decoding the part.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum PartSize {
    Exact(u64),
    Estimated(u64),
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PartFetchRequest {
    pub account: AccountId,
    pub message: MessageId,
    pub part: PartId,
    pub expected_version: PartMetadataVersion,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum PartFetchEvent {
    /// Progress in encoded bytes, starting at zero when a download begins.
    Progress { fetched: u64, total: u64 },
    /// Decoded bytes are ready. `None` means the selected part changed or
    /// disappeared. A cache hit can report readiness as its first event.
    Ready(AtState<Option<PartContent>>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PartContent {
    pub revision: PartRevision,
    pub total_len: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PartReadRequest {
    pub account: AccountId,
    pub message: MessageId,
    pub part: PartId,
    pub revision: PartRevision,
    /// Offset measured in decoded bytes.
    pub offset: u64,
    pub length: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PartChunk {
    pub offset: u64,
    pub total_len: u64,
    pub bytes: Vec<u8>,
}
