# Thread-list motion, round 4

The demo mailbox replays use `0404a9048b1b` on headless Sway, with the motion clock slowed to one tenth speed for the picker, list, and reader. The settled comparison shots use `171b8693993d` for the baseline. The wide shots show the rendered WebKit body on both sides. The candidate includes the updated blocked-image preview from #384 on main. The list and status bar match pixel for pixel across all three layouts.

| Layout | Before | After | Keyboard replay |
| --- | --- | --- | --- |
| Tokyo Night, 1000 px | [PNG](dark-before.png) | [PNG](dark-after.png) | [MP4](dark-motion.mp4) |
| Catppuccin Latte, 1000 px | [PNG](light-before.png) | [PNG](light-after.png) | [MP4](light-motion.mp4) |
| Tokyo Night, 490 px | [PNG](narrow-before.png) | [PNG](narrow-after.png) | [MP4](narrow-batch-motion.mp4) |

## Frame sequences

- Confirm a two-row Move, then undo during the picker fade. [Dark](dark-picker-frames.png) · [Light](light-picker-frames.png) · [490 px](narrow-picker-frames.png)
- Move five rows, then undo after the exit hold. [Dark](dark-long-frames.png) · [Light](light-long-frames.png) · [490 px](narrow-long-frames.png)
- Archive alternating marked rows, undo, archive again, navigate during the transition, then undo. Each selected fill stays with its row. [Dark](dark-mixed-frames.png) · [Light](light-mixed-frames.png) · [490 px](narrow-mixed-frames.png)
- Follow the cursor during archive → `j` → undo, including when the restored row is still fading in. [Dark](dark-undo-detail.png) · [Light](light-undo-detail.png) · [490 px](narrow-undo-detail.png)
- Repeat archive → `j` → undo with one selected row in Catppuccin Latte. Its two text lines and fill fade in as the next row moves down. [Frames](single-undo-light-frames.png) · [Replay](single-undo-light-motion.mp4) · [Key trace](single-undo-light-trace.jsonl)

The frame strips read left to right and top to bottom. The JSONL traces record the actions sent in each clip. [Earlier reader, pointer, and narrow-navigation replays](../round-3/README.md) · [CPU replay and previous UX rounds](../README.md)

## Review

Opus scored this take 7/10. The judge confirmed that the cursor fill stays with its own row through interrupted undo. The alternating archive still made some survivors arrive in place when they had to travel over three rows. The judge also caught an unusually late narrow picker undo. Aligning the key and frame logs showed the folder-read callback ran about 42 ms before the next key. Six isolated repeats restored the list with Undo as the last key. The next round checks the longer archive slide and repeats the narrow picker flow at both clock speeds.
