# Fell reader UX round 2 final after

Captured from `origin/main` at `5d8ad3a05224872f4ba6ac1e9b2fff93987c3da4` (#960, Keep the reader's top line whole and its target readable after a page).

The original round-2 baseline is in [acceptance/before](../../acceptance/before/index.md). The failed acceptance run on `5d01f0cd` (#942) is in [acceptance/after](../../acceptance/after/index.md).

Tokyo Night at 1440 × 900, 1920 × 1080 and 760 × 900, plus one 1440 × 900 Catppuccin Latte frame and one 1920 × 1080 full-width reading frame. Each screenshot was opened from the Inbox, not from search. `Esc Esc gi` returns to the Inbox (the top bar reads `Inbox`, not a search query). `gg` then `Nj` moves to the fixture, checked by the list selection and the reader title, and `Enter` focuses the reader. The reader then rests about 3.5 s before the first key. `Space a p` is three separate `fell-dev keys` calls.

Inbox positions from the top of this demo, as a count before `j`: Q1 offsite `11j`, Signal Shed `12j`, Alder Reach `13j`, the Silt & Spindle bulletin `14j`, the lease forward `15j`, Pickup at the east gate `16j`.

## Comparison sheets

| Layout | Contact sheet | Round-2 baseline | Failed acceptance (`5d01f0cd`) |
| --- | --- | --- | --- |
| 1440 × 900 | [Sheet](1440-contact-sheet.png) | [Before](../../acceptance/before/1440-contact-sheet.png) | [After](../../acceptance/after/1440-contact-sheet.png) |
| 1920 × 1080 | [Sheet](1920-contact-sheet.png) | [Before](../../acceptance/before/1920-contact-sheet.png) | [After](../../acceptance/after/1920-contact-sheet.png) |
| 760 × 900 | [Sheet](760-contact-sheet.png) | [Before](../../acceptance/before/760-contact-sheet.png) | [After](../../acceptance/after/760-contact-sheet.png) |

## Paired screenshots

### 1440 px

| Reader state | Final | Round-2 baseline | Failed acceptance | Keys |
| --- | --- | --- | --- | --- |
| Offsite oldest messages | [Final](1440-thread12-top.png) | [Before](../../acceptance/before/1440-thread12-top.png) | [After](../../acceptance/after/1440-thread12-top.png) | Inbox `11j`, `Enter`, then `11gg zo gg 9 Ctrl-u` |
| Offsite Nerin Pell’s courtesy hold | [Final](1440-thread12-middle.png) | [Before](../../acceptance/before/1440-thread12-middle.png) | [After](../../acceptance/after/1440-thread12-middle.png) | From thread top, `6gg zo` |
| Offsite latest reply and both attachments | [Final](1440-thread12-bottom.png) | [Before](../../acceptance/before/1440-thread12-bottom.png) | [After](../../acceptance/after/1440-thread12-bottom.png) | From inline reply, `12gg 9 Ctrl-d` |
| Offsite Ada’s inline answers | [Final](1440-thread12-inline.png) | [Before](../../acceptance/before/1440-thread12-inline.png) | [After](../../acceptance/after/1440-thread12-inline.png) | From the forward, `Enter 11gg zo` |
| Offsite forwarded lunch quote | [Final](1440-thread12-forward.png) | [Before](../../acceptance/before/1440-thread12-forward.png) | [After](../../acceptance/after/1440-thread12-forward.png) | From Nerin’s message, `Enter 7gg zo` |
| Offsite oldest messages in Catppuccin Latte | [Final](1440-latte-thread12-top.png) | [Before](../../acceptance/before/1440-latte-thread12-top.png) | [After](../../acceptance/after/1440-latte-thread12-top.png) | Inbox `11j`, `Enter`, then `11gg zo gg 9 Ctrl-u` |
| A letter from Alder Reach | [Final](1440-personal-letter.png) | [Before](../../acceptance/before/1440-personal-letter.png) | [After](../../acceptance/after/1440-personal-letter.png) | Inbox `13j`, `Enter` |
| A letter from Alder Reach, later paragraphs | [Final](1440-personal-letter-scrolled.png) | [Before](../../acceptance/before/1440-personal-letter-scrolled.png) | [After](../../acceptance/after/1440-personal-letter-scrolled.png) | From letter top, `Ctrl-d` |
| Signal Shed project update | [Final](1440-project-update.png) | [Before](../../acceptance/before/1440-project-update.png) | [After](../../acceptance/after/1440-project-update.png) | Inbox `12j`, `Enter` |
| Signal Shed project update, list and budget | [Final](1440-project-update-scrolled.png) | [Before](../../acceptance/before/1440-project-update-scrolled.png) | [After](../../acceptance/after/1440-project-update-scrolled.png) | From project update top, `Ctrl-d` |
| The Silt & Spindle bulletin | [Final](1440-newsletter.png) | [Before](../../acceptance/before/1440-newsletter.png) | [After](../../acceptance/after/1440-newsletter.png) | Inbox `14j`, `Enter`, wait for the Web view |
| The Silt & Spindle bulletin, unsubscribe footer | [Final](1440-newsletter-footer.png) | [Before](../../acceptance/before/1440-newsletter-footer.png) | [After](../../acceptance/after/1440-newsletter-footer.png) | From newsletter top, `9 Ctrl-d` |
| Pickup at the east gate | [Final](1440-mobile-thread.png) | [Before](../../acceptance/before/1440-mobile-thread.png) | [After](../../acceptance/after/1440-mobile-thread.png) | Inbox `16j`, `Enter` |
| Fwd: Lease renewal terms | [Final](1440-lease-forward.png) | [Before](../../acceptance/before/1440-lease-forward.png) | [After](../../acceptance/after/1440-lease-forward.png) | Inbox `15j`, `Enter` |

### 1920 px

| Reader state | Final | Round-2 baseline | Failed acceptance | Keys |
| --- | --- | --- | --- | --- |
| Offsite oldest messages | [Final](1920-thread12-top.png) | [Before](../../acceptance/before/1920-thread12-top.png) | [After](../../acceptance/after/1920-thread12-top.png) | Inbox `11j`, `Enter`, then `11gg zo gg 9 Ctrl-u` |
| Offsite Nerin Pell’s courtesy hold | [Final](1920-thread12-middle.png) | [Before](../../acceptance/before/1920-thread12-middle.png) | [After](../../acceptance/after/1920-thread12-middle.png) | From thread top, `6gg zo` |
| Offsite latest reply and both attachments | [Final](1920-thread12-bottom.png) | [Before](../../acceptance/before/1920-thread12-bottom.png) | [After](../../acceptance/after/1920-thread12-bottom.png) | From inline reply, `12gg 9 Ctrl-d` |
| Offsite Ada’s inline answers | [Final](1920-thread12-inline.png) | [Before](../../acceptance/before/1920-thread12-inline.png) | [After](../../acceptance/after/1920-thread12-inline.png) | From the forward, `Enter 11gg zo` |
| Offsite forwarded lunch quote | [Final](1920-thread12-forward.png) | [Before](../../acceptance/before/1920-thread12-forward.png) | [After](../../acceptance/after/1920-thread12-forward.png) | From Nerin’s message, `Enter 7gg zo` |
| A letter from Alder Reach | [Final](1920-personal-letter.png) | [Before](../../acceptance/before/1920-personal-letter.png) | [After](../../acceptance/after/1920-personal-letter.png) | Inbox `13j`, `Enter` |
| A letter from Alder Reach, later paragraphs | [Final](1920-personal-letter-scrolled.png) | [Before](../../acceptance/before/1920-personal-letter-scrolled.png) | [After](../../acceptance/after/1920-personal-letter-scrolled.png) | From letter top, `Ctrl-d` |
| Signal Shed project update | [Final](1920-project-update.png) | [Before](../../acceptance/before/1920-project-update.png) | [After](../../acceptance/after/1920-project-update.png) | Inbox `12j`, `Enter` |
| Signal Shed project update, list and budget | [Final](1920-project-update-scrolled.png) | [Before](../../acceptance/before/1920-project-update-scrolled.png) | [After](../../acceptance/after/1920-project-update-scrolled.png) | From project update top, `Ctrl-d` |
| The Silt & Spindle bulletin | [Final](1920-newsletter.png) | [Before](../../acceptance/before/1920-newsletter.png) | [After](../../acceptance/after/1920-newsletter.png) | Inbox `14j`, `Enter`, wait for the Web view |
| The Silt & Spindle bulletin, unsubscribe footer | [Final](1920-newsletter-footer.png) | [Before](../../acceptance/before/1920-newsletter-footer.png) | [After](../../acceptance/after/1920-newsletter-footer.png) | From newsletter top, `9 Ctrl-d` |
| Offsite with the agent panel open | [Final](1920-thread12-agent-panel.png) | [Before](../../acceptance/before/1920-thread12-agent-panel.png) | [After](../../acceptance/after/1920-thread12-agent-panel.png) | From thread top, `Space a p` |
| Offsite full-width reading | [Final](1920-thread12-reading.png) | — | — | From thread top, close the panel with `Space a p`, then `Ctrl-w \|` |

### 760 px

| Reader state | Final | Round-2 baseline | Failed acceptance | Keys |
| --- | --- | --- | --- | --- |
| Offsite oldest messages | [Final](760-thread12-top.png) | [Before](../../acceptance/before/760-thread12-top.png) | [After](../../acceptance/after/760-thread12-top.png) | Inbox `11j`, `Enter`, then `11gg zo gg 9 Ctrl-u` |
| Offsite Nerin Pell’s courtesy hold | [Final](760-thread12-middle.png) | [Before](../../acceptance/before/760-thread12-middle.png) | [After](../../acceptance/after/760-thread12-middle.png) | From thread top, `6gg zo` |
| Offsite latest reply and both attachments | [Final](760-thread12-bottom.png) | [Before](../../acceptance/before/760-thread12-bottom.png) | [After](../../acceptance/after/760-thread12-bottom.png) | From inline reply, `12gg 9 Ctrl-d` |
| Offsite Ada’s inline answers | [Final](760-thread12-inline.png) | [Before](../../acceptance/before/760-thread12-inline.png) | [After](../../acceptance/after/760-thread12-inline.png) | From the forward, `Enter 11gg zo` |
| Offsite forwarded lunch quote | [Final](760-thread12-forward.png) | [Before](../../acceptance/before/760-thread12-forward.png) | [After](../../acceptance/after/760-thread12-forward.png) | From Nerin’s message, `Enter 7gg zo` |
| A letter from Alder Reach | [Final](760-personal-letter.png) | [Before](../../acceptance/before/760-personal-letter.png) | [After](../../acceptance/after/760-personal-letter.png) | Inbox `13j`, `Enter` |
| A letter from Alder Reach, later paragraphs | [Final](760-personal-letter-scrolled.png) | [Before](../../acceptance/before/760-personal-letter-scrolled.png) | [After](../../acceptance/after/760-personal-letter-scrolled.png) | From letter top, `Ctrl-d` |
| Signal Shed project update | [Final](760-project-update.png) | [Before](../../acceptance/before/760-project-update.png) | [After](../../acceptance/after/760-project-update.png) | Inbox `12j`, `Enter` |
| Signal Shed project update, list and budget | [Final](760-project-update-scrolled.png) | [Before](../../acceptance/before/760-project-update-scrolled.png) | [After](../../acceptance/after/760-project-update-scrolled.png) | From project update top, `Ctrl-d` |
| The Silt & Spindle bulletin | [Final](760-newsletter.png) | [Before](../../acceptance/before/760-newsletter.png) | [After](../../acceptance/after/760-newsletter.png) | Inbox `14j`, `Enter`, wait for the Web view |
| The Silt & Spindle bulletin, unsubscribe footer | [Final](760-newsletter-footer.png) | [Before](../../acceptance/before/760-newsletter-footer.png) | [After](../../acceptance/after/760-newsletter-footer.png) | From newsletter top, `9 Ctrl-d` |
| Pickup at the east gate | [Final](760-mobile-thread.png) | [Before](../../acceptance/before/760-mobile-thread.png) | [After](../../acceptance/after/760-mobile-thread.png) | Inbox `16j`, `Enter` |
| Fwd: Lease renewal terms | [Final](760-lease-forward.png) | [Before](../../acceptance/before/760-lease-forward.png) | [After](../../acceptance/after/760-lease-forward.png) | Inbox `15j`, `Enter` |

## Keyboard flow

The [1440 recording](1440-thread12-keys.mp4) is the one keyboard capture, and it still starts from search. It searches `subject:"Q1 offsite"`, opens the hit with `Alt-l`, then uses `zM gg 9 Ctrl-u` to start at the top with the earlier-messages row folded. The flow moves with `j j k`, opens the earlier-messages row with `Enter`, runs `zM` and `zR`, toggles one message with `za`, and runs `Ctrl-w |` and `Ctrl-w =` to expand and restore the split.

- [Round-2 baseline recording](../../acceptance/before/1440-thread12-keys.mp4)
- [Failed acceptance recording](../../acceptance/after/1440-thread12-keys.mp4)
- [Frame strip](1440-thread12-keys-frames.png) tiled in the VM with ffmpeg
- [SHA-256 manifest](SHA256SUMS)

## Notes

Screenshots are not search results. The list shows the Inbox, and the reader has no `Match N of M` line. At 760 × 900 the open reader is the one pane, with `Inbox` in the header.

At 1920 × 1080, `Ctrl-d` in the project update shows the numbered list and the Budget and timing section. The first visible line is a whole line of the previous paragraph. At 1440 × 900 the same key reaches the list and the start of Budget and timing. At 760 × 900 it lands on the numbered list.

Full-width reading is `Ctrl-w |` (`z` in the list, or `Space t z`). [1920 reading](1920-thread12-reading.png) is the Offsite thread with the list hidden. There is no paired file in the earlier acceptance sets.
