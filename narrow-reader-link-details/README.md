# Narrow reader details and preformatted text

The standard-clock captures use rebased #381 for the baseline and `fc1aaa1c` for the updated app. The product patch rebased unchanged. The slowed capture uses the same patch on the newer base at `518c3169`.

The Northpine newsletter is the stock demo. Both captures start from copies of the same demo database. The native fixture has two links on one host with different path endings. The code block uses the CSV rows that reproduced #378. Widths are logical pixels in isolated Sway.

| View | Before | After |
| --- | --- | --- |
| Newsletter sender at 490 px | [Before](before/northpine-490.png) | [After](after/northpine-490.png) |
| Long sender and address at 490 px | [Before](before/long-sender-490.png) | [After](after/long-sender-490.png) |
| Newsletter “View in browser” at 490 px | [Before](before/northpine-link-490.png) | [After](after/northpine-link-490.png) |
| Newsletter “Shop the sale” in Catppuccin Latte at 490 px | [Before](before/northpine-link-light-490.png) | [After](after/northpine-link-light-490.png) |
| Newsletter “View in browser” in Catppuccin Latte at 420 px | [Before](before/northpine-link-light-420.png) | [After](after/northpine-link-light-420.png) |
| Native link focused at 490 px | [Before](before/native-observation-490.png) | [After](after/native-observation-490.png) |
| Another link on the same host | [Before](before/native-route-490.png) | [After](after/native-route-490.png) |
| Native link hovered at 490 px | [Before](before/native-hover-490.png) | [After](after/native-hover-490.png) |
| Link mismatch at 490 px, Tokyo Night | [Before](before/mismatch-490.png) | [After](after/mismatch-490.png) |
| Link mismatch at 420 px, Catppuccin Latte | [Before](before/mismatch-light-420.png) | [After](after/mismatch-light-420.png) |
| Native link focused in split view at 1000 px | [Before](before/native-link-1000.png) | [After](after/native-link-1000.png) |
| Long URL authority at 360 px | [Before](before/long-authority-360.png) | [After](after/long-authority-360.png) |
| Code block at 1500 px | [Before](before/code-1500.png) | [After](after/code-1500.png) |
| Code block at 490 px | [Before](before/code-490.png) | [After](after/code-490.png) |

Some captures based on a fixed startup delay still showed the inbox. The retake checks whether Enter reaches Fell. The retake checked Sway focus, waited for a completed paint after the row reply, and confirmed one Enter in the application trace for each of 16 launches across the two builds. On the updated build the bottom 32 pixels are identical in the keyboard-focused and mouse-hovered shots of the observation-sheet link.

The mismatch and long-authority shots hover the first link in the message.

The standard-clock keyboard recordings show the link preview following Tab through the newsletter. The frame strips are sampled from the recordings and read left to right, then top to bottom. The slow build runs the preview and folder fades at 1/10 speed to show their order.

[Before keyboard recording](before/newsletter-links.mp4) · [After keyboard recording](after/newsletter-links.mp4) · [Slowed link and status frames](slow/newsletter-status-frames.png) · [Slowed folder-switch frames](slow/folder-switch-frames.png)

The test VM had DejaVu Sans Mono and Nimbus Mono PS installed. The hardcoded Liberation Mono request was missing and GPUI selected a proportional fallback. Fell used that font's width of `m` for every glyph when calculating the line breaks. The two code shots at 1500 px show three source lines that wrapped before and fit after the font selection change.

[Quiet-window UI-thread CPU comparison](performance.md)
