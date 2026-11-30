# Native table selection

Fell renders the same 2,000-row demo table in both builds. Even rows contain split cell paragraphs and staggered lines. The two-column test fixture uses Tokyo Night and Catppuccin Latte at 1280 × 900 and stays a grid at 490 × 900. The original three-column fixture from #535 stacks at 490 × 900.

| Layout | Before | After |
| --- | --- | --- |
| Tokyo Night | [Start](before/dark/start.png) · [End](before/dark/end.png) · [Return](before/dark/return.png) · [Frames](before/dark/count-frames.png) · [Recording](before/dark/count.mp4) | [Start](after/dark/start.png) · [End](after/dark/end.png) · [Return](after/dark/return.png) · [Frames](after/dark/count-frames.png) · [Recording](after/dark/count.mp4) |
| Catppuccin Latte | [Start](before/light/start.png) · [End](before/light/end.png) · [Return](before/light/return.png) · [Frames](before/light/count-frames.png) · [Recording](before/light/count.mp4) | [Start](after/light/start.png) · [End](after/light/end.png) · [Return](after/light/return.png) · [Frames](after/light/count-frames.png) · [Recording](after/light/count.mp4) |
| Narrow Tokyo Night | [Start](before/narrow/start.png) · [End](before/narrow/end.png) · [Return](before/narrow/return.png) · [Frames](before/narrow/count-frames.png) · [Recording](before/narrow/count.mp4) | [Start](after/narrow/start.png) · [End](after/narrow/end.png) · [Return](after/narrow/return.png) · [Frames](after/narrow/count-frames.png) · [Recording](after/narrow/count.mp4) |
| 490 px #535 stacked | [Start](before/stacked-535/start.png) · [End](before/stacked-535/end.png) · [Return](before/stacked-535/return.png) · [Frames](before/stacked-535/count-frames.png) · [Recording](before/stacked-535/count.mp4) | [Start](after/stacked-535/start.png) · [End](after/stacked-535/end.png) · [Return](after/stacked-535/return.png) · [Frames](after/stacked-535/count-frames.png) · [Recording](after/stacked-535/count.mp4) |

The flow enters visual mode with `v`, selects to the bottom with `9999j`, and returns with `9999k`. Still captures show the selected text and caret at both ends. The recordings pause between inputs so the endpoints can be inspected. The timing comparison below uses separate runs.

Opus UX scored the grid layouts **9/10** and the original stacked layout **9/10**.

[Before](before/stacked-535/settled-end.png) and [after](after/stacked-535/settled-end.png) show the stacked endpoint after both scrolls settle. The reader pixels match, including the caret and bottom edge.

## Relative frame work

The paired runs used the same debug builds and fixtures in a quiet OrbStack window, with no recorder running. Ratios divide the baseline peak by the candidate peak for each phase. CPU is UI-thread CPU time. Build, layout, prepaint and paint are the corresponding frame-log phase durations. Each counted interval includes the selection and its scroll to the endpoint.

| Layout | Input | CPU | Build | Layout | Prepaint | Paint |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1280 px grid | `v` | 42.39× | 19.81× | 375.87× | 5.51× | 19.19× |
| 1280 px grid | `9999j` | 12.78× | 25.15× | 224.12× | 1.51× | 12.35× |
| 1280 px grid | `9999k` | 15.73× | 16.53× | 186.53× | 1.68× | 8.39× |
| 490 px grid | `v` | 25.12× | 8.29× | 140.77× | 3.17× | 15.26× |
| 490 px grid | `9999j` | 20.49× | 23.10× | 306.89× | 6.03× | 3.74× |
| 490 px grid | `9999k` | 28.25× | 11.93× | 229.50× | 4.29× | 10.88× |
| 490 px #535 stacked | `v` | 56.79× | 9.13× | 350.93× | 4.68× | 34.99× |
| 490 px #535 stacked | `9999j` | 90.36× | 38.07× | 1387.58× | 6.34× | 43.28× |
| 490 px #535 stacked | `9999k` | 66.38× | 29.19× | 807.78× | 4.77× | 30.67× |

The 8 ms key-to-frame check on GPU hardware is tracked in [#553](https://github.com/predmore/fell/issues/553).
