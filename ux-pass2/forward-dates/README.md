# Forward dates in the reader (#950)

The before screenshots run `origin/main` at `5ffb22b3`. The after screenshots run the `fix/950-forward-dates` branch rebased on it. The demo's today is Fri Dec 18, 2026, and the capture machine's zone is US Pacific. The theme is Tokyo Night unless the row names Catppuccin Latte.

To reach the states, return to the Inbox with `Esc Esc gg`. The lease forward is `15j Enter`, and the reader title must read “Fwd: Lease renewal terms”. The offsite forward is `11j Enter 7gg zo`, and the title must read “Q1 offsite: venue, budget and agenda”. “Re: Lunch for the reading room” is reached from search: `/fits under the cap Enter Alt-l`, so the search field and match line show in both sets. The Outlook and Apple Mail HTML forwards are `28j Enter` (“FW: Chairs for the meeting room”) and `29j Enter` (“Fwd: Print proofs ready”). `q` opens a forward's headers. Every screenshot was checked against its filename, and no two files share a hash.

| State | 1440 × 900 | 1920 × 1080 | 760 × 900 |
| --- | --- | --- | --- |
| Fwd: Lease renewal terms (Gmail) | [Before](before/1440-lease-forward.png) · [After](after/1440-lease-forward.png) | [Before](before/1920-lease-forward.png) · [After](after/1920-lease-forward.png) | [Before](before/760-lease-forward.png) · [After](after/760-lease-forward.png) |
| Lease forward, headers opened with `q` | [Before](before/1440-lease-forward-opened.png) · [After](after/1440-lease-forward-opened.png) | [Before](before/1920-lease-forward-opened.png) · [After](after/1920-lease-forward-opened.png) | [Before](before/760-lease-forward-opened.png) · [After](after/760-lease-forward-opened.png) |
| Offsite: “Forwarding the lunch quote…” | [Before](before/1440-offsite-forward.png) · [After](after/1440-offsite-forward.png) | [Before](before/1920-offsite-forward.png) · [After](after/1920-offsite-forward.png) | [Before](before/760-offsite-forward.png) · [After](after/760-offsite-forward.png) |
| Re: Lunch for the reading room | [Before](before/1440-reading-room-forward.png) · [After](after/1440-reading-room-forward.png) | [Before](before/1920-reading-room-forward.png) · [After](after/1920-reading-room-forward.png) | [Before](before/760-reading-room-forward.png) · [After](after/760-reading-room-forward.png) |

Opened headers at 1440 × 900, `q`:

- Offsite forward: [Before](before/1440-offsite-forward-opened.png) · [After](after/1440-offsite-forward-opened.png).
- Reading-room forward: [Before](before/1440-reading-room-forward-opened.png) · [After](after/1440-reading-room-forward-opened.png).
- Apple Mail HTML, “Begin forwarded message:”: [Before](before/1440-apple-fwd-proofs-opened.png) · [After](after/1440-apple-fwd-proofs-opened.png).

Other clients and themes at 1440 × 900:

- Outlook HTML forward, “Tuesday, November 17, 2026 3:12 PM”: [Before](before/1440-outlook-fw-chairs.png) · [After](after/1440-outlook-fw-chairs.png).
- Apple Mail HTML forward, “17 November 2026 at 16:05:12 CET”: [Before](before/1440-apple-fwd-proofs.png) · [After](after/1440-apple-fwd-proofs.png).
- Catppuccin Latte: lease [Before](before/1440-latte-lease-forward.png) · [After](after/1440-latte-lease-forward.png), offsite [Before](before/1440-latte-offsite-forward.png) · [After](after/1440-latte-offsite-forward.png).

Date forms the demo data never reaches, after only. Each comes from a throwaway, uncommitted demo patch ([date-patch.py](date-patch.py), plus one edit for “Today”) that changes a forward's header date:

- No zone, today, “Fri, Dec 18, 2026 at 1:05 AM” → “Today”: [After](after/1440-lease-forward-today-supplement.png).
- No zone, within six days, “Tue, Dec 15, 2026 at 9:05 AM” → “Tue”: [After](after/1440-lease-forward-recent-date-supplement.png).
- Zoned, “17 December 2026 at 16:05:12 CET” → “Thu 07:05” in the reader's Pacific zone: [After](after/1440-apple-fwd-proofs-zoned-time-supplement.png).
- Ambiguous numeric, “30/11/2026 16:05”, kept as written: [After](after/1440-reading-room-unparsed-date-supplement.png).

[Capture script](capture.zsh), [opened and date supplements](supplement.zsh) and [screenshot hashes](SHA256SUMS).
