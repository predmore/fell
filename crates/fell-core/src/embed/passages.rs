use fell_render::{
    PlainHistory, authored_plain_paragraphs, is_forward_line, is_phone_signature, is_quote_line,
    is_quoted_from_line, is_signature_rule, plain_history,
};

/// Keep inline answers between `>` quotes. A marked Outlook history block
/// runs to the end, while explicitly forwarded messages keep their content.
pub(super) fn authored_text(subject: &str, body: &str) -> String {
    // The new forward and the reply history below it can share the same
    // message. Use the reader's boundary before removing index-only noise.
    let forward = body
        .lines()
        .any(is_forward_line)
        .then(|| authored_plain_paragraphs(body, subject).join("\n\n"));
    let body = forward.as_deref().unwrap_or(body);
    let (body, mut forward) = match plain_history(body, subject) {
        PlainHistory::Reply { start } | PlainHistory::QuotedForward { start } => {
            let head = &body[..start];
            if head.lines().any(is_forward_line) {
                (body, true)
            } else if head.trim().is_empty() && !crate::threading::thread_subject(subject).1 {
                (body, false)
            } else {
                (head, false)
            }
        }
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
        if !forward && skip_attribution(trimmed, &mut lines) {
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

/// Keep ordinary prose that starts with "On" by requiring a complete
/// one- or two-line attribution immediately above a quoted paragraph.
fn skip_attribution(line: &str, lines: &mut std::str::Lines<'_>) -> bool {
    if !line.starts_with("On ") {
        return false;
    }
    let mut after = lines.clone();
    if !line.ends_with("wrote:")
        && !after
            .next()
            .is_some_and(|line| !is_quote_line(line) && line.trim_end().ends_with("wrote:"))
    {
        return false;
    }
    if !after
        .clone()
        .find(|line| !line.trim().is_empty())
        .is_some_and(is_quote_line)
    {
        return false;
    }
    *lines = after;
    true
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
        assert!(
            authored_text("Invoice", body.split_once("\r\n\r\n").unwrap().1)
                .contains("Here's the invoice.")
        );
    }

    #[test]
    fn a_reply_does_not_inherit_the_forward_status_of_quoted_mail() {
        let body = "Approved.\n\nFrom: Jo <jo@example.test>\nSent: Thu\nTo: Sam\n\
                    Subject: FW: Invoice\n\nHere's the invoice.";
        assert_eq!(authored_text("Re: FW: Invoice", body).trim(), "Approved.");
        let forward = body.replace("Approved.", "Begin forwarded message:");
        assert!(authored_text("Invoice", &forward).contains("Here's the invoice."));
    }

    #[test]
    fn a_forward_in_a_reply_only_indexes_the_new_forward() {
        let body = "Here is the new quote.\n\n---------- Forwarded message ---------\n\
                    From: Jo <jo@example.test>\nDate: Thursday\nSubject: Invoice\n\n\
                    The new price is €20.\n\nOn Wednesday, Jo wrote:\n> The old price was €40.";
        let text = authored_text("Re: Invoice", body);
        assert!(text.contains("The new price is €20."));
        assert!(!text.contains("On Wednesday, Jo wrote:"));
        assert!(!text.contains("The old price was €40."));
    }

    #[test]
    fn a_wrapped_gmail_attribution_does_not_enter_the_passage() {
        let body = "On Mon, Dec 1 at 9:00 Jo Example <\njo@example.test> wrote:\n\n\
                    > Old news.\n\nOn Thursday, we are having cake.";
        assert_eq!(
            authored_text("Re: Plans", body).trim(),
            "On Thursday, we are having cake."
        );
    }
}
