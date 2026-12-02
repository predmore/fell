//! Message part metadata and bounded reads of decoded part bytes.

use crate::{AccountId, ApiError, AtState, MessageId, PartId};

/// Blocking reads of message part contents.
pub trait Blobs {
    /// Read up to the requested length, subject to the service's per-chunk limit.
    /// `None` indicates that the part disappeared or changed. Clients can
    /// resume a partial read at the end of the returned bytes.
    fn read_part(&self, request: PartReadRequest) -> Result<AtState<Option<PartChunk>>, ApiError>;
}

/// One decoded MIME part, referenced by a service-issued ID.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MessagePart {
    /// Valid for the message and the part version described by this metadata.
    pub id: PartId,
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
pub struct PartReadRequest {
    pub account: AccountId,
    pub message: MessageId,
    pub part: PartId,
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
