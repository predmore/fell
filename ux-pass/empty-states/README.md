# Empty states · issue 900

Screenshots use the demo mailbox in isolated Wayland. Dark is Tokyo Night at 1440 × 900, light is Catppuccin Latte at 1440 × 900, and narrow is Tokyo Night at 760 × 900. The shared before images are from `e6c731cb` on main.

| State | Dark | Light | Narrow |
| --- | --- | --- | --- |
| Snoozed, `gz` | [Before](../before/dark-14a-empty-folder.png) · [After](after/dark-snoozed.png) | [Before](../before/light-14a-empty-folder.png) · [After](after/light-snoozed.png) | [Before](../before/narrow-14a-empty-folder.png) · [After](after/narrow-snoozed.png) |
| Search, `/zzznoresults` | [Before](../before/dark-14b-empty-search.png) · [After](after/dark-search.png) | [Before](../before/light-14b-empty-search.png) · [After](after/light-search.png) | [Before](../before/narrow-14b-empty-search.png) · [After](after/narrow-search.png) |
| Inbox, after archiving all demo conversations | [After](after/dark-inbox.png) | [After](after/light-inbox.png) | [After](after/narrow-inbox.png) |

The [keyboard recording](keys.mp4) shows search feedback and no results, then returns to Inbox and archives the full list using `gg`, `V`, `G`, `e`. The [keyboard frames](keys-frames.png) show those states side by side.

The [folder handoff recording](normal-folder-out.mp4) and its [sampled frames](handoff-frames.png) show Inbox rows taking over from Snoozed before the Inbox preview paints.
