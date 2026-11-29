# Compact snooze labels and inline code

The comparison uses the same demo mailbox in a private Linux Sway session. The baseline is `7014da14`. The main screenshot set and clips compare the change at `f86607d8`. The tomorrow case was checked separately after the compact label started using a weekday for that preset. Tokyo Night is the default theme in the table. Light captures use Catppuccin Latte. Widths are in logical pixels.

| Reader view | Width | Before | After |
| --- | --- | --- | --- |
| Snoozed thread from search | 360 px | [Before](before/search-360.png) | [After](after/search-360.png) |
| Snoozed thread from search | 420 px | [Before](before/search-420.png) | [After](after/search-420.png) |
| Snoozed thread from search | 500 px | [Before](before/search-500.png) | [After](after/search-500.png) |
| Snoozed thread from search, light | 420 px | [Before](before/search-light-420.png) | [After](after/search-light-420.png) |
| Tomorrow preset from search | 360 px | [Before](before/search-tomorrow-360.png) | [After](after/search-tomorrow-360.png) |
| Snoozed folder | 360 px | [Before](before/snoozed-360.png) | [After](after/snoozed-360.png) |
| Snoozed folder | 420 px | [Before](before/snoozed-420.png) | [After](after/snoozed-420.png) |
| Snoozed folder | 500 px | [Before](before/snoozed-500.png) | [After](after/snoozed-500.png) |
| Snoozed folder, light | 420 px | [Before](before/snoozed-light-420.png) | [After](after/snoozed-light-420.png) |
| Same weekday next week, from search | 360 px | [Before](before/search-next-360.png) | [After](after/search-next-360.png) |
| Same weekday next week, from search | 420 px | [Before](before/search-next-420.png) | [After](after/search-next-420.png) |
| Same weekday next week, from search | 500 px | [Before](before/search-next-500.png) | [After](after/search-next-500.png) |
| Same weekday next week, in Snoozed | 360 px | [Before](before/snoozed-next-360.png) | [After](after/snoozed-next-360.png) |
| Inline code and the same identifiers in a code block | 490 px | [Before](before/code-490.png) | [After](after/code-490.png) |
| Inline code and code block, light | 490 px | [Before](before/code-light-490.png) | [After](after/code-light-490.png) |

The search recording uses `/` and `subject:lanterns` to open the same thread. The frame strips read left to right, then top to bottom. The after recording ends as the reader opens. The screenshots show the settled reader.

| Keyboard evidence | Before | After |
| --- | --- | --- |
| Search and open the thread | [Recording](before/search.mp4) · [Frames](before/search-frames.png) | [Recording](after/search.mp4) · [Frames](after/search-frames.png) |

The font fixture uses `station_id` and `route_code` in both inline code and a preformatted block, plus bold inline `WARN_100`. The VM has DejaVu Sans Mono, JetBrains Mono and Nimbus Mono PS. The baseline requested Liberation Mono for inline code, which GPUI substituted with a proportional font on this VM. The updated reader resolves inline and preformatted code through the same installed monospace fallback. [VM font inventory](font-availability.txt)
