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
