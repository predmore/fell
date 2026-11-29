# Thread-list motion, round 3

The batch clips use `b0079cc325f0` on headless Sway with the demo mailbox. The single archive, reader, narrow navigation, and pointer clips use `e2f97fd10d41`. The motion clock runs at one tenth of wall-clock speed. Frame strips read left to right, top to bottom. The key traces record the input in each matching clip.

| Layout | Before | After | Replay |
| --- | --- | --- | --- |
| Tokyo Night, 1000 px | [PNG](../dark-before.png) | [PNG](dark-after.png) | [Batch](dark-motion.mp4) · [Single and web reader](dark-single-motion.mp4) |
| Catppuccin Latte, 1000 px | [PNG](../light-before.png) | [PNG](light-after.png) | [Batch](light-motion.mp4) |
| Tokyo Night, 490 px | [PNG](narrow-before.png) | [PNG](narrow-after.png) | [Batch](narrow-batch-motion.mp4) · [Pane changes and list jumps](narrow-motion.mp4) |

The narrow baseline was recaptured at 490 × 700 px from `171b8693993d`, after the list had settled. It replaces the comparison image referenced by earlier rounds.

The independent UX score was 8/10. The judge confirmed the departure fade and identified an undo highlight that could move across gaps. The following round keeps the highlight with its row. [Round 4](../round-4/README.md)

## Frame sequences

An uninterrupted batch archive shows the departure fade before the neighboring rows close in. [Dark detail](dark-departure-detail.png) · [Light detail](light-departure-detail.png) · [490 px detail](narrow-departure-detail.png)

- Confirm a two-row Move, then undo during the picker fade. [Dark](dark-picker-frames.png) · [Light](light-picker-frames.png) · [490 px](narrow-picker-frames.png)
- Confirm a five-row Move, then undo during the slide. Departing text and its selection fill fade together before the space closes. A newly selected row’s fill comes in with its text. [Dark](dark-long-frames.png) · [Light](light-long-frames.png) · [490 px](narrow-long-frames.png)
- Archive alternating marked rows, undo, archive again, press `j` during the slide, then undo again. [Dark](dark-mixed-frames.png) · [Light](light-mixed-frames.png) · [490 px](narrow-mixed-frames.png)
- Archive and restore one row. Both lines stay together through the handoff. [Frames](dark-archive-frames.png)
- Move from the web-rendered reader and undo during picker exit. The body keeps its brightness when the same layout returns. [Frames](web-reader-hold-frames.png)
- Open the reader’s disclosures, Move the thread, then undo while the picker is closing. The reopened layout keeps its fade. [Frames](reader-disclosure-frames.png) · [Replay](dark-scrolled-motion.mp4)
- Press `j` during the Move picker fade. The new cursor fades in after the hold. [Frames](cursor-handoff-frames.png) · [Replay](dark-handoff-motion.mp4)
- At 490 px, open the reader, press Esc, then interrupt the return with `j` and Enter. The same replay switches folders, pages down, interrupts the page with `G`, then uses `gg`. [Pane return](narrow-return-frames.png) · [Folder replacement](narrow-folder-frames.png) · [Capped jumps](narrow-landing-frames.png)
- Click Teo’s row while it slides after archiving Offsite plan. The reader opens Teo’s conversation. [Before archive](mouse-before.png) · [During the slide](mouse-during.png) · [After the click](mouse-after.png) · [Replay](mouse-motion.mp4)

[Normal-clock CPU replay and prior UX evidence](../README.md).
