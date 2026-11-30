# Select message header text

Demo mailbox in a private Sway session. The wide captures are 1440 × 900. The narrow captures are 520 × 900.

| View | Before | After |
| --- | --- | --- |
| Tokyo Night | [Closed](dark-before.png) | [Closed](dark-after-idle.png) · [Hover](dark-summary-hover.png) · [Expanded](dark-after-expanded.png) · [Drag from subject to body](dark-after-selection.png) |
| Catppuccin Latte | [Expanded](light-before.png) | [Drag from subject to body](light-after-selection.png) |
| Narrow, Catppuccin Latte | [Expanded](narrow-before.png) | [Same selection after resize](narrow-after-selection.png) |

- [Recipient clicks at normal speed](normal-recipient-click.mp4) and [frames](normal-recipient-click-frames.png). The recipient disclosure starts opening or folding on mouse-up.
- [Double-click on expanded Cc](normal-cc-double-click.mp4) and [frames](normal-cc-double-click-frames.png). The first click folds the row. The second reopens it at the same pointer position.
- [Drag on recipient text](dark-recipient-drag.png) selects it and leaves the disclosure open. [Right-click › Copy on the To address](dark-recipient-copy-menu.png) gives the word `ada`.
- The subject-to-body drag selects the subject, sender, To, Cc, Bcc and body. Wayland primary selection, [right-click › Copy](dark-copy-menu.png) and the keyboard yank returned the same [plain text](copied.txt).
- The [keyboard recording](slow-keyboard.mp4) shows `V k k 5k y` from the body at one-tenth motion speed. [Frames](slow-keyboard-frames.png) · [Visual line mode](dark-visual-line.png)
