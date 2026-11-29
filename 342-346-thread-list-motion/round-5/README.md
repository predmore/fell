# Thread-list motion, round 5

The archive and narrow picker recordings use `1ff70d173899` in Fell's demo mailbox under headless Sway. Atlas and presentation cost vary with shared OrbStack load. The archive clips and narrow picker frame strips use one tenth speed. The three isolated narrow tests marked `1` use the normal clock. Tests marked `10` use one tenth speed.

## Four-mark Archive

The alternating marks select Offsite, Teo, Ada's Cabin weekend, and Ada's Row height for the inbox. Lakeside stays in the list and slides up four slots from its painted position. The rows below the viewport enter from below. The marked Ada row still shows both lines as its fill fades. Each replay leaves the archive time to finish, then presses Undo.

| Layout | Frame strip | Replay | Key trace |
| --- | --- | --- | --- |
| Tokyo Night, 1000 px | [PNG](dark-archive-survivors.png) | [MP4](dark-archive-only-motion.mp4) | [JSONL](dark-archive-trace.jsonl) |
| Catppuccin Latte, 1000 px | [PNG](light-archive-survivors.png) | [MP4](light-archive-only-motion.mp4) | [JSONL](light-archive-trace.jsonl) |
| Tokyo Night, 490 px | [PNG](narrow-archive-survivors.png) | [MP4](narrow-archive-only-motion.mp4) | [JSONL](narrow-archive-trace.jsonl) |

## Isolated narrow picker undo

Each take confirms a two-row Move to Archive and ends on `u`. All six takes return to 27 unread without further input. The rows remain during the slowed picker exit. In two normal-clock takes they start to collapse while the undo waits on the store. The matching frame logs show the folder callback and a subsequent paint. [Before](isolated-picker/before.png) · [After](isolated-picker/after.png) · [Verification](isolated-picker/verification.tsv)

| Clock | Take 1 | Take 2 | Take 3 |
| --- | --- | --- | --- |
| Normal | [MP4](isolated-picker/picker-1-1-motion.mp4) | [MP4](isolated-picker/picker-1-2-motion.mp4) | [MP4](isolated-picker/picker-1-3-motion.mp4) |
| One tenth speed | [Frames](isolated-picker/picker-10-1-frames.png) · [MP4](isolated-picker/picker-10-1-motion.mp4) | [Frames](isolated-picker/picker-10-2-frames.png) · [MP4](isolated-picker/picker-10-2-motion.mp4) | [Frames](isolated-picker/picker-10-3-frames.png) · [MP4](isolated-picker/picker-10-3-motion.mp4) |

The original late callback arrived before the next key. In one instrumented repeat the undo transaction waited behind the move transaction. In another repeat, callback delivery followed the committed move by a longer interval. The VM recordings leave hardware confirmation open. [Store-delay follow-up #426](https://github.com/predmore/fell/issues/426)

## Review

Opus scored this round 8/10. The judge confirmed that Lakeside slides through all four slots and Ada's design row fades with the other marked rows. The normal-clock collapse while Undo was pending kept the score below the gate.

Build `8a70bb606ff1` rechecked the wide WebKit snapshot after the All inboxes integration. The rendered body stays visible while Move's card fades. [Frames](dark-web-picker-frames.png) · [Replay](dark-web-picker-motion.mp4)

[Before-and-after comparisons and interrupted-undo captures](../round-4/README.md) · [Earlier WebKit, narrow pane, and pointer replays](../round-3/README.md)
