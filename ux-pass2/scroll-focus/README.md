# Whole lines and a readable target after a keyboard page (#940)

Before is `origin/main` at `5ffb22b3`. After is the `fix/reader-scroll-focus-940` branch (`39c1e9b8`) on the same base; the final judge saw the same set from `f83a0cfc`, which differs only in the two `Ctrl-u` frames (`frames/04`, `frames/05`) after a review fix. The motion strips are from `f83a0cfc`. Each size, and each Catppuccin Latte shot, starts from a fresh demo profile, so minutes and unread counts can differ by a little between a pair. Tokyo Night unless the row names Catppuccin Latte. [`capture.sh`](capture.sh) and [`record.sh`](record.sh) reproduce them with `fell-dev`.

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

## Motion, slowed clock

Built with the evidence-only slow-clock patch (`FELL_SLOW_CLOCK=1`, all motion at 1/10; not part of the PR) and captured with `grim` every 0.25 s inside the VM: the lower half of the reader, "A letter from Alder Reach" at 1440 × 900. [`motion.sh`](motion.sh) reproduces them.

- [A: `Ctrl-d`, then `Down`](motion/a-page-then-line.png). Frames 0–5 before the key, 6–9 the page gliding, 9–19 landed: the line the bottom edge would cut is covered, so the page ends on a whole line above the reply field. From frame 20, `Down` scrolls a line and the covered line fades back in as the reader moves.
- [B: `Ctrl-d`, then two wheel notches and a touchpad scroll](motion/b-page-then-wheel.png). Frames 0–3 landed; frame 4 the first wheel notch, frame 11 the second; from frame 16 small touchpad steps. The wheel and touchpad move the reader freely and leave a cut line at the top: they never snap.

Full-size frames are in `motion/a-page-then-line/` and `motion/b-page-then-wheel/`.

[SHA-256 manifest](SHA256SUMS).
