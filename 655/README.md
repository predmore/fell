# Discoverable copy and select (#655)

Demo mailbox in a private Sway session. The wide captures are 1440 × 900. The narrow captures are 520 × 900. Before is #644 as merged.

| View | Before | After |
| --- | --- | --- |
| Tokyo Night | [Recipients](before-dark-recipients-hover.png) · [Space](before-dark-which-leader.png) · [Space c](before-dark-which-c.png) | [Sender hover](dark-sender-hover.png) · [Recipients at rest](dark-recipients-rest.png) · [Recipient hover](dark-recipient-hover.png) ([2×](dark-recipient-hover-zoom.png)) · [Copied](dark-recipient-copied.png) ([2×](dark-recipient-copied-zoom.png)) · [Subject hover](dark-subject-hover.png) |
| Tokyo Night menus | | [Person](dark-person-menu.png) · [Sender](dark-sender-menu.png) · [Subject](dark-subject-menu.png) |
| Tokyo Night keys | | [Space](dark-which-leader.png) · [Space y](dark-which-copy.png) · [`:` copy](dark-palette-copy.png) · [Space y r, bcc left out](dark-copied-recipients.png) · [Picker](dark-picker.png) · ["bo"](dark-picker-filtered.png) · [Copied](dark-picker-copied.png) |
| Catppuccin Latte | | [Sender hover](light-sender-hover.png) · [Recipients at rest](light-recipients-rest.png) · [Recipient hover](light-recipient-hover.png) ([2×](light-recipient-hover-zoom.png)) · [Copied](light-recipient-copied.png) ([2×](light-recipient-copied-zoom.png)) · [Person menu](light-person-menu.png) · [Sender menu](light-sender-menu.png) · [Subject menu](light-subject-menu.png) · [Subject hover](light-subject-hover.png) · [`:` copy](light-palette-copy.png) · [Space y r](light-copied-recipients.png) · [Space](light-which-leader.png) · [Space y](light-which-copy.png) · [Picker](light-picker.png) · ["ri"](light-picker-filtered.png) · [Copied](light-picker-copied.png) |
| Narrow, Tokyo Night | [Expanded](before-narrow-open.png) | [Expanded](narrow-open.png) · [Sender hover](narrow-sender-hover.png) · [Recipient hover](narrow-recipient-hover.png) · [Person menu](narrow-person-menu.png) · [Space y](narrow-which-copy.png) · [Picker](narrow-picker.png) |

Motion, recorded with the app clock at one tenth speed (each frame below is 10 ms of app time):

- [Tokyo Night strip](dark-hover-copy-strip.png) and [Catppuccin Latte strip](light-hover-copy-strip.png): hover Bob, move to Ruben (one button fades out as the other fades in), onto Ruben's button, click (cross-fade to the check), leave.
- [Whole hover flow](slow-light-hover-copy.mp4) and [frames](slow-light-hover-copy-frames.png).
- [Space y p, "bo", Enter](slow-light-which-key-picker.mp4) and [frames](slow-light-which-key-picker-frames.png).

The thread list now marks attachments with a drawn paperclip, visible on the "Ada" row in every wide capture, in place of the ⧉ glyph that would read as the copy button.
