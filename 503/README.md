# Select message header text

Demo mailbox in a private Sway session. The wide captures are 1440 × 900. The narrow captures are 520 × 900.

| View | Before | After |
| --- | --- | --- |
| Tokyo Night | [Closed](dark-before.png) | [Closed](dark-after-idle.png) · [Hover](dark-summary-hover.png) · [Expanded](dark-after-expanded.png) · [Drag from subject to body](dark-after-selection.png) |
| Catppuccin Latte | [Expanded](light-before.png) | [Drag from subject to body](light-after-selection.png) |
| Narrow, Catppuccin Latte | [Expanded](narrow-before.png) | [Same selection after resize](narrow-after-selection.png) |

- The Tokyo Night drag selects the subject, sender, To, Cc, Bcc and body. Wayland primary selection, [right-click › Copy](dark-copy-menu.png) and the keyboard yank all returned the same [plain text](copied.txt).
- A [double-click in the To address](dark-recipient-word.png) selects the word `ada` and leaves recipients expanded.
- A click [expands](dark-to-me-expanded.png) the `to me` row in a Web message. Another click [folds](dark-to-me-folded.png) it.
- A normal-speed click on recipient text shows [press feedback](dark-recipient-press.png) while the row is available for a second click. The disclosure starts when the interval closes. [Recording](normal-recipient-click.mp4) · [Frames](normal-recipient-click-frames.png)
- The keyboard recording starts with a recipient click and uses `V k k 5k y` from the body. Its motion clock runs at one tenth speed. [Visual line mode](dark-visual-line.png) · [Recording](slow-keyboard.mp4) · [Frames](slow-keyboard-frames.png)
