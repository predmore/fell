# Thread-list motion evidence

The baseline is `171b8693993d`. The slowed recordings use `36c28cf6f670`. Both builds use Fell's demo mailbox in headless Sway. The wide captures use 1000 × 700 px and the narrow captures use 490 × 700 px. The recordings use a temporary patch that advances the motion clock at one tenth of wall-clock speed. The CPU replays use the normal clock with the recorder off.

| Layout | Before | After | Recordings |
| --- | --- | --- | --- |
| Tokyo Night | [PNG](dark-before.png) | [PNG](dark-after.png) | [Picker and batch](dark-motion.mp4) · [Single archive and web reader](dark-single-motion.mp4) |
| Catppuccin Latte | [PNG](light-before.png) | [PNG](light-after.png) | [Picker and batch](light-motion.mp4) |
| Tokyo Night, 490 px | [PNG](narrow-before.png) | [PNG](narrow-after.png) | [Enter, Esc, folders, and far jump](narrow-motion.mp4) · [Picker and batch](narrow-batch-motion.mp4) |

## Rebase verification

At `3236767788dc`, the top row shows four marked threads fading out before the survivors close the gaps. The bottom row shows Undo opening those gaps and restoring all four threads. [Frame strip at one-tenth speed](rebase-32367677-archive-undo.png).

## Round 6

[Final pending Undo replays at normal and slowed speeds, with the retained WebKit reader](round-6/README.md).

## Round 5

[Four-mark archive slides, isolated picker undo, and the wide WebKit handoff](round-5/README.md).

## Round 4

[Dark, light, and narrow replays, including the cursor during interrupted undo](round-4/README.md).

## Round 3

[Final batch replays, recaptured narrow baseline, and reader and pointer checks](round-3/README.md).

## Round 2

[Review fixes, new recordings and frame sequences](round-2/README.md).

## Round 1 frame sequences

The independent UX score was 7/10. The judge flagged crowded restored rows, empty selection bands, and a brightness flash when undo returned to the held reader.

Each sheet reads left to right, top to bottom. The accompanying recordings and frame logs show the whole flow.

- The first picker Move is followed by undo during the fade. A five-row Move and undo during the slide follow. Tokyo Night [picker exit](dark-picker-frames.png) and [long slide](dark-long-frames.png), Catppuccin Latte [picker exit](light-picker-frames.png) and [long slide](light-long-frames.png).
- Alternating marks are archived, undone, and archived again before the rows have settled. The flow also presses a navigation key during the slide. [Tokyo Night](dark-mixed-frames.png) · [Catppuccin Latte](light-mixed-frames.png) · [490 px](narrow-mixed-frames.png)
- A single archive fades out both text lines until a neighboring row reaches them. [Tokyo Night](dark-archive-frames.png)
- A Move from a web-rendered message holds its rendered body through the picker exit and leaves the same view in place through rapid undo. [Early build](web-reader-before-fix.png) · [Current frames](web-reader-hold-frames.png)
- At 490 px, `j` followed by Enter opens the reader. Esc shows the list with its first letters still in view. A second `j` and Enter interrupt the return. [Frames](narrow-return-frames.png)

## CPU replay

The normal-clock replay runs `gs`, `gi`, `G`, and `gg`, then exercises narrow `j`, Enter, and Esc. The frame log reports UI-thread CPU time for the full frame. The read-ahead tag identifies frames where the candidate shaped a row or a card. The baseline did not tag individual read-ahead frames.

Both runs began with three GUI builds and two light builds on the shared OrbStack VM. The candidate for this replay was `69f1b46b3c13`. The medians fell by about 16% across three `s` frames and 41% across two narrow Enter frames. The matches are few and warm-tagged frames include the visible inbox and reader paint, so these runs leave the 3 ms warm-frame target open. Samples of the store read-ahead thread were almost entirely `futex_wait` in both runs. They did not identify the source of the intermittent off-CPU prepaint wait. The hardware key-to-paint check remains in #192.

| Build | Frame log | Trace | Thread wait channels |
| --- | --- | --- | --- |
| Baseline | [JSONL](baseline-perf.jsonl) | [JSONL](baseline-perf-trace.jsonl) | [TSV](baseline-perf-wchan.tsv) |
| Candidate | [JSONL](candidate-perf.jsonl) | [JSONL](candidate-perf-trace.jsonl) | [TSV](candidate-perf-wchan.tsv) |

### Quiet replay

The same replay ran again with the shared build queue drained. The candidate was `36c28cf6f670`. Median UI CPU for two narrow Enter frames fell by about half. Across three `s` frames, the medians were nearly equal. The baseline did not label read-ahead work. The candidate's 94 tagged frames included visible pane paint and still exceeded the 3 ms warm-frame target.

In both runs the read-ahead lane was in `futex_wait` for more than 99% of its samples. Across the sampled `g` and `s` frames, prepaint wall time minus total frame CPU did not expose a 10 ms lower bound on off-CPU wait. This replay did not isolate the stall reported in #192.

| Build | Frame log | Trace | Thread wait channels |
| --- | --- | --- | --- |
| Baseline | [JSONL](baseline-quiet.jsonl) | [JSONL](baseline-quiet-trace.jsonl) | [TSV](baseline-quiet-wchan.tsv) |
| Candidate | [JSONL](candidate-quiet.jsonl) | [JSONL](candidate-quiet-trace.jsonl) | [TSV](candidate-quiet-wchan.tsv) |
