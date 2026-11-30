//! Boundary information for the quote appended to the two IMAP draft bodies.

use std::borrow::Cow;

use sha2::{Digest as _, Sha256};

use super::ReplyParts;
use super::reply::{MAX_ORIGINAL_QUOTE_DEPTH, QUOTE_WRAPPED, STRUCTURED_QUOTE};

pub(crate) const HEADER: &str = "X-Fell-Quote";
// Version, excerpt flag, two byte counts and a SHA-256 digest in hex.
pub(crate) const MAX_HEADER_BYTES: usize = 128;

/// The wire format uses LF for the lengths and fingerprint.
pub(crate) fn normalize(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

pub(crate) struct DraftQuote<'a> {
    pub body: &'a str,
    pub body_html: &'a str,
    quote_text: &'a str,
    quote_html: &'a str,
    quote_excerpt: bool,
}

impl DraftQuote<'_> {
    pub(crate) fn into_reply(self) -> ReplyParts {
        ReplyParts {
            quote_text: self.quote_text.to_owned(),
            quote_html: self.quote_html.to_owned(),
            quote_excerpt: self.quote_excerpt,
            ..ReplyParts::default()
        }
    }
}

pub(super) fn encode(text: &str, html: &str, excerpt: bool) -> String {
    format!(
        "1 {} {} {} {}",
        u8::from(excerpt),
        text.len(),
        html.len(),
        fingerprint(text, html),
    )
}

/// The wire bodies have already been normalized to LF. Check both suffixes
/// before taking anything out of the editor, in case another client edited
/// the draft and preserved its headers.
pub(crate) fn split<'a>(header: &str, plain: &'a str, html: &'a str) -> Option<DraftQuote<'a>> {
    if header.len() > MAX_HEADER_BYTES {
        return None;
    }
    let mut fields = header.split_ascii_whitespace();
    if fields.next()? != "1" {
        return None;
    }
    let quote_excerpt = match fields.next()? {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    let plain_len: usize = fields.next()?.parse().ok()?;
    let html_len: usize = fields.next()?.parse().ok()?;
    let expected = fields.next()?;
    if fields.next().is_some() || plain_len == 0 || html_len == 0 {
        return None;
    }
    let (body, quote_text) = plain.split_at_checked(plain.len().checked_sub(plain_len)?)?;
    let body = if body.is_empty() {
        body
    } else {
        body.strip_suffix('\n')?
    };
    let html = html.strip_suffix("</body></html>")?;
    let (body_html, quote_html) = html.split_at_checked(html.len().checked_sub(html_len)?)?;
    if !quote_text.ends_with('\n')
        || !safe_quote_html(quote_html)
        || fingerprint(quote_text, quote_html) != expected
    {
        return None;
    }
    Some(DraftQuote {
        body,
        body_html,
        quote_text,
        quote_html,
        quote_excerpt,
    })
}

fn fingerprint(text: &str, html: &str) -> String {
    let mut digest = Sha256::new();
    digest.update((text.len() as u64).to_le_bytes());
    digest.update(text);
    digest.update(html);
    format!("{:x}", digest.finalize())
}

/// The digest detects changes. Only the fixed markup Fell emits for quotes
/// can be reused as HTML on send, since draft MIME comes from the server.
fn safe_quote_html(html: &str) -> bool {
    let mut elements = html.split('<');
    let mut depth = 0;
    elements.next() == Some("")
        && elements.all(|element| {
            let Some((tag, _)) = element.split_once('>') else {
                return false;
            };
            match tag {
                "blockquote" | STRUCTURED_QUOTE => {
                    if depth > MAX_ORIGINAL_QUOTE_DEPTH {
                        return false;
                    }
                    depth += 1;
                }
                "/blockquote" => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                QUOTE_WRAPPED => {}
                _ if fell_render::is_quote_source_tag(tag) => {}
                _ => return false,
            }
            true
        })
        && depth == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_boundary_is_ignored_after_an_external_edit_to_either_quote() {
        let text = "On a day, Ada wrote:\n> coffee\n";
        let html = "<p>On a day, Ada wrote:</p><blockquote><p>coffee</p></blockquote>";
        let header = encode(text, html, false);
        let plain = format!("My reply.\n\n{text}");
        let html = format!("<body><p>My reply.</p>{html}</body></html>");
        assert_eq!(split(&header, &plain, &html).unwrap().body, "My reply.\n");
        assert!(split(&header, &plain.replace("coffee", "coffee!"), &html).is_none());
        assert!(split(&header, &plain, &html.replace("coffee", "coffee!")).is_none());
    }

    #[test]
    fn the_boundary_does_not_reuse_untrusted_markup_even_with_a_matching_digest() {
        let text = "On a day, Ada wrote:\n> coffee\n";
        for content in [
            r#"<img src="https://example.test/pixel">"#,
            r#"<td style="background:url(https://example.test/pixel)">x</td>"#,
            r#"<table data-fell-quote background="https://example.test/pixel"></table>"#,
            r#"<code onclick="alert(1)">coffee</code>"#,
        ] {
            let markup = format!("<blockquote>{content}</blockquote>");
            let header = encode(text, &markup, false);
            assert!(split(&header, text, &format!("<body>{markup}</body></html>")).is_none());
        }
    }
}
