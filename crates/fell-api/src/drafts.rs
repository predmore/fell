//! Preview data for the Drafts list. Opening an editor uses a draft handle.

use std::collections::BTreeMap;

use crate::mailbox::Person;
use crate::{DraftId, SyncedDraftRef, ThreadId};

/// Drafts listed above the window and preview data for pages of synced drafts.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DraftListing {
    /// Most recently updated first, with draft IDs descending for ties.
    pub compose: Vec<ComposeDraftPreview>,
    pub synced: Vec<SyncedDraftPreview>,
}

/// The reader and list preview of a saved, unsent compose draft.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ComposeDraftPreview {
    pub draft: DraftId,
    /// Address lines as written in the draft.
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    /// The mailbox owner's Bcc recipients.
    pub bcc: Vec<String>,
    pub subject: String,
    /// Preview Markdown. Managed inline attachments use service-issued
    /// `attachment:<reference>` targets, including missing attachments.
    pub markdown: String,
    /// The name of the agent that owns an agent draft.
    pub agent: Option<String>,
    pub updated_unix: i64,
    /// A send that may have gone out.
    pub maybe_sent: bool,
    /// Another revision of this draft was preserved on the server.
    pub conflicted_copy: bool,
    pub save_warning: Option<DraftSaveWarning>,
    pub unavailable_attachments: Vec<UnavailableDraftAttachment>,
    pub context: Option<DraftContext>,
    /// Known display names keyed by lowercase recipient email.
    pub known_names: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct UnavailableDraftAttachment {
    /// Match this reference against image targets in the preview Markdown.
    pub reference: String,
    pub display_name: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum DraftSaveWarning {
    /// Saving to the upstream mailbox is delayed or retrying.
    NotOnServer,
    Failed(DraftSaveFailure),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DraftSaveFailure {
    /// The local writer rejected this save before it reached the outbox.
    pub local: bool,
    /// Digest of the saved revision whose write failed.
    pub saved_text_digest: Option<[u8; 32]>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum DraftContext {
    Reply {
        /// Absent when the original message has left the mailbox.
        original: Option<DraftReplyPreview>,
    },
    Forward {
        sender: String,
        subject: String,
        /// The date as written in the forwarded header, expressed as wall
        /// time in Unix seconds before adjusting for the local offset.
        date_wall: Option<i64>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DraftReplyPreview {
    pub sender: Person,
    pub subject: String,
    pub date_unix: i64,
}

/// A synced draft's data for a thread row.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SyncedDraftPreview {
    pub thread: ThreadId,
    /// An opaque handle bound to the version used for this preview.
    pub draft: Option<SyncedDraftRef>,
    pub recipients: Vec<Person>,
    pub subject: String,
    pub markdown: String,
    pub html_snippet: Option<String>,
}
