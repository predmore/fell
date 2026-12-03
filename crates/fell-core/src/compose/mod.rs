//! Compose drafts: styled markdown, the draft folder, and live co-editing.
//!
//! Nothing in this module transmits mail. The GPUI editor is the only caller
//! that may turn a prepared draft into a [`crate::PendingSend`].

mod digest;
pub(crate) mod draft_quote;
mod frontmatter;
mod hub;
mod markdown;
mod merge;
mod mime;
mod paste;
mod persist;
mod reply;
mod review;
mod server;
mod session;
mod workspace;
mod writer;

pub use frontmatter::{
    AttachmentRef, DraftFields, DraftIssue, ParsedDraft, email_of, format_address_line,
    mailbox_parts, parse_address_line, recipient_display_char,
};
pub use hub::{
    AccountDraftRemoval, ClosedDraftSave, DraftBodyEdit, DraftBodyEditError, DraftCloseNotice,
    DraftHub, HubEvent, LOCAL_SENT_COPY_FAILED, MAYBE_SENT_NOTICE, connect_draft_socket,
    editor_is_running, file_fallback_edit, file_fallback_get, file_fallback_replace_body,
    request_send_without_editor, rpc_call,
};
pub(crate) use markdown::content_id as draft_content_id;
pub use markdown::{
    Block, BlockBody, Inline, StyleKind, StyleSpan, StyledDoc, doc_to_html, hard_break_prefix,
    html_to_doc, is_heading, line_styles, list_marker, markdown_to_doc, verbatim_markdown,
};
pub(crate) use markdown::{document_to_markdown, html_draft_to_markdown};
pub(crate) use markdown::{inline_image_destinations, inline_image_paths};
pub use merge::HunkKind;
pub use mime::{Outgoing, ResolvedFile};
pub use paste::{PASTE_HTML_LIMIT, Pasted, paste, paste_text};
pub use persist::{
    DraftSummary, StoredCompose, TriageReplyDraft, ensure_draft_folder, mailbox_db_path,
    open_owned_draft, remember_compose_store, remembered_store_path, stored_compose_account,
    stored_compose_owner,
};
pub(crate) use persist::{
    confirm_synced_sends, drafts_for_removal, mark_discarded, record_confirmed_send,
    remove_draft_workspaces, undo_discard,
};
pub(crate) use reply::format_address;
pub use reply::{
    ForwardSummary, MAX_REFERENCES, QuoteBlock, QuoteLine, ReplyKind, ReplyParts, ReplyStart,
    build_references, configured_from, forward_subject, own_addresses, reply_identity,
    reply_recipients, reply_subject, start_reply, start_reply_in_zone,
};
pub(crate) use server::server_draft_payload;
pub use server::{
    DraftSaveStatus, SERVER_DRAFT_SAVE_DELAYED, SERVER_DRAFT_SAVE_FAILED,
    SERVER_DRAFT_SAVE_RETRYING, SaveReceipt, server_draft_open_notice,
};
pub(crate) use session::signature_range;
pub use session::{
    AddressView, AttachmentView, DraftFrame, DraftSession, HunkView, ReplyContext, SendLock,
    SentCopy, Snapshot, append_signature, signature_block,
};
pub use workspace::{
    FileStamp, MAX_ATTACHMENT_BYTES, MAX_ATTACHMENT_FILES, attachment_basename, control_dir,
    draft_file_is_symlink, draft_folder, draft_root, draft_socket_path, image_file, materialize_in,
    materialize_workspace, read_account, read_image_preview, read_owner, require_owner,
    resolve_inside, write_owner, write_store_link,
};
pub use writer::{DraftDisk, SaveWaiter};
