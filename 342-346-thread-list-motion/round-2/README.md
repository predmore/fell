# Thread-list motion, round 2

Captured from `557ac1387fc2` on headless Sway with the demo mailbox. The motion clock runs at one tenth of wall-clock speed. The PNG sheets read left to right, top to bottom. Each trace records the keyboard actions in the matching clip.

| Layout | Before | After | Replay |
| --- | --- | --- | --- |
| Tokyo Night, 1000 px | [PNG](../dark-before.png) | [PNG](dark-after.png) | [Batch](dark-motion.mp4) · [Single and web reader](dark-single-motion.mp4) |
| Catppuccin Latte, 1000 px | [PNG](../light-before.png) | [PNG](light-after.png) | [Batch](light-motion.mp4) |
| Tokyo Night, 490 px | [PNG](../narrow-before.png) | [PNG](narrow-after.png) | [Batch](narrow-batch-motion.mp4) · [Pane changes and list jumps](narrow-motion.mp4) |

The independent UX score was 8/10. The final round includes updates to the batch highlight and a recaptured 490 px baseline. [Round 3](../round-3/README.md)

## Frame sequences

- Confirm a two-row Move, then undo during the picker fade. The rows dim on confirmation and keep their positions through the picker exit. The outgoing reader remains visible during that hold. [Dark](dark-picker-frames.png) · [Light](light-picker-frames.png) · [490 px](narrow-picker-frames.png)
- Confirm a five-row Move, then undo during the slide. Restored text comes back as there is space for both lines. The departure highlight loses opacity with its text. [Dark](dark-long-frames.png) · [Light](light-long-frames.png) · [490 px](narrow-long-frames.png)
- Archive four alternating rows, undo, archive again, navigate before the rows settle, then undo again. [Dark](dark-mixed-frames.png) · [Light](light-mixed-frames.png) · [490 px](narrow-mixed-frames.png)
- Archive and restore one row. Both lines stay together through the handoff. [Frames](dark-archive-frames.png)
- Move from the web-rendered reader and undo during the picker exit. The white body keeps its brightness. [Frames](web-reader-hold-frames.png)
- Press `j` while the Move picker is fading. The new cursor fades in after the hold. [Frames](cursor-handoff-frames.png) · [Replay](dark-handoff-motion.mp4)
- At 490 px, open the reader, press Esc, then interrupt the return with `j` and Enter. The same replay switches folders, pages down three times, and uses `G` and `gg`. [Pane return](narrow-return-frames.png) · [Folder replacement](narrow-folder-frames.png) · [Capped jump](narrow-landing-frames.png)

- Click Teo’s row while it slides after archiving Offsite plan. The reader opens Teo’s conversation. [Before archive](mouse-before.png) · [During the slide](mouse-during.png) · [After the click](mouse-after.png) · [Replay](mouse-motion.mp4)

[Normal-clock CPU replay and prior UX evidence](../README.md).
