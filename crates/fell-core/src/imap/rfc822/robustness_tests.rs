use super::{MAX_BULK_HEADER_VALUE, MAX_MIME_PARTS, SNIPPET_BYTES, fetched_body_parts, to_message};
use crate::account::AccountId;
use crate::imap::mime_fixtures;
use crate::message::{Message, PartRole};

fn received(raw: &[u8]) -> Message {
    to_message(&AccountId("mime".into()), "INBOX", "INBOX", 1, 1, &[], raw)
}

#[test]
fn nested_alternatives_keep_the_body_calendar_and_winmail_file_separate() {
    let raw = concat!(
        "From: =?ISO-8859-1?Q?Andr=E9?= <andre@example.test>\r\n",
        "Subject: =?UTF-8?Q?Caf=C3=A9?=\r\n\t=?utf-8?B?5pel5pys6Kqe?=\r\n",
        "Message-ID: <meeting@example.test>\r\nMIME-Version: 1.0\r\n",
        "Content-Type: multipart/mixed; boundary=outer\r\n\r\n",
        "--outer\r\nContent-Type: multipart/alternative; boundary=body\r\n\r\n",
        "--body\r\nContent-Type: text/plain; charset=windows-1252\r\n",
        "Content-Transfer-Encoding: quoted-printable\r\n\r\nMeet at Jos=E9=92s caf=E9.\r\n",
        "--body\r\nContent-Type: text/html; charset=unknown-client-charset\r\n\r\n",
        "<p>Meet at <b>José’s café</b>.</p><img src='CID:logo%40example.test'>\r\n",
        "--body--\r\n",
        "--outer\r\nContent-Type: image/png\r\nContent-ID: <logo@example.test>\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\naW1hZ2U=\r\n",
        "--outer\r\nContent-Type: text/calendar; method=REQUEST; charset=utf-8\r\n",
        "Content-Disposition: attachment; filename*=utf-8'en'R%C3%A9union.ics\r\n\r\n",
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n",
        "UID:meeting@example.test\r\nSUMMARY:Calendar copy\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        "--outer\r\nContent-Type: application/ms-tnef; name=winmail.dat\r\n",
        "Content-Transfer-Encoding: base64\r\n\r\neJ8+Ig==\r\n--outer--\r\n",
    );
    let mail = received(raw.as_bytes());
    assert_eq!(mail.headers.subject, "Café日本語");
    assert_eq!(mail.headers.from.name.as_deref(), Some("André"));
    assert_eq!(
        mail.body_text.as_deref().map(str::trim),
        Some("Meet at José’s café.")
    );
    assert_eq!(mail.snippet, "Meet at José’s café.");
    assert_eq!(mail.attachment_names, ["Réunion.ics", "winmail.dat"]);
    let parts = mail.parts.unwrap();
    assert!(parts.html.unwrap().contains("<b>José’s café</b>"));
    let listed: Vec<_> = parts
        .mime_parts
        .iter()
        .map(|part| (part.section.as_str(), part.role, part.mime_type.as_str()))
        .collect();
    assert_eq!(
        listed,
        [
            ("2", PartRole::Inline, "image/png"),
            ("3", PartRole::Attachment, "text/calendar"),
            ("4", PartRole::Attachment, "application/ms-tnef"),
        ]
    );
}

#[test]
fn a_missing_closing_boundary_keeps_the_readable_html_body() {
    let raw = concat!(
        "From: sender@example.test\nSubject: Notice\n",
        "Content-Type: multipart/related; boundary=mail\n\n",
        "--mail\nContent-Type: text/html; charset=invalid-charset\n\n",
        "<p>Résumé &amp; notes<br>Les données <b>arrivent</p><!-- hidden draft -->\n",
        "--mail\nContent-Type: image/gif; name=spacer.gif\n",
        "Content-Disposition: inline\nContent-Transfer-Encoding: base64\n\nR0lGODlh\n",
    );
    let mail = received(raw.as_bytes());
    assert_eq!(mail.snippet, "Résumé & notes Les données arrivent");
    let body = mail.body_text.unwrap();
    assert!(body.contains("Résumé & notes"), "{body:?}");
    assert!(body.contains("Les données arrivent"), "{body:?}");
    assert!(!body.contains("hidden draft"), "{body:?}");
    let parts = mail.parts.unwrap();
    assert!(parts.plain.is_none());
    assert_eq!(parts.mime_parts[0].filename.as_deref(), Some("spacer.gif"));
    assert_eq!(parts.mime_parts[0].role, PartRole::Attachment);
}

#[test]
fn folded_large_headers_do_not_overrun_utf8_preview_limits() {
    let folded = format!("{}\r\n\t", "界".repeat(200)).repeat(110);
    let raw = format!(
        "From: sender@example.test\r\nMessage-ID: <folded@example.test>\r\n\
         Subject: {folded}end\r\nX-Mailer: {folded}end\r\n\r\n{}\r\n",
        "école ".repeat(40),
    );
    let mail = received(raw.as_bytes());
    assert!(mail.headers.subject.ends_with("end"));
    assert!(mail.headers.subject.len() > 64 * 1024);
    assert!(mail.snippet.starts_with("école école"));
    assert!(mail.snippet.len() <= SNIPPET_BYTES);
    assert!(mail.snippet.len() >= SNIPPET_BYTES - "é".len());
    let parts = mail.parts.unwrap();
    assert_eq!(parts.bulk_headers.len(), 1);
    let (name, value) = &parts.bulk_headers[0];
    assert!(name.eq_ignore_ascii_case("X-Mailer"));
    assert!(value.starts_with('界'));
    assert!(value.len() <= MAX_BULK_HEADER_VALUE);
}

#[test]
fn truncated_transfers_agree_on_mime_parts_and_respect_limits() {
    let related = mime_fixtures::related_cid_images("cid@example.test");
    let related = String::from_utf8(related.raw)
        .unwrap()
        .replace("Our logo", "Notre emblème");
    let named = mime_fixtures::rfc2231_name("filename@example.test");
    for bytes in [related.as_bytes(), &named.raw] {
        // Exercise incomplete headers, UTF-8, entities, boundaries and transfer
        // encoding, including a disconnect at any byte in either fixture.
        for end in 0..=bytes.len() {
            let raw = &bytes[..end];
            let mail = received(raw);
            let (id, fetched, _) = fetched_body_parts(raw, false, true);
            let parts = mail.parts.unwrap();
            if let Some(id) = id {
                assert_eq!(id, mail.headers.message_id, "prefix of {end} bytes");
            }
            assert_eq!(parts, fetched, "prefix of {end} bytes");
            assert!(parts.mime_parts.len() <= MAX_MIME_PARTS);
            assert!(mail.snippet.len() <= SNIPPET_BYTES);
        }
    }
}
