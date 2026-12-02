//! The Rust types shared by the Fell client and the mailbox service.
//!
//! The service assigns IDs and tokens. Clients can keep and return those
//! values across calls. Their interpretation belongs to the service.
//! The optional `serde` feature supports tooling. Protobuf defines the
//! transport encoding independently.

#![forbid(unsafe_code)]

pub mod ai;
pub mod blobs;
pub mod drafts;
mod error;
pub mod mailbox;
pub mod reader;
pub mod search;

pub use blobs::Blobs;
pub use error::{ApiError, ErrorCode};
pub use mailbox::Mailbox;
pub use search::Search;

/// The blocking read contract implemented by the mailbox host.
///
/// Run calls on the worker that owns the service. Results are owned, so a
/// worker can return them to the window when the call completes.
///
/// ```
/// use fell_api::{ApiError, MailService, ServerInfo};
///
/// fn connect(service: &dyn MailService) -> Result<ServerInfo, ApiError> {
///     service.server_info()
/// }
/// ```
pub trait MailService: Mailbox + Search + Blobs {
    fn server_info(&self) -> Result<ServerInfo, ApiError>;
}

macro_rules! opaque_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        #[cfg_attr(
            feature = "serde",
            derive(serde::Serialize, serde::Deserialize),
            serde(transparent)
        )]
        pub struct $name(String);

        impl $name {
            /// Wrap an ID from the service or its wire representation.
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn into_string(self) -> String {
                self.0
            }
        }
    };
}

opaque_id!(
    /// A mailbox account known to the service.
    AccountId
);
opaque_id!(
    /// A folder within an account.
    FolderId
);
opaque_id!(
    /// A label within an account.
    LabelId
);
opaque_id!(
    /// A conversation within an account.
    ThreadId
);
opaque_id!(
    /// A message within an account.
    MessageId
);
opaque_id!(
    /// A message part, scoped to the message that owns it.
    PartId
);
opaque_id!(
    /// Validator for opening a previously selected part.
    PartMetadataVersion
);
opaque_id!(
    /// Validator for the decoded bytes of a part.
    PartRevision
);
opaque_id!(
    /// Stored content that can be read in bounded chunks.
    BlobId
);
opaque_id!(
    /// A compose draft known to the service.
    DraftId
);
opaque_id!(
    /// A handle for the synced draft version shown in a list preview.
    SyncedDraftRef
);

/// A service-issued position in an ordered list. Compare anchors from the
/// same list scope in byte order. A lower anchor is earlier in that list.
/// Account contributions to the merged inbox share one list scope.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct PageAnchor(Vec<u8>);

impl PageAnchor {
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

/// A service-issued marker for the state of one account. Return it to the
/// same service and account when requesting changes. An expired marker may
/// require a full refresh.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct StateToken(Vec<u8>);

impl StateToken {
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

/// An account read paired with the service's state marker for that read.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AtState<T> {
    pub state: StateToken,
    pub value: T,
}

/// Which part of an ordered list to read.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum PageWindow {
    /// Up to `rows` rows from the beginning.
    Top { rows: u32 },
    /// Up to `rows` rows from the end.
    Bottom { rows: u32 },
    /// Both endpoints are included. An absent `first` starts at the top.
    /// `before` and `after` extend the range around the endpoints.
    Window {
        first: Option<PageAnchor>,
        last: PageAnchor,
        before: u32,
        after: u32,
    },
}

/// A page of rows in the service's list order. Each row carries its own
/// [`PageAnchor`] so clients can select a window starting at any row.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Page<T> {
    pub rows: Vec<T>,
    pub more_before: bool,
    pub more_after: bool,
}

/// Contract version and optional functionality offered by a service.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ServerInfo {
    pub api_version: u32,
    /// Names of supported service operations or groups of operations.
    pub capabilities: Vec<String>,
    /// Names of optional contract features. Clients may ignore unknown names.
    pub features: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_preserve_legacy_text_as_an_opaque_value() {
        let id = MessageId::new("<résumé+15@example.test>");
        assert_eq!(id.as_str(), "<résumé+15@example.test>");
        assert_eq!(id.into_string(), "<résumé+15@example.test>");
    }

    #[test]
    fn page_anchors_compare_in_byte_order() {
        let earlier = PageAnchor::from_bytes(vec![0, 255]);
        let later = PageAnchor::from_bytes(vec![1, 0]);
        assert!(earlier < later);
    }

    #[cfg(feature = "serde")]
    #[test]
    fn opaque_values_round_trip_with_serde() {
        let window = PageWindow::Window {
            first: None,
            last: PageAnchor::from_bytes(vec![0, 255]),
            before: 4,
            after: 7,
        };
        let token = StateToken::from_bytes(vec![255, 1, 0]);
        let encoded = serde_json::to_string(&(window.clone(), token.clone())).unwrap();
        let decoded: (PageWindow, StateToken) = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, (window, token));
    }
}
