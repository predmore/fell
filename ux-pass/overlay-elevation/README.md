# Overlay elevation

The demo profile runs in headless Sway. Dark is Tokyo Night at 1440 × 900, light is Catppuccin Latte at 1440 × 900, and narrow is Tokyo Night at 760 × 900. The baseline is main at `e6c731cb`.

| Overlay | Dark | Light | Narrow |
| --- | --- | --- | --- |
| Command palette | [Before](../before/dark-08-command-palette.png) · [After](dark-08-command-palette.png) | [Before](../before/light-08-command-palette.png) · [After](light-08-command-palette.png) | [Before](../before/narrow-08-command-palette.png) · [After](narrow-08-command-palette.png) |
| Appearance settings | [Before](../before/dark-10c-settings-appearance.png) · [After](dark-10c-settings-appearance.png) | [Before](../before/light-10c-settings-appearance.png) · [After](light-10c-settings-appearance.png) | [Before](../before/narrow-10c-settings-appearance.png) · [After](narrow-10c-settings-appearance.png) |
| Which-key | [Before](../before/dark-09a-which-key.png) · [After](dark-09a-which-key.png) | [Before](../before/light-09a-which-key.png) · [After](light-09a-which-key.png) | [Before](../before/narrow-09a-which-key.png) · [After](narrow-09a-which-key.png) |
| Folder picker | [Before](../before/dark-07a-folder-picker.png) · [After](dark-07a-folder-picker.png) | [Before](../before/light-07a-folder-picker.png) · [After](light-07a-folder-picker.png) | [Before](../before/narrow-07a-folder-picker.png) · [After](narrow-07a-folder-picker.png) |

The [keyboard recording](keyboard.mp4) opens the palette, filters for Archive, dismisses it with Escape, then opens and dismisses the folder picker, which-key and Appearance settings. The [palette frames](palette-frames.png) show the panel and the backdrop travelling through the same fade.

Compose keeps its palette and which-key in their existing locations. See the [compose palette](compose-palette.png) and [compose which-key](compose-which-key.png).

The baseline and updated demo runs used separate local fixture profiles. Read markers, unread totals, and message ages can differ slightly even when the same conversation is selected.

Help uses the same panel and backdrop as the other inbox overlays. [Tokyo Night](dark-09b-help.png) · [Catppuccin Latte](light-09b-help.png)

The permanent-delete confirmation keeps its status-bar location. Escape dismissed each demo prompt. [Tokyo Night](dark-delete-confirmation.png) · [Catppuccin Latte](light-delete-confirmation.png)

With `FELL_REDUCE_MOTION=1`, the palette and its backdrop appear together in one frame and leave together in one frame. [Recording](reduced-motion.mp4) · [Captured frames](reduced-motion-frames.png)

Compare the header and body text in the [uncovered draft](compose-base.png) and the [open palette](compose-palette.png) to see the backdrop. The shadow on which-key leaves the draft text at its prior contrast.
