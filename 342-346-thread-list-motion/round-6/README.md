# Thread-list motion, round 6

The demo runs use `23763fdc0f1c`. A temporary QA patch injects a 500 ms wait at the beginning of the Move store operation in the normal-clock captures so the pending Undo window is visible on every run. The slowed captures use one tenth speed and the ordinary store path.

## Pending Undo at 490 px

Press `u` shortly after confirming a two-row Move to Archive and let the store finish with no other input. The status bar shows “Undoing…” during the wait. Offsite and Mira stay where they were painted until the folder read returns. The restored list returns to 27 unread and the status reads “Undone”. The inbox never posts a late Move notice for the action whose Undo was already requested.

| Normal-clock take | Frame strip | Replay | Key trace |
| --- | --- | --- | --- |
| First | [PNG](picker-1-1-frames.png) | [MP4](picker-1-1-motion.mp4) | [JSONL](picker-1-1-trace.jsonl) |
| Second | [PNG](picker-1-2-frames.png) | [MP4](picker-1-2-motion.mp4) | [JSONL](picker-1-2-trace.jsonl) |
| Third | [PNG](picker-1-3-frames.png) | [MP4](picker-1-3-motion.mp4) | [JSONL](picker-1-3-trace.jsonl) |

The second and third takes received Undo 119 ms and 70 ms after confirming Move. These intervals identify the test input sequence. [Prior normal-clock replays with continued collapse](../round-5/README.md)

## Repeated Undo and slowed replays

- Press `u` twice, 15 ms apart, during the delayed Move. The second command reports “Nothing to undo” while the first restore reaches the reader. The list stays at its painted positions and returns to 27 unread. Each key still runs its own undo command. [Frames](picker-1-repeat-frames.png) · [Replay](picker-1-repeat-motion.mp4) · [Key trace](picker-1-repeat-trace.jsonl)
- Repeat the Move and undo at one tenth speed with the ordinary store path. All three return to the same unread count with Undo as the last key. [Frames](picker-10-1-frames.png) · [Take 1](picker-10-1-motion.mp4) · [Take 2](picker-10-2-motion.mp4) · [Take 3](picker-10-3-motion.mp4) · [Verification](verification.tsv)

## Wide WebKit hold

The reader keeps the rendered Northpine message through the picker exit and the fast undo. The settled start and return screenshots match pixel for pixel, and the reader body keeps the same brightness throughout the sampled transition. [Frames](wide-hold-frames.png) · [Replay](wide-hold-motion.mp4) · [Key trace](wide-hold-trace.jsonl)

The independent Opus UX review scored this round 9/10. It confirmed the pending status, preserved row positions and smooth restoration in the three normal-clock takes, and called out the second Undo's message as minor polish.

[Four-mark Archive in dark, light, and narrow](../round-5/README.md) · [Settled comparison shots and interrupted undo](../round-4/README.md) · [Narrow pane changes and list jumps](../round-3/README.md)
