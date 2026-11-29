# Reader reply and context menu

Captured in an isolated `fell-dev clone` with demo mail, Tokyo Night and Catppuccin Latte. The narrow quote capture uses a 700 px window.

| Case | Running-app evidence |
| --- | --- |
| Native link | [Before](native-menu-before.png), [after](native-link-menu.png), [copied URL](native-link-clipboard.txt) |
| Web snapshot link | [Menu](web-link-menu.png), [copied URL](web-link-clipboard.txt) |
| Menu motion at 1/10 clock | [Recording](native-menu-slow.mp4), [frames](native-menu-motion.png) |
| Quoted selection | [Folded before](quote-folded-before.png), [folded after](quote-folded-after.png), [expanded before](quote-expanded-before.png), [expanded after](quote-expanded-after.png) |
| Quote expansion | [Keyboard recording](quote-flow.mp4), [frames](quote-flow-frames.png), [Catppuccin Latte](light-quote-expanded.png), [700 px](narrow-quote-expanded.png) |
| Wheel scroll | [Same selection before scrolling](wheel-reply-before.png), [hint returns when its card becomes the viewport target](wheel-reply-after.png), [r opens the one-line reply](wheel-reply-composer.png) |
| Reply targets | [Older selection without a key hint](older-message-no-key.png), [keyboard reply to the active message with the whole quote](whole-quote-after.png), [reply all with the selected excerpt](reply-all-after.png) |
| Quoted history | [Excerpt keeps its quote depth](nested-quote-after.png) |
| Agent note | [Suggestion owns r](agent-note-visible-no-key.png), [r returns to the menu after wheeling the suggestion away](agent-note-after-wheel.png) |
| Leader set to r | [Before](reply-leader-before.png), [after](reply-leader-after.png), [r opens which-key](reply-leader-which-key.png) |
| Leader set to 2 | [Before](numeric-leader-before.png), [normal mode](numeric-leader-after.png), [reader visual mode](numeric-leader-visual-after.png), [keyboard recording](numeric-leader-flow.mp4), [frames](numeric-leader-frames.png) |

The agent-note demo used a temporary fixture on “Cabin weekend”. The fixture adds a reply suggestion so the visible-note and scrolled-away states can be exercised on the same message. The configured-leader captures each use a temporary profile.

The keyboard recording and its six frames show visual selection, the folded reply, and the expanded quote after `Space m q`.
