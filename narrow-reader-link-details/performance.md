### Folder-switch timing investigation

The earlier developer-build comparison recorded a first keyed `gi` frame median of 3.50 ms before #381 and 4.54 ms after it. On the updated run, four of five keyed frames preceded the Folder Inbox row reply and were marked as non-animated. The 4.54 ms median sample itself occurred before its row reply. The outgoing snapshot can only be built and displayed after the reply, so repainting it cannot account for the reported median. The one sample that overlapped a reply and the fade took 22.57 ms of UI-thread CPU time. The data cannot isolate how much of that frame came from rebuilding each layer. The outgoing rows are rebuilt only when they intersect the pane. While the incoming opacity is zero, the uniform list keeps fixed-height slots, its scroll handle and the row snapshot data for an interrupted switch. It skips building and shaping the hidden row elements. [Original trace logs](https://github.com/predmore/fell/tree/ux-evidence/header-topbar-text-layout#ui-thread-cpu-comparison)

### Quiet-window replay

The baseline is the rebased #381 build (`d7f1cd5a`). The updated binary is `6ca01f2c`, with the folder paint optimization in this PR. Both are development builds in the same 540 × 760 software-rendered VM. The semaphore drained before the window opened. I alternated `gs` and `gi` 16 times per build, then discarded the first warm-up switch in each direction. One baseline `gi` had no qualifying paired frame. The table shows median UI-thread CPU time through paint.

| Key | Baseline keyed | Updated keyed | Baseline first frame after rows | Updated first frame after rows | Paired samples before and after |
| --- | ---: | ---: | ---: | ---: | --- |
| `gs` | 7.66 ms | 7.05 ms | 12.04 ms | 7.33 ms | 15 / 15 |
| `gi` | 4.27 ms | 4.03 ms | 22.30 ms | 5.19 ms | 14 / 15 |

The first frame after the Inbox row reply used less UI-thread CPU with the hidden incoming row trees omitted. The keyed samples include cases where a fast row reply landed before the keyed frame. GPU and display presentation are outside these measurements.

[Baseline JSONL](folder-cpu-before.jsonl) · [Updated JSONL](folder-cpu-after.jsonl) · [Sample selection script](summarize-cpu.py)
