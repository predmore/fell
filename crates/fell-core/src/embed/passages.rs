use fell_render::{
    PlainHistory, is_forward_line, is_phone_signature, is_quote_line, is_quoted_from_line,
    is_signature_rule, plain_history,
};

/// Keep inline answers between `>` quotes. A marked Outlook history block
/// runs to the end, while explicitly forwarded messages keep their content.
pub(super) fn authored_text(subject: &str, body: &str) -> String {
    let (body, mut forward) = match plain_history(body, subject) {
        PlainHistory::Reply { start } => (&body[..start], false),
        PlainHistory::None => (body, false),
        PlainHistory::Forward => (body, true),
    };
    let mut lines = body.lines();
    let mut out = String::new();
    let mut signature = false;
    let mut footer = false;
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if is_forward_line(trimmed) || (forward && is_quoted_from_line(line)) {
            forward = true;
            signature = false;
            footer = false;
        }
        if !forward && is_quote_line(line) {
            signature = false;
            footer = false;
            continue;
        }
        if !forward
            && trimmed.starts_with("On ")
            && trimmed.ends_with("wrote:")
            && lines
                .clone()
                .find(|line| !line.trim().is_empty())
                .is_some_and(is_quote_line)
        {
            continue;
        }
        if is_signature_rule(line) {
            signature = true;
        }
        if trimmed.is_empty() {
            footer = false;
        }
        if signature || footer || is_phone_signature(trimmed) {
            continue;
        }
        // Skip a legal boilerplate paragraph. Unsubscribe links are usually
        // one line and can sit alongside other, substantive list content.
        let starts = |prefix: &str| {
            trimmed
                .get(..prefix.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        };
        if starts("confidentiality notice:")
            || starts("this email and any attachments are confidential")
            || starts("this message is intended only for the use of")
        {
            footer = true;
            continue;
        }
        if trimmed.eq_ignore_ascii_case("unsubscribe")
            || starts("unsubscribe:")
            || starts("unsubscribe |")
            || starts("to unsubscribe from this")
            || starts("click here to unsubscribe")
        {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_answers_survive_reply_history_and_footers() {
        let body = "On Monday, Jo wrote:\n\n> Old price?\n>\nThe new price is €20.\n\n\
                    Confidentiality notice: boilerplate\nDo not read.\n\n\
                    To unsubscribe from this list, follow the link.\nSent from my iPhone\n\
                    -- \nJo\n555 0100";
        assert_eq!(
            authored_text("Re: Price", body).trim(),
            "The new price is €20."
        );
    }

    #[test]
    fn outlook_headers_are_ignored_for_replies_but_kept_for_forwards() {
        let body = "Approved.\r\n\r\nFrom: Jo <jo@example.test>\r\nSent: Thursday\r\n\
                    To: Sam\r\nSubject: Invoice\r\n\r\nHere's the invoice.";
        assert_eq!(authored_text("Re: Invoice", body).trim(), "Approved.");
        assert!(authored_text("Fw: Invoice", body).contains("Here's the invoice."));
        assert!(authored_text("Re: Invoice", body.split_once("\r\n\r\n").unwrap().1).is_empty());
    }
}
