# Reader layout evidence

These captures use the `ef3bb7df` snapshot of the realistic demo fixtures from PR #919. The baseline reader is `30cdae03`. Open each pair at its original size to compare the pane inset, the alignment of dates, and the line length in the body.

| State | 1440 × 900 | 1920 × 1080 | 760 × 900 |
| --- | --- | --- | --- |
| Offsite thread, oldest messages | [Before](before/1440-thread12-top.png) · [After](after/1440-thread12-top.png) | [Before](before/1920-thread12-top.png) · [After](after/1920-thread12-top.png) | [Before](before/760-thread12-top.png) · [After](after/760-thread12-top.png) |
| Offsite thread, latest reply and files | [Before](before/1440-thread12-bottom.png) · [After](after/1440-thread12-bottom.png) | [Before](before/1920-thread12-bottom.png) · [After](after/1920-thread12-bottom.png) | [Before](before/760-thread12-bottom.png) · [After](after/760-thread12-bottom.png) |
| A letter from Alder Reach | [Before](before/1440-personal-letter.png) · [After](after/1440-personal-letter.png) | [Before](before/1920-personal-letter.png) · [After](after/1920-personal-letter.png) | [Before](before/760-personal-letter.png) · [After](after/760-personal-letter.png) |
| Signal Shed project update | [Before](before/1440-project-update.png) · [After](after/1440-project-update.png) | [Before](before/1920-project-update.png) · [After](after/1920-project-update.png) | [Before](before/760-project-update.png) · [After](after/760-project-update.png) |
| Silt & Spindle newsletter | [Before](before/1440-newsletter.png) · [After](after/1440-newsletter.png) | [Before](before/1920-newsletter.png) · [After](after/1920-newsletter.png) | [Before](before/760-newsletter.png) · [After](after/760-newsletter.png) |

- Catppuccin Latte at 1440 × 900. [Before](before/1440-latte-thread12-top.png), [after](after/1440-latte-thread12-top.png).
- Open disclaimer below the sticky subject. [Before](before/1440-thread12-disclaimer.png), [after](after/1440-thread12-disclaimer.png).
- Keyboard navigation, paging, and quote expansion. [Recording](after/1440-thread12-keys.mp4), [frame strip](after/1440-thread12-frames.png).
- At 1920 × 1080 with `Space a p`. [Letter beside the agent panel](after/1920-agent-letter.png).
- The `lodge` search beside the panel. [Before, field focused at 1920 × 900](before/1920-agent-search-editing.png), [after, field focused](after/1920-agent-search-editing.png), [after, list focused](after/1920-agent-search-list.png), [after closing the panel](after/1920-search-panel-closed.png).
- Reader width changes mid-thread. [Before resizing](after/resize-before.png), [after dragging the divider](after/resize-divider.png), [after resizing the window](after/resize-window.png).

## Newsletter alignment

The before-centering captures use `25121615`. Each pair shows the same search result with remote images blocked. The updated paper centers within the frame and the image banner spans the frame. Both demo subjects were used to find the messages, and the captures were checked against their visible titles and newsletter content.

| Newsletter | 1440 × 900 | 1920 × 1080 | 760 × 900 |
| --- | --- | --- | --- |
| Silt & Spindle | [Before](before-centering/1440-newsletter.png) · [After](after/1440-newsletter.png) | [Before](before-centering/1920-newsletter.png) · [After](after/1920-newsletter.png) | [Before](before-centering/760-newsletter.png) · [After](after/760-newsletter.png) |
| Northpine Outfitters | [Before](before-centering/1440-northpine.png) · [After](after/1440-northpine.png) | [Before](before-centering/1920-northpine.png) · [After](after/1920-northpine.png) | [Before](before-centering/760-northpine.png) · [After](after/760-northpine.png) |

## Newsletters laid out at the reader frame width

The 560 px Silt & Spindle card and the 600 px Northpine card use their authored centering. At all three sizes the left and right gutters match within one pixel. The newsletters' own backgrounds, the remote-image banner and the reply bar span the frame. Each capture was checked against the subject and the rendered newsletter.

| Newsletter | 1440 × 900 | 1920 × 1080 | 760 × 900 |
| --- | --- | --- | --- |
| Silt & Spindle | [1440](after-frame-web/1440-newsletter.png) | [1920](after-frame-web/1920-newsletter.png) | [760](after-frame-web/760-newsletter.png) |
| Northpine Outfitters | [1440](after-frame-web/1440-northpine.png) | [1920](after-frame-web/1920-northpine.png) | [760](after-frame-web/760-northpine.png) |

## Verification with the automatic list split

At 1920 × 1080, the automatic list is 600 px wide. The reader frame starts 32 px from the divider and stops at 1080 px. Silt & Spindle has 259 px of space on each side inside that frame.

- [Offsite thread at the top](after-rebase/1920-thread12-top.png)
- [Centered Silt & Spindle newsletter](after-rebase/1920-newsletter.png)

## Full-width reading mode

Open the Q1 offsite thread with `subject:"venue, budget and agenda"`, focus the reader, and press `z`. At both widths the reader starts 32 px from the window edge and the frame is 1080 px wide.

- [Offsite thread in reading mode at 1920 × 1080](reading-mode/1920-offsite.png)
- [Offsite thread in reading mode at 1440 × 900](reading-mode/1440-offsite.png)

### Returning to split view

The Offsite thread exits reading mode at 1920 × 1080. The cropped video frames show the list emerging as the reader moves to the right. The recording uses a temporary one-tenth-speed motion clock.

- [Reading-mode exit frame strip](reading-mode/1920-exit-frames.png)
