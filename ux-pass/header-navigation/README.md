# Header navigation · issue 900

The screenshots use Fell's demo profile in an isolated Wayland session. Dark is Tokyo Night at 1440 × 900, light is Catppuccin Latte at 1440 × 900, and narrow is Tokyo Night at 760 × 900. The [before set](../before/screenshot-index.md) is from `e6c731cb` on main.

| State | Dark | Light | Narrow |
| --- | --- | --- | --- |
| Inbox | [Before](../before/dark-01-inbox.png) · [After](dark-inbox.png) | [Before](../before/light-01-inbox.png) · [After](light-inbox.png) | [Before](../before/narrow-01-inbox.png) · [After](narrow-inbox.png) |
| Work label, `gl` → `work` → Enter | [Before](../before/dark-07d-label-list.png) · [After](dark-label.png) | [Before](../before/light-07d-label-list.png) · [After](light-label.png) | [Before](../before/narrow-07d-label-list.png) · [After](narrow-label.png) |
| Empty Snoozed, `gz` | [Before](../before/dark-14a-empty-folder.png) · [After](dark-snoozed.png) | [Before](../before/light-14a-empty-folder.png) · [After](light-snoozed.png) | [Before](../before/narrow-14a-empty-folder.png) · [After](narrow-snoozed.png) |
| Search, `/` → `cabin` | [Before](../before/dark-06-search-results.png) · [After](dark-search.png) | [Before](../before/light-06-search-results.png) · [After](light-search.png) | [Before](../before/narrow-06-search-results.png) · [After](narrow-search.png) |
| Hover the agent mark | [After](dark-tooltip.png) | [After](light-tooltip.png) | [After](narrow-tooltip.png) |

The [keyboard recording](keys.mp4) opens Snoozed, returns to Inbox, opens the work label, then opens search.

[Dark Drafts](dark-drafts.png) and [narrow Drafts](narrow-drafts.png) show the header above the demo draft. At [416 and 240 px](responsive-fits.png), the header drops the address and then the name while keeping the list scope and count in view.

The [folder transition clip](slowed-header.mp4) and [its frames](slowed-folder-frames.png) show Sent → Snoozed → Inbox at a slowed clock. Removing `work` from its only unread conversation makes the count [fade out](slowed-label-count.mp4). Undo brings the conversation back and the count [fades in](slowed-label-arrival.mp4). The [label frame strip](slowed-label-frames.png) shows both fades while the title holds its position. The recordings used a temporary clock patch with elapsed time scaled by 1/10.

The demo uses a single account. All inboxes is covered by the merged-inbox and header tests.
