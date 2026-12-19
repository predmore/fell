//! Styled documents for received HTML and for the markdown composer.
//!
//! The GPUI crate paints [`StyledDocument`]. It does not own the thread list,
//! the keymap, or the command palette. M3 compose should call
//! [`markdown_to_document`] and reuse that same painter.

#![forbid(unsafe_code)]

mod choose;
mod cid;
mod corpus;
mod document;
mod fixtures;
mod header_date;
mod history;
mod html;
mod markdown;
mod plain_heading;
mod plain_history;
mod plain_links;
mod quote;
mod quote_table;
mod typed_list;
mod webview_html;

pub use choose::{MailHeaders, PreparedMail, RenderMode, choose_view, layout_is_complex, prepare};
pub use cid::visit_cid_image_urls;
pub use corpus::corpus;
pub use document::{
    Align, Block, ImageSource, Inline, ListItem, ListLabelStyle, MAX_DATA_IMAGE_BYTES,
    StyledDocument,
};
pub use fixtures::{Fixture, fixture, fixtures};
pub use header_date::{HeaderDate, parse_header_date};
pub use history::{
    Fold, FoldedDocument, ForwardedFrom, Section, authored_html_paragraphs, authored_paragraphs,
    authored_plain_paragraphs, fold_history, fold_plain_history, is_forward_line,
    is_forward_subject, is_phone_signature, is_quoted_from_line,
};
pub use html::html_to_quote_document;
pub use html::{
    document_from_body, html_has_uneditable_draft_formatting,
    html_has_uneditable_draft_formatting_outside_quote, html_to_document, is_invisible,
    looks_like_html, plain_to_document,
};
pub use markdown::markdown_to_document;
pub use plain_heading::plain_heading_ranges;
pub use plain_history::{PlainHistory, is_quote_line, is_signature_rule, plain_history};
pub use plain_links::{
    UriComponentError, decode_uri_component, plain_link_targets, reader_link_target,
};
pub use quote::{
    QUOTE_PRE, QUOTE_TABLE, is_quote_source_tag, quote_source_html, write_quote_cell_span,
};
pub use quote_table::{
    QuoteCellPosition, QuoteTable, QuoteTableCell, QuoteTableLayout, QuoteTableSlot,
    ReceivedTableLayout,
};
pub use typed_list::plain_list_runs;
pub use webview_html::{
    READER_HEADING_GAP_BELOW, READER_LIST_INDENT, READER_MARKER_GAP, ReaderText,
    WEB_SNAPSHOT_WIDTH_LIMIT, WebHeightLimit, WebMail, WebTextStyle, address_is_blocked,
    reader_decimal_indent, reader_list_gap, reader_paragraph_gap, remote_image_key,
    remote_image_url, sanitize_html, strip_remote_css_urls, targets_private_network,
};
