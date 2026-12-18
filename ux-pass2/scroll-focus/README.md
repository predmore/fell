# Whole lines and a readable target after a keyboard page (#940)

Before is `origin/main` at `928d0e11`. After is the `fix/reader-scroll-focus-940` branch (`f4292da9`) on the same base. Each size, and each Catppuccin Latte shot, starts from a fresh demo profile, so minutes and unread counts can differ by a little between a pair. Tokyo Night unless the row names Catppuccin Latte. [`capture.sh`](capture.sh) and [`record.sh`](record.sh) reproduce them with `fell-dev`.

Rows are opened by position in the fresh Inbox and checked by the reader title in every shot: "Q1 offsite: venue, budget and agenda" (12 messages), "Signal Shed project update" and "A letter from Alder Reach".

| State | Keys | 1440 × 900 | 1920 × 1080 | 760 × 900 |
| --- | --- | --- | --- | --- |
| Offsite, the #940 repro | open, `G`, `9 Ctrl-d` | [Before](before/1440-thread12-bottom.png) · [After](after/1440-thread12-bottom.png) | [Before](before/1920-thread12-bottom.png) · [After](after/1920-thread12-bottom.png) | [Before](before/760-thread12-bottom.png) · [After](after/760-thread12-bottom.png) |
| Offsite, page into Nerin Pell's message | open, `6gg zo`, `Ctrl-d` | [Before](before/1440-thread12-middle-scrolled.png) · [After](after/1440-thread12-middle-scrolled.png) | [Before](before/1920-thread12-middle-scrolled.png) · [After](after/1920-thread12-middle-scrolled.png) | [Before](before/760-thread12-middle-scrolled.png) · [After](after/760-thread12-middle-scrolled.png) |
| Offsite, page back | then `Ctrl-u` | [Before](before/1440-thread12-middle-back.png) · [After](after/1440-thread12-middle-back.png) | [Before](before/1920-thread12-middle-back.png) · [After](after/1920-thread12-middle-back.png) | [Before](before/760-thread12-middle-back.png) · [After](after/760-thread12-middle-back.png) |
| Signal Shed project update | `gg`, `Ctrl-d` | [Before](before/1440-project-update-scrolled.png) · [After](after/1440-project-update-scrolled.png) | [Before](before/1920-project-update-scrolled.png) · [After](after/1920-project-update-scrolled.png) | [Before](before/760-project-update-scrolled.png) · [After](after/760-project-update-scrolled.png) |
| A letter from Alder Reach | `gg`, `Ctrl-d` | [Before](before/1440-personal-letter-scrolled.png) · [After](after/1440-personal-letter-scrolled.png) | [Before](before/1920-personal-letter-scrolled.png) · [After](after/1920-personal-letter-scrolled.png) | [Before](before/760-personal-letter-scrolled.png) · [After](after/760-personal-letter-scrolled.png) |

Catppuccin Latte at 1440: project update [before](before/1440-latte-project-update-scrolled.png) · [after](after/1440-latte-project-update-scrolled.png), the #940 repro [before](before/1440-latte-thread12-bottom.png) · [after](after/1440-latte-thread12-bottom.png).

## Keyboard flow

At 1440, the offsite thread with Nerin Pell's message open, from the top: `Ctrl-d` ×3, `Ctrl-u` ×2, `G`, `9 Ctrl-d`, `j`, `k`. The strips show the settled reader after each key; full-size tiles are in `frames/`.

- [Before strip](before/1440-paging-keys-frames.png) · [recording](before/1440-paging-keys.mp4)
- [After strip](after/1440-paging-keys-frames.png) · [recording](after/1440-paging-keys.mp4)

[SHA-256 manifest](SHA256SUMS).
