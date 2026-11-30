# Counted visual selection across 2,000 table rows

The demo fixture alternates one-line cells with split paragraphs and staggered line wraps. Tokyo Night and Catppuccin Latte use a grid at 1280×900. Tokyo Night uses stacked cells at 490×900. The recordings show `v` starting on the first table text, and `9999j` selecting through row 2,000 and revealing the same head before and after. The motion clock runs at 1/5 speed. The recordings illustrate selection and scroll behavior on the software-rendered VM.

| Layout | Before | After |
| --- | --- | --- |
| Tokyo Night | [Start](before/dark/start.png) · [End](before/dark/end.png) · [Frames](before/dark/count-frames.png) · [Recording](before/dark/count.mp4) | [Start](after/dark/start.png) · [End](after/dark/end.png) · [Frames](after/dark/count-frames.png) · [Recording](after/dark/count.mp4) |
| Catppuccin Latte | [Start](before/light/start.png) · [End](before/light/end.png) · [Frames](before/light/count-frames.png) · [Recording](before/light/count.mp4) | [Start](after/light/start.png) · [End](after/light/end.png) · [Frames](after/light/count-frames.png) · [Recording](after/light/count.mp4) |
| Narrow Tokyo Night | [Start](before/narrow/start.png) · [End](before/narrow/end.png) · [Frames](before/narrow/count-frames.png) · [Recording](before/narrow/count.mp4) | [Start](after/narrow/start.png) · [End](after/narrow/end.png) · [Frames](after/narrow/count-frames.png) · [Recording](after/narrow/count.mp4) |

## Relative CPU work

The paired quiet-window runs used debug test binaries from the same Linux VM. Both used the same generated 2,000-row document and selection test, with a temporary thread-CPU measurement around `visual_move` only. Both passed and reached the same grid and stacked endpoints.

| Motion | Baseline CPU divided by updated CPU |
| --- | ---: |
| Grid `9999j` | 846× |
| Grid `9999k` | 820× |
| Stacked `9999j` | 1,798× |
| Stacked `9999k` | 1,775× |

The measurement excludes layout, paint and presentation. [#553 tracks the full key-to-frame budget on GPU hardware.](https://github.com/predmore/fell/issues/553)
