//! Account-scoped mailbox lists and sidebar data.

use crate::drafts::DraftListing;
use crate::reader::{BodiesRequest, BodyRead, ThreadReadRequest, ThreadView};
use crate::{
    AccountId, ApiError, AtState, FolderId, LabelId, Page, PageAnchor, PageWindow, ThreadId,
};

/// Blocking mailbox reads. Run them on the client's mailbox worker.
///
/// Methods take owned requests so a caller can queue the request on its
/// chosen lane. Implementations may borrow a store local to that lane.
///
/// ```
/// use fell_api::{ApiError, AtState, Mailbox};
/// use fell_api::mailbox::{FolderView, FolderViewRequest};
///
/// fn read_folder(
///     mailbox: &dyn Mailbox,
///     request: FolderViewRequest,
/// ) -> Result<AtState<FolderView>, ApiError> {
///     mailbox.folder_view(request)
/// }
/// ```
pub trait Mailbox {
    /// Read a list window and its unread count. A warm read can use this
    /// without loading sidebar or draft preview data.
    fn folder_page(&self, request: FolderPageRequest) -> Result<AtState<FolderPage>, ApiError>;

    /// Read the selected list, its total unread count and requested sidebar metadata.
    /// The service reads the page and the data that describes it together.
    fn folder_view(&self, request: FolderViewRequest) -> Result<AtState<FolderView>, ApiError>;

    /// Read one account's contribution to a merged inbox window. The
    /// client combines the available accounts' slices in list order.
    fn inbox_slice(&self, request: InboxSliceRequest) -> Result<AtState<InboxSlice>, ApiError>;

    /// Read a conversation and any eligible prefetched text from the same snapshot.
    fn read_thread(&self, request: ThreadReadRequest) -> Result<AtState<ThreadView>, ApiError>;

    /// Read the stored text parts at the requested revisions, in request order.
    fn read_bodies(&self, request: BodiesRequest) -> Result<AtState<Vec<BodyRead>>, ApiError>;
}

/// The list a client is browsing.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum ListScope {
    Folder(FolderId),
    Label(LabelId),
    Snoozed,
    Muted,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FolderPageRequest {
    pub account: AccountId,
    pub scope: ListScope,
    pub window: PageWindow,
}

/// Rows and unread count for a folder or label window.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FolderPage {
    pub threads: Page<ThreadSummary>,
    /// Unread threads in the entire scope.
    pub unread_threads: u32,
}

/// What part of one account's list to load.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FolderViewRequest {
    pub account: AccountId,
    pub scope: ListScope,
    pub window: PageWindow,
    /// Locate a selected thread that is still in this list.
    pub follow: Option<ThreadId>,
    pub sidebar: SidebarRequest,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum SidebarRequest {
    /// Refresh the list without querying sidebar metadata.
    Omit,
    Folders,
    FoldersAndLabels,
}

/// A list window with the state the client needs to present it.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FolderView {
    pub page: FolderPage,
    /// The requested position when available. A thread already in the
    /// page can also be located using its row anchor.
    pub followed: Option<RowPosition>,
    pub sidebar: Option<Sidebar>,
    /// Drafts data is present when viewing the Drafts folder.
    pub drafts: Option<DraftListing>,
}

/// A bounded slice of one account for a client merging several inboxes.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InboxSliceRequest {
    pub account: AccountId,
    /// Window anchors are compared in merged inbox order. They may come
    /// from a different account in that merged inbox.
    pub window: PageWindow,
    /// Maximum rows between the anchors of a window, endpoints included.
    /// Top and bottom reads use the limit in `window`.
    pub center_limit: u32,
    /// A thread to locate within this account's inbox.
    pub follow: Option<ThreadId>,
    pub include_labels: bool,
}

/// The portions of one inbox used by the client's merge.
///
/// Top and bottom requests put their rows in `within`. A client that needs
/// to detect another page asks for an extra row in each relevant portion.
/// All rows and `followed` use merged-inbox anchors, a separate scope from
/// an individual account's Inbox. They compare across accounts of the
/// same service by activity time descending, then thread ID and account
/// ID ascending.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InboxSlice {
    /// The nearest rows strictly before the first anchor, in list order.
    pub before: Vec<ThreadSummary>,
    /// The earliest rows between the anchors, including both endpoints.
    pub within: Vec<ThreadSummary>,
    /// The nearest rows strictly after the last anchor, in list order.
    pub after: Vec<ThreadSummary>,
    pub unread_threads: u32,
    pub followed: Option<RowPosition>,
    /// Absent when unrequested. A requested label read that fails makes
    /// the account's entire contribution unavailable.
    pub labels: Option<Vec<LabelSummary>>,
}

/// The current position of a thread in the requested list.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RowPosition {
    pub thread: ThreadId,
    pub anchor: PageAnchor,
}

/// A thread as it appears in the requested list.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ThreadSummary {
    pub thread: ThreadId,
    pub anchor: PageAnchor,
    pub time: RowTime,
    pub subject: String,
    pub snippet: String,
    pub message_count: u32,
    pub unread: bool,
    pub starred: bool,
    pub muted: bool,
    pub has_attachment: bool,
    /// First-seen senders, oldest first.
    pub participants: Vec<Person>,
    pub latest_sender: Person,
    pub labels: Vec<LabelSummary>,
}

/// A timestamp to display alongside a list row, measured in Unix seconds.
/// Use the row's anchor to compare its position with other rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum RowTime {
    LastActivity(i64),
    WakesAt(i64),
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Person {
    pub name: Option<String>,
    pub email: String,
}

/// Folders and labels for navigating an account.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Sidebar {
    /// Known folders in the service's display order. If absent or empty,
    /// the client can keep the folder names it already has.
    pub folders: Option<Vec<FolderSummary>>,
    /// One binding per role, with default targets for unassigned roles.
    /// Archive commands use the assigned Archive target, then the assigned
    /// All Mail target, then the default Archive target.
    pub role_folders: Vec<FolderRoleBinding>,
    /// Absent when unrequested or temporarily unavailable.
    pub labels: Option<Vec<LabelSummary>>,
}

/// A navigable folder.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FolderSummary {
    /// The folder's logical identity. Case variants share this ID.
    pub id: FolderId,
    /// A shared list identity for spellings that read the same folder list.
    pub list_id: FolderId,
    /// The full logical folder name, used when display names collide.
    pub name: String,
    pub display_name: String,
    pub role: Option<FolderRole>,
    /// A view of membership such as All Mail or Starred.
    pub is_membership_view: bool,
}

/// A folder target for a standard mailbox role.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FolderRoleBinding {
    pub role: FolderRole,
    /// This role's direct target, with the same ID as the corresponding
    /// known folder when present.
    pub folder: FolderSummary,
    /// The account has a folder assigned to the role.
    pub assigned: bool,
}

/// A standard mailbox role.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "snake_case")
)]
pub enum FolderRole {
    Inbox,
    Sent,
    Drafts,
    Trash,
    Junk,
    Archive,
    All,
    Flagged,
}

/// A user-visible label within an account.
#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LabelSummary {
    pub id: LabelId,
    pub name: String,
}
