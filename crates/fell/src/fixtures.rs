//! Fixture mailbox used until read-only IMAP is on main.
//!
//! Messages are written through the store. The window only reads them back.
//!
//! Reader walkthroughs in Inbox: “Q1 offsite: venue, budget and agenda”,
//! “Signal Shed project update”, “A letter from Alder Reach”, “The Silt &
//! Spindle bulletin: rooms for making”, “Fwd: Lease renewal terms”, and
//! “Pickup at the east gate”.

use fell_core::message::{Address, Message, MessageHeaders, MessageId, MessageParts, RemoteId};
use fell_core::{Account, AccountId, BackendKind, FixtureBackend, Store, ThreadId};
use fell_core::{SyncReport, sync_once};

use std::time::{SystemTime, UNIX_EPOCH};

pub fn fixture_account() -> Account {
    Account {
        id: AccountId("local".into()),
        display_name: "Tessa".into(),
        email: fell_core::DEMO_MAILBOX_ADDRESS.into(),
        backend_kind: BackendKind::Bridge,
    }
}

pub fn seed_if_empty(store: &Store, account: &Account) -> fell_core::Result<SyncReport> {
    if !store.list_threads(&account.id)?.is_empty() {
        return Ok(SyncReport::default());
    }
    let mut messages = fixture_messages(account);
    messages.extend(extra_messages(account, extra_count()));
    let backend = FixtureBackend { messages };
    sync_once(account, &backend, store)
}

/// `FELL_DEMO_EXTRA=N` pads a fresh demo mailbox with N plain inbox threads
/// below the fixtures, for frame-time runs that need a long list.
fn extra_count() -> usize {
    std::env::var("FELL_DEMO_EXTRA")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(0)
        .min(100_000)
}

const EXTRA_SENDERS: [(&str, &str); 6] = [
    ("Ada", "ada@harbor.test"),
    ("Build bot", "builds@harbor.test"),
    ("Mira", "mira@harbor.test"),
    ("Theo", "theo@harbor.test"),
    ("Calendar", "calendar@harbor.test"),
    ("Priya", "priya@harbor.test"),
];

const EXTRA_SUBJECTS: [&str; 6] = [
    "Weekly numbers",
    "Build passed on main",
    "Notes from the design review",
    "Can you look at this before Friday?",
    "Invitation: planning sync",
    "Draft of the release post",
];

fn extra_messages(account: &Account, count: usize) -> Vec<Message> {
    // Older than every fixture, so the fixtures stay on top.
    let base = now().saturating_sub(30 * 86_400);
    (0..count)
        .map(|index| {
            let (name, email) = EXTRA_SENDERS[index % EXTRA_SENDERS.len()];
            let subject = format!(
                "{} #{}",
                EXTRA_SUBJECTS[index % EXTRA_SUBJECTS.len()],
                index + 1
            );
            let id = MessageId::new(format!("extra-{index}@fell.test"));
            Message {
                account_id: account.id.clone(),
                headers: MessageHeaders {
                    message_id: id.clone(),
                    proton_conversation_id: None,
                    in_reply_to: None,
                    references: Vec::new(),
                    from: Address {
                        name: Some(name.into()),
                        email: email.into(),
                    },
                    subject,
                    date_unix: base.saturating_sub(index as i64 * 3_600),
                },
                remote_id: RemoteId(format!("fixture:extra-{index}")),
                thread_id: ThreadId::from_message_id(&id),
                snippet: "A filler thread for long-list runs.".into(),
                body_text: Some("A filler thread for long-list runs.".into()),
                unread: index % 3 == 0,
                folders: vec!["INBOX".into()],
                labels: Vec::new(),
                arrived_via: vec![account.email.clone()],
                to: vec![Address {
                    name: Some(account.display_name.clone()),
                    email: account.email.clone(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                starred: false,
                has_attachment: false,
                archived: false,
                snooze_until: None,
                list_id: None,
                reply_to: Some(Vec::new()),
                attachment_names: Vec::new(),
                parts: None,
            }
        })
        .collect()
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

struct DraftMail<'a> {
    id: &'static str,
    name: &'static str,
    email: &'static str,
    subject: &'a str,
    body: &'a str,
    ago: i64,
    unread: bool,
    folders: &'static [&'static str],
    labels: &'static [&'static str],
    reply_to: Option<&'static str>,
    proton: Option<&'static str>,
    starred: bool,
    attachment: bool,
}

fn fixture_messages(account: &Account) -> Vec<Message> {
    let stamp = now();
    let rows = [
        DraftMail {
            id: "pier-lanterns@fell.test",
            name: "Mira",
            email: "mira@harbor.test",
            subject: "Re: Pier lanterns",
            body: "Thursday works for me.\n\nI’ll bring the lanterns.\n\nMeet you by the pier.\n\n-- \nMira\nHarbor volunteer\nPier crew\n\nOn Monday, Jo <jo@harbor.test> wrote:\n> Could you bring the lanterns on Thursday? Here’s the pier plan.",
            ago: 8 * 60,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "cabin-1@fell.test",
            name: "Tessa",
            email: "tessa@harbor.test",
            subject: "Cabin weekend",
            body: "Did the cabin come through? I can drive if you sort the food.",
            ago: 26 * 3600 + 20 * 60,
            unread: false,
            folders: &["Sent"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "cabin-2@fell.test",
            name: "Ada",
            email: "ada@harbor.test",
            subject: "Re: Cabin weekend",
            body: "Tessa,\n\nThe cabin is ours for the 14th to the 16th. A few things before we go:\n\n* Bring the good headlamp; the path from the car is dark.\n* Maya has the key. She gets there Friday at 6.\n* Firewood is on the porch, and there is more in the shed.\n\nThe map is below, and the booking is here if you want to check the dates.\n\nCan't wait.\n\n-- \nAda\nField notes, mostly\nnotes.harbor.test\n\nOn Mon, Nov 16, 2026 at 8:12 PM Tessa <tessa@harbor.test> wrote:\n> Did the cabin come through? I can drive if you sort the food.",
            ago: 25 * 60,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "dispatch-42@fell.test",
            name: "The Lakeside Dispatch",
            email: "news@dispatch.test",
            subject: "The week the river slowed",
            body: "The Lakeside Dispatch, issue 42: notes from the town by the water.\n\nThe week the river slowed. For three days the river barely moved.",
            ago: 90 * 60,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "venue-1@fell.test",
            name: "Priya Natarajan",
            email: "priya@harbor.test",
            subject: "Venue for the launch",
            body: "Two options: the hall on Mill Lane, or the back room at the library. Mill Lane is bigger.",
            ago: 30 * 3600,
            unread: false,
            folders: &["INBOX"],
            labels: &["work"],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "venue-2@fell.test",
            name: "Tessa",
            email: "tessa@harbor.test",
            subject: "Re: Venue for the launch",
            body: "Mill Lane works for me. Can you check they have a projector?\n\n> Two options: the hall on Mill Lane, or the back room at the library.",
            ago: 28 * 3600,
            unread: false,
            folders: &["Sent"],
            labels: &[],
            reply_to: Some("venue-1@fell.test"),
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "venue-3@fell.test",
            name: "Priya Natarajan",
            email: "priya@harbor.test",
            subject: "Re: Venue for the launch",
            body: "Booked. The hall on Mill Lane holds 80, and they'll leave the projector up for us.\nDeposit is paid; I'll send the receipt to Sam.\n\nGet Outlook for Android\n\nFrom: Tessa <tessa@harbor.test>\nSent: Tuesday, November 17, 2026 4:02 PM\nTo: Priya Natarajan <priya@harbor.test>\nSubject: Re: Venue for the launch\n\nMill Lane works for me. Can you check they have a projector?",
            ago: 3 * 3600 + 30 * 60,
            unread: false,
            folders: &["INBOX"],
            labels: &["work"],
            reply_to: Some("venue-2@fell.test"),
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "offsite@fell.test",
            name: "Tessa",
            email: "tessa@harbor.test",
            subject: "Offsite plan for March",
            body: "Booked the lodge for the 12th to the 14th. Agenda to follow; send me anything you want on it by Friday.",
            ago: 5 * 60,
            unread: false,
            // Sent to the team list, which delivers a copy back to the inbox.
            folders: &["Sent", "INBOX"],
            labels: &["work"],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "thread-a-1@fell.test",
            name: "Ruben",
            email: "ruben@harbor.test",
            subject: "Sent copies in the thread",
            body: "Can we keep Sent in the thread?\n\nI don't want a second sidebar for it.",
            ago: 2 * 86_400,
            unread: false,
            folders: &["INBOX"],
            labels: &["work"],
            reply_to: None,
            proton: Some("sent-copies"),
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "thread-a-2@fell.test",
            name: "Tessa",
            email: "tessa@harbor.test",
            subject: "Re: Sent copies in the thread",
            body: "The list stays one folder wide. Your reply in Sent still shows up here.\n\n-- \nTessa\n\n> Can we keep Sent in the thread?",
            ago: 86_400,
            unread: false,
            folders: &["Sent"],
            labels: &["work"],
            reply_to: Some("thread-a-1@fell.test"),
            proton: Some("sent-copies"),
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "thread-a-3@fell.test",
            name: "Ruben",
            email: "ruben@harbor.test",
            subject: "Re: Sent copies in the thread",
            body: "Yes. m moves the copies in this folder. The Sent copy stays in Sent.\n\n-- \nRuben\n\n> Can we keep Sent in the thread?\n> I don't want a second sidebar for it.\n>> The list stays one folder wide.\n> > Your reply in Sent still shows up here.",
            ago: 12 * 60,
            unread: true,
            folders: &["INBOX"],
            labels: &["work"],
            reply_to: Some("thread-a-2@fell.test"),
            proton: Some("sent-copies"),
            starred: true,
            attachment: false,
        },
        DraftMail {
            id: "rows@fell.test",
            name: "Ada",
            email: "ada@harbor.test",
            subject: "Row height for the inbox",
            body: "Two lines is enough. Here are the numbers from the test, so you can check me:\n\nDensity | Row height | Rows on screen | Notes\nCompact | 44 px | 19 | Snippet cut early on narrow tiles\nDefault | 52 px | 16 | Who, then subject and snippet\nRoomy | 64 px | 13 | Feels slow with j held down\n\nWhat I'd do, in order:\n\n1. Ship Default.\n2. Keep Compact behind a setting.\n3. Drop Roomy.\n\nThe paperclip is the diagram; the spec is on the wiki.\n\nOn Sun, Nov 15, 2026 at 9:02 AM Tessa <tessa@harbor.test> wrote:\n> How many lines should a row be?",
            ago: 40 * 60,
            unread: true,
            folders: &["INBOX"],
            labels: &["design"],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: true,
        },
        DraftMail {
            id: "narrow@fell.test",
            name: "Maya",
            email: "maya@harbor.test",
            subject: "Narrow window check",
            body: "When the tile gets narrow, show one pane. Enter opens, Esc comes back.",
            ago: 2 * 3600,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "bridge@fell.test",
            name: "Ruben",
            email: "ruben@harbor.test",
            subject: "Bridge on port 1143",
            body: "STARTTLS before LOGIN. The UI should not wait on it.",
            ago: 3 * 3600,
            unread: false,
            folders: &["INBOX"],
            labels: &["work"],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "dinner@fell.test",
            name: "Sam",
            email: "sam@harbor.test",
            subject: "Thursday dinner",
            body: "Same place as last time, 7pm. I'll grab the corner table.",
            ago: 26 * 3600,
            unread: false,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "tiles@fell.test",
            name: "Maya",
            email: "maya@harbor.test",
            subject: "Hyprland tiles",
            body: "A half-width tile should not crush the split. One pane, same keys.",
            ago: 3 * 86_400,
            unread: false,
            folders: &["INBOX"],
            labels: &["design"],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "tickets@fell.test",
            name: "Maya",
            email: "maya@harbor.test",
            subject: "Tickets for Friday",
            body: "Two seats, aisle. I'll forward the PDF when it lands.",
            ago: 4 * 86_400,
            unread: false,
            folders: &["INBOX"],
            labels: &["travel"],
            reply_to: None,
            proton: None,
            starred: true,
            attachment: true,
        },
        DraftMail {
            id: "qresync@fell.test",
            name: "Ruben",
            email: "ruben@harbor.test",
            subject: "QRESYNC notes",
            body: "CONDSTORE when the server has it. Otherwise just the new UIDs.",
            ago: 5 * 86_400,
            unread: false,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "font@fell.test",
            name: "Ada",
            email: "ada@harbor.test",
            subject: "Font on Omarchy",
            body: "Use the UI face and the size Omarchy already set. Don't invent a third.",
            ago: 6 * 86_400,
            unread: false,
            folders: &["INBOX"],
            labels: &["design"],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "weekly@fell.test",
            name: "Weekly",
            email: "notes@harbor.test",
            subject: "Weekly notes",
            body: "A short note on native text.\n\nQuoted history stays folded.\n\n> older weekly\n> still folded",
            ago: 9 * 86_400,
            unread: false,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "labels@fell.test",
            name: "Ada",
            email: "ada@harbor.test",
            subject: "Labels are not folders",
            body: "A chip on the row, not a sidebar. Labels are ready to try.",
            ago: 8 * 86_400,
            unread: false,
            folders: &["INBOX"],
            labels: &["work", "design"],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "intro@fell.test",
            name: "Tessa",
            email: "tessa@harbor.test",
            subject: "Introducing Fell",
            body: "Threads first, local store, no send from the agent.",
            ago: 5 * 86_400,
            unread: false,
            folders: &["Sent"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "invoice@fell.test",
            name: "Tessa",
            email: "tessa@harbor.test",
            subject: "Re: Invoice",
            body: "Draft only. Not sent.",
            ago: 6 * 3600,
            unread: true,
            folders: &["Drafts"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "hosting@fell.test",
            name: "Sam",
            email: "sam@harbor.test",
            subject: "Old hosting bill",
            body: "Already paid. Sitting in Archive.",
            ago: 20 * 86_400,
            unread: false,
            folders: &["Archive"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "spam@fell.test",
            name: "Prize",
            email: "prize@example.test",
            subject: "You have won",
            body: "This stays in Spam.",
            ago: 12 * 86_400,
            unread: true,
            folders: &["Spam"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        // One mail from each family of the fell-render corpus, as their
        // clients and senders write them.
        DraftMail {
            id: "corpus-sale@fell.test",
            name: "Northpine Outfitters",
            email: "hello@email.northpine.example",
            subject: "Up to 30% off insulated jackets",
            body: "Our warmest jackets are up to 30% off until Sunday at midnight.",
            ago: 240,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-rota@fell.test",
            name: "Teo Marsh",
            email: "teo@harbour.example.org",
            subject: "Re: Rota for the open day",
            body: "Hi Ines, thanks for pulling the numbers together.",
            ago: 720,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-review@fell.test",
            name: "Lena Hart",
            email: "lena@studio.example.com",
            subject: "Re: Moving the review",
            body: "That works for me. I'll book the small room for the 3rd.",
            ago: 2400,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-saturday@fell.test",
            name: "Noor Achebe",
            email: "noor@example.net",
            subject: "Re: Saturday",
            body: "Yes, Saturday is fine. I'll bring the long table from the garage.",
            ago: 7200,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-desks@fell.test",
            name: "Ruth Allard",
            email: "ruth@example.org",
            subject: "RE: Desks for the second floor",
            body: "Hi Sven, thanks, the revised quote works for us.",
            ago: 10800,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-keys@fell.test",
            name: "Mira Solberg",
            email: "mira@proton.example",
            subject: "Re: Keys",
            body: "Hi Jun, the keys are under the blue pot by the back door.",
            ago: 14400,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-backup@fell.test",
            name: "Hanne Berg",
            email: "hanne@library.example.org",
            subject: "Re: Backup",
            body: "Hi Oskar, I ran the backup script again last night.",
            ago: 18000,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-ferry@fell.test",
            name: "Bayline Ferries",
            email: "bookings@bayline.example",
            subject: "Booking confirmed: Harbour Town to Gull Island",
            body: "Your booking is confirmed. Your code is BX7-42QK.",
            ago: 21600,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-readings@fell.test",
            name: "Ola Brenne",
            email: "ola@weather.example.org",
            subject: "October readings",
            body: "Here are the station readings for October.",
            ago: 25200,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-relay@fell.test",
            name: "Kai Moreno",
            email: "kai@ops.example.com",
            subject: "Relay deploy failed again",
            body: "The relay deploy failed again at 22:14.",
            ago: 28800,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-lecture@fell.test",
            name: "Yael Dagan",
            email: "yael@kehila.example",
            subject: "Re: הרצאה ביום חמישי",
            body: "שלום אבי, ההרצאה ביום חמישי מתחילה בשעה 18:00.",
            ago: 32400,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-scanner@fell.test",
            name: "Hanne Berg",
            email: "hanne@library.example.org",
            subject: "Re: Moving the scanner",
            body: "Monday is fine. It only needs the afternoon once the cart is free.",
            ago: 36000,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-checklist@fell.test",
            name: "Dee Okoro",
            email: "dee@harbour.example.org",
            subject: "Re: Boat checklist",
            body: "Answers inline.",
            ago: 39600,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-desks-fw@fell.test",
            name: "Ruth Allard",
            email: "ruth@example.org",
            subject: "FW: Chairs for the meeting room",
            body: "The quote for the new chairs is below.",
            ago: 43200,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-proofs@fell.test",
            name: "Lena Hart",
            email: "lena@studio.example.com",
            subject: "Fwd: Print proofs ready",
            body: "Ana, these are for the catalogue.",
            ago: 46800,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-kale@fell.test",
            name: "Noor Achebe",
            email: "noor@example.net",
            subject: "The allotment this morning",
            body: "Look at the frost on the kale!",
            ago: 50400,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-visit@fell.test",
            name: "Pia Lund",
            email: "pia@works.example.com",
            subject: "Visit on Thursday",
            body: "Thursday at 14:00 works for the site visit.",
            ago: 54000,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-meeting@fell.test",
            name: "佐藤 美咲",
            email: "misaki@example.jp.example",
            subject: "来週の打ち合わせ",
            body: "武田さん お疲れさまです。",
            ago: 57600,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-briefing@fell.test",
            name: "Ines Varga",
            email: "ines@harbour.example.org",
            subject: "Invitation: Open day briefing @ Thu 26 Nov 2026 18:00 - 19:00 (GMT)",
            body: "Open day briefing",
            ago: 61200,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-relay-2@fell.test",
            name: "Kai Moreno",
            email: "kai@ops.example.com",
            subject: "Re: Relay deploy failed again",
            body: "Staging is on retries = 5 now.",
            ago: 64800,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "corpus-signin@fell.test",
            name: "Bayline Ferries",
            email: "bookings@bayline.example",
            subject: "Your sign-in code",
            body: "Use this code to sign in to your Bayline account.",
            ago: 68400,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
    ];
    let mut messages: Vec<_> = rows
        .into_iter()
        .map(|row| message(account, stamp, row))
        .collect();
    messages.extend(realistic_messages(account, stamp));
    messages
}

// The round-one replay opens its existing first eleven Inbox rows by position.
// These six conversations start immediately below them, within the last day.
fn realistic_messages(account: &Account, stamp: i64) -> Vec<Message> {
    let mut messages = reply_chain(account, stamp, OFFSITE_SUBJECT, OFFSITE);
    messages.extend(reply_chain(
        account,
        stamp,
        "Pickup at the east gate",
        PICKUP,
    ));
    let standalone = [
        DraftMail {
            id: "signal-shed-update@fell.test",
            name: "Liora Wren",
            email: "liora@harbor.test",
            subject: "Signal Shed project update",
            body: SIGNAL_SHED_UPDATE,
            ago: 130 * 60,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "alder-reach-letter@fell.test",
            name: "Ivo Alder",
            email: "ivo@alder-reach.example",
            subject: "A letter from Alder Reach",
            body: ALDER_REACH_LETTER,
            ago: 135 * 60,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "silt-and-spindle@fell.test",
            name: "The Silt & Spindle Bulletin",
            email: "bulletin@silt-spindle.example",
            subject: "The Silt & Spindle bulletin: rooms for making",
            body: "The cold-month issue: three places to make things together.",
            ago: 140 * 60,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        DraftMail {
            id: "lease-renewal-forward@fell.test",
            name: "Pella Venn",
            email: "pella@harbor.test",
            subject: "Fwd: Lease renewal terms",
            body: LEASE_FORWARD,
            ago: 145 * 60,
            unread: true,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
        // Oldest and read, so the rows and the unread count above stay put.
        DraftMail {
            id: "reading-room-lunch-forward@fell.test",
            name: "Ada",
            email: "ada@harbor.test",
            subject: "Re: Lunch for the reading room",
            body: READING_ROOM_LUNCH,
            ago: 10 * 86_400,
            unread: false,
            folders: &["INBOX"],
            labels: &[],
            reply_to: None,
            proton: None,
            starred: false,
            attachment: false,
        },
    ];
    messages.extend(
        standalone
            .into_iter()
            .map(|row| message(account, stamp, row)),
    );
    messages
}

type Person = (&'static str, &'static str);

struct ThreadMail {
    id: &'static str,
    from: Person,
    minutes_ago: i64,
    body: &'static str,
    signature: Option<&'static str>,
    quote: Option<QuoteStyle>,
    unread: bool,
    attachment: bool,
}

enum QuoteStyle {
    Gmail,
    Outlook,
}

/// A linear reply-all exchange. Each recipient list excludes its sender, and
/// References lists every ancestor in order. Quote the preceding message's
/// entire body so its headers, footers and older quotes carry forward.
fn reply_chain(account: &Account, stamp: i64, subject: &str, rows: &[ThreadMail]) -> Vec<Message> {
    let reply_subject = format!("Re: {subject}");
    let mut participants = Vec::new();
    for row in rows {
        if !participants.contains(&row.from) {
            participants.push(row.from);
        }
    }
    let mut messages: Vec<Message> = Vec::with_capacity(rows.len());
    for row in rows {
        let prior = messages.last();
        let mut body = row.body.to_string();
        if let Some(signature) = row.signature {
            body.push_str("\n\n");
            body.push_str(signature);
        }
        if let (Some(style), Some(parent)) = (&row.quote, prior) {
            quote_parent(&mut body, style, parent);
        }
        let mut mail = message(
            account,
            stamp,
            DraftMail {
                id: row.id,
                name: row.from.0,
                email: row.from.1,
                subject: if prior.is_some() {
                    &reply_subject
                } else {
                    subject
                },
                body: &body,
                ago: row.minutes_ago * 60,
                unread: row.unread,
                folders: if row.from.1 == account.email {
                    &["Sent"]
                } else {
                    &["INBOX"]
                },
                labels: &[],
                reply_to: None,
                proton: None,
                starred: false,
                attachment: row.attachment,
            },
        );
        mail.headers.in_reply_to = prior.map(|m| m.headers.message_id.clone());
        mail.headers.references = messages
            .iter()
            .map(|m| m.headers.message_id.clone())
            .collect();
        mail.to = participants
            .iter()
            .filter(|person| **person != row.from)
            .map(|(name, email)| Address {
                name: Some((*name).into()),
                email: (*email).into(),
            })
            .collect();
        messages.push(mail);
    }
    messages
}

fn quote_parent(body: &mut String, style: &QuoteStyle, parent: &Message) {
    use std::fmt::Write as _;
    let headers = &parent.headers;
    let from = headers.from.name.as_deref().unwrap_or(&headers.from.email);
    let email = &headers.from.email;
    let time = quote_date(headers.date_unix, style);
    let previous = parent.body_text.as_deref().unwrap_or_default();
    match style {
        QuoteStyle::Gmail => {
            write!(body, "\n\nOn {time}, {from} <{email}> wrote:").unwrap();
            for line in previous.lines() {
                body.push_str("\n>");
                if !line.is_empty() {
                    body.push(' ');
                    body.push_str(line);
                }
            }
        }
        QuoteStyle::Outlook => {
            let to = parent
                .to
                .iter()
                .map(|a| a.email.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            write!(
                body,
                "\n\nFrom: {from} <{email}>\nSent: {time}\nTo: {to}\nSubject: {}\n\n{previous}",
                headers.subject,
            )
            .unwrap();
        }
    }
}

fn quote_date(unix: i64, style: &QuoteStyle) -> String {
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];

    let mut date = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: Both pointers are valid for the call. A non-null return means
    // gmtime_r initialized the output with the date in UTC.
    let date = unsafe {
        assert!(!libc::gmtime_r(&unix, date.as_mut_ptr()).is_null());
        date.assume_init()
    };
    let weekday = DAYS[date.tm_wday as usize];
    let month = MONTHS[date.tm_mon as usize];
    let day = date.tm_mday;
    let year = date.tm_year + 1900;
    let hour = (date.tm_hour + 11) % 12 + 1;
    let minute = date.tm_min;
    let period = if date.tm_hour < 12 { "AM" } else { "PM" };
    let clock = format!("{hour}:{minute:02} {period} UTC");
    match style {
        QuoteStyle::Gmail => format!(
            "{}, {} {day}, {year} at {clock}",
            &weekday[..3],
            &month[..3]
        ),
        QuoteStyle::Outlook => format!("{weekday}, {month} {day}, {year} {clock}"),
    }
}

const TESSA: Person = ("Tessa", "tessa@harbor.test");
const RUBEN: Person = ("Ruben", "ruben@harbor.test");
const PRIYA: Person = ("Priya Natarajan", "priya@harbor.test");
const ADA: Person = ("Ada", "ada@harbor.test");
const NOOR: Person = ("Noor Achebe", "noor@harbor.test");
const NERIN: Person = ("Nerin Pell", "nerin@bracken-quay.example");

const OFFSITE_SUBJECT: &str = "Q1 offsite: venue, budget and agenda";

const PRIYA_SIGNATURE: &str = "-- \nPriya Natarajan\nOperations Lead, Harbor Field Office\n+1 (202) 555-0138\n41 Example Way, Suite 3, Lowmere\nhttps://harbor.test/operations";
const NERIN_SIGNATURE: &str = "-- \nNerin Pell\nBookings Coordinator, Bracken Quay Workshop\n+1 (202) 555-0146\n18 Example Quay, Workshop 2, Bracken Reach\nhttps://bracken-quay.example/visits\n\nThis email and any attachments are confidential.\nThey are intended solely for the named recipients.\nIf you received this message in error, please notify the sender.\nDo not copy, distribute or rely on the contents.\nPlease delete the message and any copies from your system.";

const OFFSITE: &[ThreadMail] = &[
    ThreadMail {
        id: "offsite-q1-01@fell.test",
        from: TESSA,
        minutes_ago: 22 * 60,
        body: "Hi everyone,\n\nCan we settle the March offsite today? Bracken Quay Workshop and the Lowmere Reading Room both have an opening on March 18. I'd like a room where we can leave work up on the walls through lunch, with a quiet corner for calls.\n\nRuben, could you check the full cost with lunch and a contingency? Ada and Noor, please sketch a morning that gives each group time to leave with a decision. Nerin, can you tell us what the workshop hire includes?\n\nI'm aiming for 28 people. A proposed start time would help me write the calendar hold.\n\nThanks,\nTessa",
        signature: None,
        quote: None,
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "offsite-q1-02@fell.test",
        from: RUBEN,
        minutes_ago: 21 * 60,
        body: "I'd hold $5,200 until we know whether the room rates include tables and setup. Lowmere looks cheaper on paper, but its rate sheet charges for every extra hour.\n\nCan we keep at least $350 unassigned for travel and dietary changes?",
        signature: None,
        quote: Some(QuoteStyle::Gmail),
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "offsite-q1-03@fell.test",
        from: PRIYA,
        minutes_ago: 20 * 60,
        body: "A ceiling of $4,800 is workable if we use the room's own tables and order lunch directly. I'd rather keep the travel reserve in that number than ask for a second approval.",
        signature: Some(PRIYA_SIGNATURE),
        quote: Some(QuoteStyle::Outlook),
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "offsite-q1-04@fell.test",
        from: ADA,
        minutes_ago: 19 * 60,
        body: "Could we start at 9:30? The first train from Alder Reach gets to the quay at 9:02. I'd use the first half hour to read the proposals quietly, then give the two groups separate walls to work on.\n\nPlease keep the first half hour free of presentations. Anyone on that train needs time to get a coat off and find a seat.",
        signature: None,
        quote: Some(QuoteStyle::Gmail),
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "offsite-q1-05@fell.test",
        from: NOOR,
        minutes_ago: 18 * 60,
        body: "9:30 works. I'll lead the second group if someone can put two pads and a roll of tape by the west wall.\n\nSent from my iPhone",
        signature: None,
        quote: Some(QuoteStyle::Gmail),
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "offsite-q1-06@fell.test",
        from: NERIN,
        minutes_ago: 16 * 60,
        body: "I've put a courtesy hold on the workshop for March 18. The $2,250 hire includes six tables, chairs, the projector, and a steward from 8:30 to 5. You can use the west wall and the pinboards. The side room has a door and enough space for two people on calls.\n\nOutside catering is fine. If the total exceeds 30, please let me know before we set the room.",
        signature: Some(NERIN_SIGNATURE),
        quote: Some(QuoteStyle::Outlook),
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "offsite-q1-07@fell.test",
        from: TESSA,
        minutes_ago: 10 * 60,
        body: r#"Forwarding the lunch quote below. At $840 delivered we can keep the reserve. Their runner can meet us at the courtyard door instead of blocking the accessible entrance.

---------- Forwarded message ---------
From: Vela Tarn <orders@juniper-ladle.example>
Date: Nov 24, 2026, 2:40 PM
Subject: Lunch for March 18
To: Tessa <tessa@harbor.test>

Hi Tessa,

Lunch for 28 is $840 including delivery. We'll label the vegetarian and dairy-free trays individually and can take headcount changes until two working days before. The driver can arrive at 11:50 if someone is there to receive the order.

Vela
Juniper Ladle Kitchen
https://juniper-ladle.example/orders"#,
        signature: None,
        quote: Some(QuoteStyle::Gmail),
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "offsite-q1-08@fell.test",
        from: RUBEN,
        minutes_ago: 8 * 60,
        body: "The venue, lunch and travel all fit under $4,800. Please use that as the cap. I moved the spare room line back into contingency.\n\nGet Outlook for Android",
        signature: None,
        quote: Some(QuoteStyle::Outlook),
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "offsite-q1-09@fell.test",
        from: NERIN,
        minutes_ago: 6 * 60,
        body: "I've changed the courtesy hold to a confirmed booking for Bracken Quay Workshop on March 18. The courtyard door is the right one for deliveries. Guests should use the ramp on Example Quay; the yard gate has a raised threshold.",
        signature: Some(NERIN_SIGNATURE),
        quote: Some(QuoteStyle::Outlook),
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "offsite-q1-10@fell.test",
        from: TESSA,
        minutes_ago: 4 * 60,
        body: "Thanks. I'll send one calendar hold and link Priya's agenda once it's ready. Two things to settle first:\n\nCan we leave both group boards up during lunch?\n\nWho will meet the lunch delivery at the courtyard door?\n\nIf we have both answers I'll put them in the notes so nobody has to dig through this thread.",
        signature: None,
        quote: Some(QuoteStyle::Gmail),
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "offsite-q1-11@fell.test",
        from: ADA,
        minutes_ago: 3 * 60,
        body: "Two answers below.\n\n> Can we leave both group boards up during lunch?\n\nYes. Nerin confirmed we can keep the west wall and the pinboards all day. I'll mark the two spaces before people arrive.\n\n> Who will meet the lunch delivery at the courtyard door?\n\nI'll meet the driver at 11:50. Noor can take the group outside while I set out the trays.\n\nThanks,\nAda",
        signature: None,
        quote: Some(QuoteStyle::Gmail),
        unread: true,
        attachment: false,
    },
    ThreadMail {
        id: "offsite-q1-12@fell.test",
        from: PRIYA,
        minutes_ago: 125,
        body: "Confirmed: Bracken Quay Workshop on March 18, a $4,800 budget cap, and a 9:30 start. The agenda and budget are attached.\n\nThe first half hour is quiet reading. Ada will meet lunch at the courtyard door at 11:50, and we can leave both group boards up over lunch.\n\nTessa, please send the calendar hold with the ramp entrance and the 9:30 start time. I'll send the headcount to Nerin two working days before.",
        signature: Some(PRIYA_SIGNATURE),
        quote: Some(QuoteStyle::Gmail),
        unread: true,
        attachment: true,
    },
];

const PICKUP: &[ThreadMail] = &[
    ThreadMail {
        id: "east-gate-01@fell.test",
        from: ADA,
        minutes_ago: 175,
        body: "The west gate's locked. Should I swing round to the east gate with the folding tables?\n\nSent from my iPhone",
        signature: None,
        quote: None,
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "east-gate-02@fell.test",
        from: TESSA,
        minutes_ago: 167,
        body: "Yes, east gate. Pull up by the green shed and I'll walk over.\n\nGet Outlook for Android",
        signature: None,
        quote: Some(QuoteStyle::Gmail),
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "east-gate-03@fell.test",
        from: ADA,
        minutes_ago: 161,
        body: "The shed with the rain barrel? I'm by that one now.\n\nSent from my iPhone",
        signature: None,
        quote: Some(QuoteStyle::Gmail),
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "east-gate-04@fell.test",
        from: TESSA,
        minutes_ago: 156,
        body: "That's it. I'll bring the short trolley.\n\nGet Outlook for Android",
        signature: None,
        quote: Some(QuoteStyle::Gmail),
        unread: false,
        attachment: false,
    },
    ThreadMail {
        id: "east-gate-05@fell.test",
        from: ADA,
        minutes_ago: 150,
        body: "I see you. I'll open the boot.\n\nSent from my iPhone",
        signature: None,
        quote: Some(QuoteStyle::Gmail),
        unread: true,
        attachment: false,
    },
];

const SIGNAL_SHED_UPDATE: &str = r#"Hi Tessa,

We finished the first public trial at the Signal Shed on Friday. Forty-six people came through in three hours, which was more than we expected on a wet afternoon. The room stayed quiet enough for the repair table to work while the induction was running. We got a useful list of small things to fix before we commit to a regular opening: where people leave wet coats, how we hand out tools, and what to say when the room is at capacity. I’ve written down what happened and what I need from you this week.

What worked

The biggest improvement was moving the welcome desk away from the door. Our first layout left visitors standing in the rain while someone found their name. This time people could come in, put down a bag, and look at the workbench before deciding what they wanted to do. The desk volunteer still had a clear view of the entrance. Bren thought we might miss someone asking for help, so we tried putting a little notice at the workbench. Three people pointed to it while asking who could check their lamp, which seemed like the right sort of use.

The parts trays also saved a surprising amount of time. Before we opened, Sal sorted the fasteners by size and taped a sample to the front of each drawer. Nobody had to explain the sizing chart. The box of odd fittings was still useful, especially for the old sewing case that came in after lunch, but having it off to the side stopped it becoming the first place everyone looked.

What to change before the next opening

1. Put a shallow drip tray under the coat rail and move the spare stools to the east wall. At the busiest point two volunteers were drying the floor instead of helping at the tables.
2. Put the four most borrowed tools on the pegboard by the desk. Keep the stock cupboard closed during a session and ask one person to track the rest on the paper checkout sheet.
3. Try a numbered waiting list at the door. People can take a walk without losing their turn. Write the approximate wait beside the number and update it when a table clears.
4. Do a short walk-through with both new volunteers before the room opens. Last week the demonstration ran long and they had to work out the closing routine while people were still bringing tools back.

Budget and timing

We have $860 left in the setup budget. The drip tray and a second task light should come to about $110. I’d like to spend another $90 on the pegboard and hooks, leaving the rest for replacement parts and the electrician’s follow-up. The task light on the far table flickered twice when we used the left outlet. Bren put a label over that socket, and the electrician can look at it next Thursday morning. We can run the next session on the right side of that table in the meantime.

I’m proposing another trial on the second Saturday of the month, with bookings for the first hour only. We can take walk-ins after that and judge whether a booking system is helping. If the opening is as busy as Friday, a second person at the front desk would help more than a third person at the repair tables. Sal has offered to swap places with Bren after lunch so they both get experience in that role.

Decisions for Tuesday

Please confirm whether I can order the tray, light and pegboard this week. I also need your call on the Saturday date before I ask the volunteers to hold it. If you’d rather wait for the electrician, I can pencil in the following weekend and leave bookings closed. I’ll bring a revised floor plan and the notes from the visitor cards to our check-in. I’m still waiting on two of the volunteers to send their handover notes, but there’s enough here to price the changes and pick a date.

Thanks for giving us the full afternoon to try it. It felt like the first time we could hear how people actually used the room.

Liora"#;

const ALDER_REACH_LETTER: &str = r#"Dear Tessa,

The kitchen window finally shuts all the way. I found a sliver of paint wedged behind the catch, which means I spent most of November putting a folded dish towel in the gap for no reason. The house is so quiet without the little whistle that I turned the radio on while I made breakfast. By Thursday, of course, I had got used to the quiet and switched it off again.

I walked down to the old landing yesterday, the long way round by the allotments. Someone has mended the fence with a length of blue rope and planted bulbs under the bench. I couldn’t tell what sort they were. There was a note asking people to leave the patch alone until spring, written on the back of a lid, with a little drawing of the bench so no one would mistake which patch it meant.

Marn came by with a celeriac and stayed to help move the armchair away from the radiator. It took us longer than either of us wants to admit. We kept getting its back leg caught on the edge of the rug, and when we finally got it into the corner we found that the reading lamp cord wouldn’t reach. It’s still there. I read by the window in the afternoon and tell myself I meant to do it that way.

Do you remember the green bowl with the little chip where you could put your thumb? I thought I’d left it at the old house. It turned up inside a hatbox under a pile of paper sewing patterns. There were also two of the paper boats you folded on the ferry, crushed nearly flat. I put those in the bowl and left it on the shelf. It looks as though they’re waiting for water.

On Saturday the baker let me help fold the last of the breakfast buns. His daughter has worked out how to tuck the ends under with one hand. I couldn’t do it even with two, and my tray came out with every bun leaning the same way. She put one aside for me with a scrap of paper that said ‘slight slope.’ It tasted the same as the others. I’m trying to take the hint.

There’s no rush to pick a weekend to visit. The little bedroom is painted now, and there’s a new hook behind the door at a height where a normal person can reach it. I still need to take the spare mattress upstairs. If you want to come on the evening train, tell me which carriage you’re in and I’ll wait by the ramp with a flask. Last time I stood at the wrong end and watched you get off in the rain.

I started your book in the middle because a bus ticket was tucked into page ninety. Whoever had it before us had drawn a tiny map on the back of the ticket. It goes from a fountain to a place marked ‘stairs, then left’ and ends there. The chapter was about someone forgetting the name of a street. I thought you would like that. I’ve put the ticket back where it was.

Send me the name of the color you chose for your hallway when you have a minute. I keep picturing it as a soft blue, but I think that’s only because I can see the rope on the fence from here. I hope the move has settled enough that you can sit down and drink a cup of something before you notice another box.

Love,
Ivo"#;

const LEASE_FORWARD: &str = r#"Tessa,

Here’s the renewal note from the yard office. Would you look at the notice period before I put it in our folder? I’ll ask them for a corrected addendum if they’ve carried last year’s dates across.

Thanks,
Pella

---------- Forwarded message ---------
From: Saren Voss <leasing@fenlock-yard.example>
Date: Nov 30, 2026, 10:16 AM
Subject: Lease renewal terms
To: Pella Venn <pella@harbor.test>

Hi Pella,

We can renew the lease for Unit 4 at Fenlock Yard from April 1 for twelve months. The monthly rent would be $1,180, with the same deposit and no new setup fee. The bicycle store and the shared back room are included on the current terms.

If you’d like to renew, please reply by February 16. Either party can give 60 days’ written notice before the end of the new term. Let me know if you need another set of keys listed on the addendum.

--
Saren Voss
Property Coordinator, Fenlock Yard Office
+1 (202) 555-0162
27 Example Court, Fenlock
https://fenlock-yard.example/tenants

This email and any attachments are confidential.
They are intended solely for the named recipients.
If you received this message in error, please notify the sender.
Do not copy or distribute the contents.
Please delete the message and any copies from your system."#;

/// A Gmail reply that quotes the question, then forwards the answer.
const READING_ROOM_LUNCH: &str = r#"Here's the caterer's quote you asked for. It fits under the cap, so I'd book it.

On Tue, Dec 1, 2026 at 9:10 AM Tessa <tessa@harbor.test> wrote:
> Could you send me the caterer's quote for the reading room before Friday?
> Ruben needs it for the budget.
>
> Tessa

---------- Forwarded message ---------
From: Vela Tarn <orders@juniper-ladle.example>
Date: Nov 30, 2026, 4:05 PM
Subject: Lunch for the reading room
To: Ada <ada@harbor.test>

Hi Ada,

Lunch for 18 is $560 including delivery. We can bring it up the side stairs at 12:15 and collect the trays at 3.

Vela
Juniper Ladle Kitchen"#;

const SILT_AND_SPINDLE_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>The Silt &amp; Spindle Bulletin</title>
</head>
<body style="margin:0;background:#e8e3d9;">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0">
<tr><td align="center">
  <table role="presentation" width="560" cellpadding="0" cellspacing="0" style="width:100%;max-width:560px;background:#f9f6ee;color:#27241d;font-family:Georgia,serif;text-align:left;">
    <tr><td style="padding:22px 28px;background:#263d35;color:#fff;">
      <img src="https://media.silt-spindle.example/bulletin/masthead.png" width="196" height="48" alt="Silt &amp; Spindle masthead" style="display:block;">
    </td></tr>
    <tr><td style="padding:24px 28px;background:#d9e3d7;">
      <p style="margin:0;font:14px sans-serif;">THE SILT &amp; SPINDLE BULLETIN · COLD-MONTH ISSUE</p>
      <h1 style="margin:12px 0;font-size:34px;line-height:1.1;">Rooms for making</h1>
      <p style="margin:0;font-size:17px;line-height:1.5;">Three places to make things together, from a dry space for patching sails to a library where you can borrow the tools as well as the books.</p>
    </td></tr>
    <tr><td style="padding:20px 28px;border-bottom:1px solid #cbc6b8;">
      <h2 style="margin:0;font-size:23px;">A new home for the mending table</h2>
      <p style="margin:8px 0;line-height:1.45;">The room above the reeds already has light from both sides and a tabletop wide enough to unroll a sail. We asked the volunteers how they planned an afternoon for beginners.</p>
      <a href="https://silt-spindle.example/stories/mending-table" style="color:#285845;">Read more</a>
    </td></tr>
    <tr><td style="padding:20px 28px;border-bottom:1px solid #cbc6b8;">
      <h2 style="margin:0;font-size:23px;">The tools on the second shelf</h2>
      <p style="margin:8px 0;line-height:1.45;">At the Lowmere reading room, a library card now gets you a hand drill or a set of clamps. The librarian shows us how to get a clean cut with a borrowed saw.</p>
      <a href="https://silt-spindle.example/stories/second-shelf" style="color:#285845;">Read more</a>
    </td></tr>
    <tr><td style="padding:20px 28px;">
      <h2 style="margin:0;font-size:23px;">Under the kiln awning</h2>
      <p style="margin:8px 0;line-height:1.45;">The potters at Willow Cut will fire a batch of small bowls this month. Bring a piece, leave your name, and come back when the chalkboard says the kiln has cooled.</p>
      <a href="https://silt-spindle.example/stories/kiln-awning" style="color:#285845;">Read more</a>
    </td></tr>
    <tr><td style="padding:20px 28px;background:#263d35;color:#fff;font:14px/1.5 sans-serif;">
      You signed up for the bulletin at a Silt &amp; Spindle open table.<br>
      Silt &amp; Spindle, 14 Example Wharf, Bracken Reach<br>
      <a href="https://silt-spindle.example/unsubscribe" style="color:#fff;">Unsubscribe</a>
    </td></tr>
  </table>
</td></tr>
</table>
</body>
</html>"#;

/// Who each fixture message went to. Mail to the person by default, and a
/// longer list on the first thread so the conversation shows cc, "+N more",
/// and the Bcc Fell keeps on the person's own sent copy.
type People = &'static [(&'static str, &'static str)];

fn recipients(row: &DraftMail<'_>, me: &str) -> (People, People, People) {
    const TEAM: People = &[("Ada", "ada@harbor.test"), ("Maya", "maya@harbor.test")];
    const EVERYONE: People = &[
        ("Ada", "ada@harbor.test"),
        ("Maya", "maya@harbor.test"),
        ("Sam", "sam@harbor.test"),
        ("Priya Natarajan", "priya@harbor.test"),
    ];
    match row.id {
        "cabin-1@fell.test" => (&[("Ada", "ada@harbor.test")], &[], &[]),
        "thread-a-1@fell.test" => (&[("Tessa", "tessa@harbor.test")], TEAM, &[]),
        "thread-a-2@fell.test" => (
            &[("Ruben", "ruben@harbor.test")],
            TEAM,
            &[("Sam", "sam@harbor.test")],
        ),
        "thread-a-3@fell.test" => (&[("Tessa", "tessa@harbor.test")], EVERYONE, &[]),
        "offsite@fell.test" => (
            &[("Ada", "ada@harbor.test")],
            &[
                ("Maya", "maya@harbor.test"),
                ("Sam", "sam@harbor.test"),
                ("Priya Natarajan", "priya@harbor.test"),
                ("Ruben", "ruben@harbor.test"),
                ("Bob Stone", "bob@harbor.test"),
                ("Lena Ortiz", "lena@harbor.test"),
            ],
            &[("Riya", "riya@harbor.test")],
        ),
        _ if row.email == me => (&[("Ruben", "ruben@harbor.test")], &[], &[]),
        _ => (&[("Tessa", "tessa@harbor.test")], &[], &[]),
    }
}

fn people(list: People) -> Vec<Address> {
    list.iter()
        .map(|(name, email)| Address {
            name: Some((*name).into()),
            email: (*email).into(),
        })
        .collect()
}

fn message(account: &Account, now: i64, row: DraftMail<'_>) -> Message {
    let (to, cc, bcc) = recipients(&row, &account.email);
    let references = row.reply_to.map(MessageId::new).into_iter().collect();
    Message {
        account_id: account.id.clone(),
        headers: MessageHeaders {
            message_id: MessageId::new(row.id),
            proton_conversation_id: row.proton.map(str::to_string),
            in_reply_to: row.reply_to.map(MessageId::new),
            references,
            from: Address {
                name: Some(row.name.into()),
                email: row.email.into(),
            },
            subject: row.subject.into(),
            date_unix: now.saturating_sub(row.ago),
        },
        remote_id: RemoteId(format!("fixture:{}", row.id)),
        thread_id: ThreadId::from_message_id(&MessageId::new(row.id)),
        snippet: first_line(row.body),
        body_text: Some(row.body.into()),
        unread: row.unread,
        folders: row
            .folders
            .iter()
            .map(|folder| (*folder).to_string())
            .collect(),
        labels: row
            .labels
            .iter()
            .map(|label| (*label).to_string())
            .collect(),
        arrived_via: vec![account.email.clone()],
        to: people(to),
        cc: people(cc),
        bcc: people(bcc),
        starred: row.starred,
        has_attachment: row.attachment,
        archived: false,
        snooze_until: None,
        list_id: None,
        reply_to: Some(reply_address(row.id)),
        attachment_names: attachment_names(&row),
        parts: Some(parts(&row)),
    }
}

/// Demo messages whose HTML is a fell-render corpus mail.
const CORPUS_MAIL: &[(&str, &str)] = &[
    ("corpus-sale@fell.test", "esp-marketing"),
    ("corpus-rota@fell.test", "gmail-reply-nested"),
    ("corpus-review@fell.test", "apple-mac-reply"),
    ("corpus-saturday@fell.test", "apple-iphone-reply"),
    ("corpus-desks@fell.test", "outlook-reply"),
    ("corpus-keys@fell.test", "proton-reply"),
    ("corpus-backup@fell.test", "thunderbird-reply"),
    ("corpus-ferry@fell.test", "esp-receipt"),
    ("corpus-readings@fell.test", "data-table"),
    ("corpus-relay@fell.test", "pre-code"),
    ("corpus-lecture@fell.test", "rtl-reply"),
    ("corpus-scanner@fell.test", "thunderbird-inline-reply"),
    ("corpus-checklist@fell.test", "gmail-inline-reply"),
    ("corpus-desks-fw@fell.test", "outlook-forward"),
    ("corpus-proofs@fell.test", "apple-forward"),
    ("corpus-kale@fell.test", "personal-photo"),
    ("corpus-visit@fell.test", "outlook-signature-logo"),
    ("corpus-meeting@fell.test", "cjk-note"),
    ("corpus-briefing@fell.test", "calendar-invite"),
    ("corpus-relay-2@fell.test", "webmail-gt-reply"),
    ("corpus-signin@fell.test", "otp-code"),
];

/// The parts sync would store: the HTML of the mail that has it, the plain
/// text of every message, and a newsletter's bulk headers.
fn parts(row: &DraftMail<'_>) -> MessageParts {
    if let Some((_, name)) = CORPUS_MAIL.iter().find(|(id, _)| *id == row.id)
        && let Some(mail) = fell_render::corpus()
            .into_iter()
            .find(|mail| mail.name == *name)
    {
        return MessageParts {
            html: Some(mail.html),
            plain: Some(row.body.to_string()),
            // Sync keeps the headers that mark bulk mail.
            bulk_headers: mail
                .headers
                .fields()
                .filter(|(name, value)| {
                    let mut one = fell_render::MailHeaders::new();
                    one.add(*name, *value);
                    one.is_bulk()
                })
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            trusted_sender_delivery: false,
            mime_parts: Vec::new(),
        };
    }
    let (html, bulk): (Option<&str>, &[(&str, &str)]) = match row.id {
        "pier-lanterns@fell.test" => (
            Some(include_str!(
                "../../fell-render/fixtures/web-gmail-reply.html"
            )),
            &[],
        ),
        "cabin-2@fell.test" => (Some(CABIN_REPLY_HTML), &[]),
        "dispatch-42@fell.test" => (
            Some(DISPATCH_HTML),
            &[
                (
                    "List-Unsubscribe",
                    "<https://dispatch.test/unsubscribe?u=demo>",
                ),
                ("Precedence", "bulk"),
            ],
        ),
        "venue-1@fell.test" => (Some(VENUE_FIRST_HTML), &[]),
        "rows@fell.test" => (Some(ROWS_REPLY_HTML), &[]),
        "venue-3@fell.test" => (Some(VENUE_REPLY_HTML), &[]),
        "silt-and-spindle@fell.test" => (
            Some(SILT_AND_SPINDLE_HTML),
            &[
                (
                    "List-Unsubscribe",
                    "<https://silt-spindle.example/unsubscribe>",
                ),
                ("Precedence", "bulk"),
            ],
        ),
        _ => (None, &[]),
    };
    MessageParts {
        html: html.map(str::to_string),
        // The newsletter sends HTML only, as many do.
        plain: (row.id != "dispatch-42@fell.test").then(|| row.body.to_string()),
        bulk_headers: bulk
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect(),
        trusted_sender_delivery: false,
        mime_parts: attachment_parts(row),
    }
}

/// The part list sync would store for a fixture's attachments, so the
/// row's paperclip and names come from it as they do for synced mail.
fn attachment_parts(row: &DraftMail<'_>) -> Vec<fell_core::MimePart> {
    attachments(row)
        .iter()
        .enumerate()
        .map(|(at, file)| fell_core::MimePart {
            section: (at + 2).to_string(),
            role: fell_core::PartRole::Attachment,
            mime_type: file.mime_type.into(),
            filename: Some(file.name.into()),
            size: file.size,
            // Base64 grows a part by a third.
            encoded_size: file.size.div_ceil(3) * 4,
            encoding: fell_core::TransferEncoding::default(),
            content_id: None,
            disposition: fell_core::Disposition::Attachment,
            nested: false,
        })
        .collect()
}

/// A reply as Gmail writes it: lists, a link, a remote image, a signature
/// after `-- `, and the earlier message in a `gmail_quote`.
const CABIN_REPLY_HTML: &str = r#"<div dir="ltr"><div>Tessa,</div><div><br></div><div>The cabin is ours for the <b>14th to the 16th</b>. A few things before we go:</div><ul><li>Bring the <i>good</i> headlamp; the path from the car is dark.</li><li>Maya has the key. She gets there Friday at 6.</li><li>Firewood is on the porch, and there is more in the shed.</li></ul><div>The map is below, and the booking is <a href="https://cabins.test/booking/4821">here</a> if you want to check the dates.</div><div><br></div><div><img src="https://cabins.test/map/lake-path.png" alt="Map of the lake path" width="480"></div><div><br></div><div>Can't wait.</div><div><br></div>-- <br><div dir="ltr" class="gmail_signature"><div>Ada</div><div>Field notes, mostly</div><div>notes.harbor.test</div></div></div><br><div class="gmail_quote gmail_quote_container"><div dir="ltr" class="gmail_attr">On Mon, Nov 16, 2026 at 8:12 PM Tessa &lt;tessa@harbor.test&gt; wrote:<br></div><blockquote class="gmail_quote" style="margin:0px 0px 0px 0.8ex;border-left:1px solid rgb(204,204,204);padding-left:1ex"><div dir="ltr">Did the cabin come through? I can drive if you sort the food.</div></blockquote></div>"#;

/// A newsletter as ESPs send them: a hidden preheader padded with
/// `&zwnj;&nbsp;`, nested presentation tables, remote images, a two-column
/// story row, a data table, social icons, fine print and an open-tracking
/// pixel, with bulk headers.
const DISPATCH_HTML: &str = r#"<!DOCTYPE html><html><head><meta charset="utf-8"><style>.btn a{color:#fff}</style></head>
<body style="margin:0;background:#eeeae2">
<span style="display:none;max-height:0;overflow:hidden">This week: low water, a new ferry timetable, and the reading hour moves to Wednesday.&#847;&zwnj;&nbsp;&#847;&zwnj;&nbsp;</span>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" style="background:#eeeae2"><tr><td align="center" style="padding:24px 12px">
<table role="presentation" width="600" cellpadding="0" cellspacing="0" style="background:#ffffff">
<tr><td style="padding:12px 24px;font-size:11px;color:#888">Having trouble reading this? <a href="https://dispatch.test/view/42">View it in your browser</a></td></tr>
<tr><td align="center" style="padding:20px 24px"><a href="https://dispatch.test/"><img src="https://cdn.dispatch.test/logo.png" width="180" height="40" alt="The Lakeside Dispatch"></a></td></tr>
<tr><td><img src="https://cdn.dispatch.test/hero-42.jpg" width="600" height="280" alt="Low water under the old pier" style="display:block"></td></tr>
<tr><td style="padding:28px 32px 8px;font-family:Georgia,serif">
<h1 style="font-size:30px;margin:0">The week the river slowed</h1>
<p style="font-size:17px;line-height:1.6;color:#333">For three days the river barely moved. The ferry ran on time anyway, and the bakery on Pier Street sold out of rye by nine. Down at the boatyard, Ines measured the water against the painted marks on the slipway and found it lower than any October she can remember, which is saying something after thirty-one years.</p>
<p style="font-size:17px;line-height:1.6;color:#333">The council says the weir upstream is working as it should. The anglers are less sure.</p>
</td></tr>
<tr><td align="center" style="padding:8px 32px 28px">
<table role="presentation" cellpadding="0" cellspacing="0"><tr><td class="btn" style="background:#1f4b6e;border-radius:4px;padding:12px 28px"><a href="https://dispatch.test/s/river" style="color:#ffffff;text-decoration:none;font-weight:bold">Read the full story &rarr;</a></td></tr></table>
</td></tr>
<tr><td style="padding:0 32px"><table role="presentation" width="100%" cellpadding="0" cellspacing="0"><tr>
<td width="50%" valign="top" style="padding:0 12px 24px 0"><img src="https://cdn.dispatch.test/ferry.jpg" width="260" height="160" alt="The morning ferry"><h3 style="font-family:Georgia,serif;margin:12px 0 4px">A new timetable</h3><p style="margin:0;font-size:15px;line-height:1.5">From Monday the first crossing leaves at 6:40, ten minutes earlier.</p><p style="margin:8px 0 0"><a href="https://dispatch.test/s/ferry">Timetable</a></p></td>
<td width="50%" valign="top" style="padding:0 0 24px 12px"><img src="https://cdn.dispatch.test/library.jpg" width="260" height="160" alt="The library steps"><h3 style="font-family:Georgia,serif;margin:12px 0 4px">Reading hour moves</h3><p style="margin:0;font-size:15px;line-height:1.5">Children's reading hour is now on Wednesdays at four, in the upstairs room.</p><p style="margin:8px 0 0"><a href="https://dispatch.test/s/library">Details</a></p></td>
</tr></table></td></tr>
<tr><td style="padding:0 32px 24px"><h2 style="font-family:Georgia,serif;font-size:20px">On the calendar</h2>
<table width="100%" cellpadding="6" cellspacing="0" style="font-size:15px;border-top:1px solid #ddd">
<tr><th align="left">Day</th><th align="left">What</th><th align="left">Where</th></tr>
<tr><td>Saturday</td><td>Boat swap</td><td>Old pier, 10am</td></tr>
<tr><td>Sunday</td><td>Choir</td><td>The square, 4pm</td></tr>
<tr><td>Wednesday</td><td>Reading hour</td><td>Library, 4pm</td></tr>
</table></td></tr>
<tr><td style="padding:0 32px 24px;font-family:Georgia,serif"><h2 style="font-size:20px">Letters</h2>
<blockquote style="border-left:3px solid #ccc;margin:0;padding-left:12px;font-style:italic">The new benches on the boardwalk are the best thing the council has done in years.</blockquote>
<p style="font-size:14px;color:#666">A reader on Dock Road</p></td></tr>
<tr><td align="center" style="padding:16px 32px;background:#f6f4ef">
<a href="https://social.test/dispatch"><img src="https://cdn.dispatch.test/i/mastodon.png" width="24" height="24" alt="Mastodon"></a>&nbsp;<a href="https://photos.test/dispatch"><img src="https://cdn.dispatch.test/i/photos.png" width="24" height="24" alt="Photos"></a>&nbsp;<a href="https://dispatch.test/rss"><img src="https://cdn.dispatch.test/i/rss.png" width="24" height="24" alt="RSS"></a>
</td></tr>
<tr><td align="center" style="padding:16px 32px 28px;font-size:11px;line-height:1.5;color:#999;background:#f6f4ef">
The Lakeside Dispatch &middot; 4 Quay Row, Lakeside &middot; You get this because you subscribed at dispatch.test.<br>
<a href="https://dispatch.test/prefs" style="color:#999">Preferences</a> &middot; <a href="https://dispatch.test/u?x=1" style="color:#999">Unsubscribe</a>
</td></tr>
</table><img src="https://t.dispatch.test/open.gif?u=1" width="1" height="1" alt="">
</td></tr></table></body></html>"#;

/// A Gmail reply with a data table, inline `<code>` inside a nested list,
/// a link and a nested quote.
const ROWS_REPLY_HTML: &str = r#"<div dir="ltr"><div>Two lines is enough. Here are the numbers from the test, so you can check me:</div><div><br></div>
<table border="1" cellpadding="4" style="border-collapse:collapse"><tr><th>Density</th><th>Row height</th><th>Rows on screen</th><th>Notes</th></tr>
<tr><td>Compact</td><td>44 px</td><td>19</td><td>Snippet cut early on narrow tiles</td></tr>
<tr><td>Default</td><td>52 px</td><td>16</td><td>Who, then subject and snippet</td></tr>
<tr><td>Roomy</td><td>64 px</td><td>13</td><td>Feels slow with j held down</td></tr></table>
<div><br></div><div>What I'd do, in order:</div>
<ol><li>Ship <b>Default</b>.</li><li>Keep <code>Compact</code> behind a setting.<ol><li>Only if someone asks.</li></ol></li><li>Drop Roomy.</li></ol>
<div>The paperclip is the diagram; the spec is <a href="https://design.test/rows">on the wiki</a>.</div>
<div><br></div><div class="gmail_quote"><div dir="ltr" class="gmail_attr">On Sun, Nov 15, 2026 at 9:02 AM Tessa &lt;tessa@harbor.test&gt; wrote:<br></div><blockquote class="gmail_quote" style="margin:0 0 0 .8ex;border-left:1px solid #ccc;padding-left:1ex">How many lines should a row be?<br><blockquote class="gmail_quote">Earlier: three felt like a lot.</blockquote></blockquote></div></div>"#;

const VENUE_FIRST_HTML: &str = r#"<div style="font-family:Aptos,sans-serif;font-size:12pt">Two options: the hall on <b>Mill Lane</b>, or the back room at the library. Mill Lane is bigger.</div><div><br></div><div id="ms-outlook-mobile-signature">Get Outlook for Android</div>"#;

/// Outlook's reply: no `>` and no blockquote, only a `From:` / `Sent:`
/// header over each earlier message.
const VENUE_REPLY_HTML: &str = r#"<div style="font-family:Aptos,sans-serif;font-size:12pt">Booked. The hall on Mill Lane holds 80, and they'll leave the projector up for us.</div><div style="font-family:Aptos,sans-serif;font-size:12pt">Deposit is paid; I'll send the receipt to Sam.</div><div><br></div><div id="ms-outlook-mobile-signature">Get Outlook for Android</div><div id="appendonsend"></div><hr style="display:inline-block;width:98%"><div id="divRplyFwdMsg" dir="ltr"><font face="Calibri, sans-serif" style="font-size:11pt"><b>From:</b> Tessa &lt;tessa@harbor.test&gt;<br><b>Sent:</b> Tuesday, November 17, 2026 4:02 PM<br><b>To:</b> Priya Natarajan &lt;priya@harbor.test&gt;<br><b>Subject:</b> Re: Venue for the launch</font><div>&nbsp;</div></div><div>Mill Lane works for me. Can you check they have a projector?</div><div><br></div><hr style="display:inline-block;width:98%"><div><font face="Calibri, sans-serif" style="font-size:11pt"><b>From:</b> Priya Natarajan &lt;priya@harbor.test&gt;<br><b>Sent:</b> Tuesday, November 17, 2026 11:40 AM<br><b>To:</b> Tessa &lt;tessa@harbor.test&gt;<br><b>Subject:</b> Venue for the launch</font></div><div>Two options: the hall on Mill Lane, or the back room at the library. Mill Lane is bigger.</div>"#;

/// The newsletter answers at its own address, so `r` on it shows Reply-To.
fn reply_address(id: &str) -> Vec<Address> {
    match id {
        "weekly@fell.test" => people(&[("Weekly replies", "weekly-replies@harbor.test")]),
        _ => Vec::new(),
    }
}

/// Names for the fixture attachments, as a forward lists them.
/// A demo attachment as sync would describe it, with a believable size.
struct FixtureFile {
    name: &'static str,
    mime_type: &'static str,
    size: u64,
}

fn attachments(row: &DraftMail<'_>) -> &'static [FixtureFile] {
    if !row.attachment {
        return &[];
    }
    match row.id {
        "rows@fell.test" => &[FixtureFile {
            name: "inbox-rows.png",
            mime_type: "image/png",
            size: 186_204,
        }],
        "tickets@fell.test" => &[
            FixtureFile {
                name: "tickets-friday.pdf",
                mime_type: "application/pdf",
                size: 94_731,
            },
            FixtureFile {
                name: "seat-map.png",
                mime_type: "image/png",
                size: 412_877,
            },
        ],
        "offsite-q1-12@fell.test" => &[
            FixtureFile {
                name: "q1-offsite-agenda.pdf",
                mime_type: "application/pdf",
                size: 248_391,
            },
            FixtureFile {
                name: "q1-offsite-budget.xlsx",
                mime_type: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                size: 38_620,
            },
        ],
        _ => &[FixtureFile {
            name: "attachment",
            mime_type: "application/octet-stream",
            size: 24_576,
        }],
    }
}

fn attachment_names(row: &DraftMail<'_>) -> Vec<String> {
    attachments(row)
        .iter()
        .map(|file| file.name.to_string())
        .collect()
}

fn first_line(body: &str) -> String {
    body.lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the project update breaks its plain text into sections. Every
    /// other demo body, greetings, sign-offs, short replies and the long
    /// letter included, stays paragraphs.
    #[test]
    fn only_sectioned_plain_mail_gets_headings() {
        use crate::text_render::{BodyBlock, render_stored_body};

        let headed: Vec<(String, Vec<String>)> = fixture_messages(&fixture_account())
            .iter()
            .filter_map(|message| {
                let body = message.body_text.as_deref()?;
                let headings: Vec<String> =
                    render_stored_body(Some(body), &message.snippet, &message.headers.subject)
                        .blocks
                        .iter()
                        .filter_map(|block| match block {
                            BodyBlock::Heading(text) => Some(text.to_string()),
                            _ => None,
                        })
                        .collect();
                (!headings.is_empty()).then(|| (message.headers.subject.clone(), headings))
            })
            .collect();
        assert_eq!(
            headed,
            [(
                "Signal Shed project update".to_string(),
                [
                    "What worked",
                    "What to change before the next opening",
                    "Budget and timing",
                    "Decisions for Tuesday",
                ]
                .map(String::from)
                .to_vec(),
            )]
        );
    }

    fn seeded_fixtures() -> (Store, Account, SyncReport) {
        let store = Store::open_in_memory().unwrap();
        let account = fixture_account();
        let report = seed_if_empty(&store, &account).unwrap();
        (store, account, report)
    }

    #[test]
    fn reply_attributions_date_the_parent_even_across_midnight() {
        let offsite = [
            "On Fri, Dec 4, 2026 at 8:30 AM UTC,",
            "Sent: Friday, December 4, 2026 9:30 AM UTC",
            "On Fri, Dec 4, 2026 at 10:30 AM UTC,",
            "On Fri, Dec 4, 2026 at 11:30 AM UTC,",
            "Sent: Friday, December 4, 2026 12:30 PM UTC",
            "On Fri, Dec 4, 2026 at 2:30 PM UTC,",
            "Sent: Friday, December 4, 2026 8:30 PM UTC",
            "Sent: Friday, December 4, 2026 10:30 PM UTC",
            "On Sat, Dec 5, 2026 at 12:30 AM UTC,",
            "On Sat, Dec 5, 2026 at 2:30 AM UTC,",
            "On Sat, Dec 5, 2026 at 3:30 AM UTC,",
        ];
        let pickup = [
            "On Fri, Dec 4, 2026 at 11:50 PM UTC,",
            "On Fri, Dec 4, 2026 at 11:58 PM UTC,",
            "On Sat, Dec 5, 2026 at 12:04 AM UTC,",
            "On Sat, Dec 5, 2026 at 12:09 AM UTC,",
        ];
        let account = fixture_account();
        // Seed the threads at 06:30 and 02:45 UTC so each crosses midnight.
        for (rows, stamp, expected) in [
            (OFFSITE, 1_796_452_200, offsite.as_slice()),
            (PICKUP, 1_796_438_700, pickup.as_slice()),
        ] {
            let messages = reply_chain(&account, stamp, "Fixture thread", rows);
            assert_eq!(messages.len() - 1, expected.len());
            for ([parent, reply], prefix) in messages.array_windows().zip(expected.iter().copied())
            {
                assert!(parent.headers.date_unix <= reply.headers.date_unix);
                let body = reply.body_text.as_deref().unwrap();
                let attribution = body
                    .lines()
                    .find(|line| line.starts_with("On ") || line.starts_with("Sent: "))
                    .unwrap();
                assert!(attribution.starts_with(prefix), "{attribution} ≠ {prefix}");
            }
        }
    }

    #[test]
    fn realistic_replies_land_in_header_linked_threads() {
        let (store, account, _) = seeded_fixtures();

        for (rows, first_unread, recipient_count) in [(OFFSITE, 10, 5), (PICKUP, 4, 1)] {
            let root = ThreadId::from_message_id(&MessageId::new(rows[0].id));
            let thread = store.thread_messages(&account.id, &root).unwrap();
            assert_eq!(thread.len(), rows.len());
            assert!(
                store
                    .thread_subject_joins(&account.id, &root)
                    .unwrap()
                    .is_empty()
            );
            for (index, (mail, row)) in thread.iter().zip(rows).enumerate() {
                assert_eq!(mail.headers.message_id, MessageId::new(row.id));
                assert_eq!(mail.unread, index >= first_unread);
                assert_eq!(mail.to.len(), recipient_count);
                assert!(mail.to.iter().all(|to| to.email != mail.headers.from.email));
                let references: Vec<_> = rows[..index]
                    .iter()
                    .map(|ancestor| MessageId::new(ancestor.id))
                    .collect();
                assert_eq!(mail.headers.in_reply_to.as_ref(), references.last());
                assert_eq!(mail.headers.references, references);
                let folder = if row.from == TESSA { "Sent" } else { "INBOX" };
                assert_eq!(mail.folders, [folder]);
            }
        }

        let inbox = store.folder_threads(&account.id, "INBOX").unwrap();
        assert_eq!(inbox[0].subject, "Up to 30% off insulated jackets");
        assert_eq!(inbox[4].subject, "Sent copies in the thread");
        assert_eq!(inbox[10].subject, "Narrow window check");
        assert_eq!(inbox[11].message_count, 12);
        assert!(inbox[11].has_attachment);
        assert_eq!(inbox[16].message_count, 5);

        let agenda = store
            .message(&account.id, &MessageId::new("offsite-q1-12@fell.test"))
            .unwrap()
            .unwrap();
        assert_eq!(
            agenda.attachment_names,
            ["q1-offsite-agenda.pdf", "q1-offsite-budget.xlsx"]
        );
    }

    #[test]
    fn demo_attachments_have_real_sizes() {
        let messages = fixture_messages(&fixture_account());
        let mut seen = 0;
        for message in &messages {
            let parts = message
                .parts
                .as_ref()
                .map_or(&[][..], |parts| &parts.mime_parts[..]);
            let names: Vec<_> = parts
                .iter()
                .filter_map(|part| part.filename.clone())
                .collect();
            assert_eq!(
                names, message.attachment_names,
                "{}",
                message.headers.message_id.0
            );
            for part in parts {
                assert!(part.size > 0, "{:?} has no size", part.filename);
                assert!(part.encoded_size >= part.size);
                seen += 1;
            }
        }
        assert!(seen >= 5);
        let agenda = messages
            .iter()
            .find(|message| message.headers.message_id.0 == "offsite-q1-12@fell.test")
            .and_then(|message| message.parts.as_ref())
            .unwrap();
        let labels: Vec<_> = agenda
            .mime_parts
            .iter()
            .map(|part| crate::attachments::chip_size_label(part.size))
            .collect();
        assert_eq!(labels, ["242.6 KiB", "37.7 KiB"]);
    }

    #[test]
    fn fixtures_land_in_the_store_and_span_folders() {
        let (store, account, report) = seeded_fixtures();
        assert!(report.new_messages.is_some_and(|count| count > 10));
        let inbox = store.folder_threads(&account.id, "INBOX").unwrap();
        assert!(inbox.len() >= 10);
        let sent_copy = inbox
            .iter()
            .find(|thread| thread.message_count > 1)
            .unwrap();
        let messages = store
            .thread_messages(&account.id, &sent_copy.thread_id)
            .unwrap();
        assert!(
            messages
                .iter()
                .any(|message| message.folders.iter().any(|folder| folder == "Sent"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.folders.iter().any(|folder| folder == "INBOX"))
        );
        assert!(inbox.iter().any(|thread| thread.starred));
        assert!(inbox.iter().any(|thread| thread.has_attachment));
        assert_eq!(
            store.folder_threads(&account.id, "Drafts").unwrap().len(),
            1
        );
        let again = seed_if_empty(&store, &account).unwrap();
        assert!(!again.changed);
    }

    #[test]
    fn the_html_fixtures_are_stored_and_fold_as_their_clients_write_them() {
        use fell_render::Fold;
        let (store, account, _) = seeded_fixtures();
        let body = |id: &str| {
            let job =
                crate::mail_body::read_job(&store, &account.id, id, &[]).expect("stored HTML");
            job.prepare().body
        };
        let folds = |id: &str| {
            body(id)
                .folded
                .sections
                .iter()
                .map(|section| section.fold)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            folds("cabin-2@fell.test"),
            [None, Some(Fold::SignatureAndQuote)]
        );
        // "Get Outlook for Android" is one line: it shows in place, dimmed.
        assert_eq!(folds("venue-3@fell.test"), [None, None, Some(Fold::Quote)]);
        assert!(body("venue-3@fell.test").folded.sections[1].quiet);
        assert_eq!(folds("rows@fell.test"), [None, Some(Fold::Quote)]);
        // The newsletter is bulk mail: nothing folds, not even its letter.
        assert_eq!(folds("dispatch-42@fell.test"), [None]);
        // Its hidden preheader and open pixel never reach the page.
        let dispatch = body("dispatch-42@fell.test");
        let text = dispatch.folded.document.plain_text();
        assert!(text.starts_with("Having trouble reading this?"), "{text}");
        assert!(!text.contains("This week: low water"), "{text}");
        assert!(!format!("{:?}", dispatch.folded.document).contains("open.gif"));
        let threads = store.folder_threads(&account.id, "INBOX").unwrap();
        let venue = threads
            .iter()
            .find(|thread| thread.subject.contains("Venue"))
            .unwrap();
        assert_eq!(venue.message_count, 3);
        // Every fixture address is on a reserved test or example domain.
        for message in fixture_messages(&account) {
            let email = &message.headers.from.email;
            assert!(
                email.ends_with(".test")
                    || email.ends_with(".example")
                    || [
                        ".example.com",
                        ".example.net",
                        ".example.org",
                        "@example.net",
                        "@example.org",
                        "@example.com"
                    ]
                    .iter()
                    .any(|end| email.ends_with(end)),
                "{email}"
            );
        }
        // Every corpus family is in the demo mailbox, and stored as HTML.
        for (id, _) in CORPUS_MAIL {
            assert!(
                crate::mail_body::read_job(&store, &account.id, id, &[]).is_some(),
                "{id}"
            );
        }
    }
}
