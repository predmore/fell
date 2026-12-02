use crate::{is_forward_subject, is_quoted_from_line};

/// Plain-text Outlook reply history, or a forward the reader keeps open.
pub enum PlainHistory {
    None,
    Reply { start: usize },
    Forward,
    QuotedForward { start: usize },
}

/// Outlook writes a header above previous mail without prefixing its lines
/// with `>`. A `From:` / `Sent:` / `Subject:` header must name an address
/// and have quoted text underneath. A forward's header is part of its body.
pub fn plain_history(raw: &str, subject: &str) -> PlainHistory {
    if is_forward_subject(subject) {
        return PlainHistory::Forward;
    }
    let mut lines = raw.split_inclusive('\n');
    let mut offset = 0;
    while let Some(line) = lines.next() {
        let start = offset;
        offset += line.len();
        let delimiter = line.trim().starts_with("-----Original Message-----");
        let mut header = lines.clone();
        let first = if delimiter { header.next() } else { Some(line) };
        if let Some(first) = first
            && is_quoted_from_line(first)
        {
            // Look at most six lines from From:, as in the reader.
            let mut dated = false;
            let mut subject = None;
            let mut body = header.clone();
            for _ in 0..5 {
                let Some(line) = header.next() else { break };
                let line = line.trim();
                dated |= line.starts_with("Sent:") || line.starts_with("Date:");
                if subject.is_none()
                    && let Some(value) = line.strip_prefix("Subject:")
                {
                    subject = Some(value);
                    body = header.clone();
                }
            }
            if let Some(subject) = subject.filter(|_| dated) {
                if is_forward_subject(subject) {
                    return PlainHistory::QuotedForward { start };
                }
                if body.any(|line| !line.trim().is_empty()) {
                    return PlainHistory::Reply { start };
                }
                return PlainHistory::None;
            }
        }
        if delimiter {
            return if lines.any(|line| !line.trim().is_empty()) {
                PlainHistory::Reply { start }
            } else {
                PlainHistory::None
            };
        }
    }
    PlainHistory::None
}

pub fn is_quote_line(line: &str) -> bool {
    line.trim_start().starts_with('>')
}

/// RFC 3676 signature delimiter: two dashes, one space, then only whitespace.
pub fn is_signature_rule(line: &str) -> bool {
    line.strip_prefix("-- ")
        .is_some_and(|rest| rest.trim().is_empty())
}
