# Reply quote preservation

The reader fixture contains an indented code snippet with a literal `>`, tab-separated rows, and an older nested reply. In the keyboard replay, `v` then `G` selects the visible parts of the message. `r` opens the reply and `Space m q` toggles the collapsed quote.

| View | Before | After |
| --- | --- | --- |
| Selected lines in Tokyo Night | [Screenshot](baseline-excerpt-expanded.png) | [Screenshot](dark-expanded.png) |
| Whole reply in Catppuccin Latte | [Screenshot](baseline-light-expanded.png) | [Screenshot](light-expanded.png) |
| Whole reply at 480 px | [Screenshot](baseline-narrow-expanded.png) | [Screenshot](narrow-expanded.png), [scrolled with Ctrl-d](sol-qa-narrow-scroll-down.png) |
| Same server draft opened from a fresh profile | [Screenshot](baseline-imported-collapsed.png) | [Collapsed](imported-collapsed.png), [expanded](imported-expanded.png) |

The import replay starts with a test IMAP server after it accepts Fell's draft APPEND. In separate profiles, `g d` and Enter open the server draft. The imported editor keeps the reply body and the collapsed quotation separately.

[Keyboard recording](dark-flow.mp4) · [Recording frames](dark-flow-frames.png)
