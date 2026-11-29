# Responsive newsletter placeholder

Harbor Dispatch uses 40 width breakpoints. Its 500 px hero appears when the reader's CSS viewport reaches 500 px. The fixture is `crates/fell-render/fixtures/web-responsive-newsletter.html` in the #360 branch.

| Web viewport | Placeholder | WebKit snapshot |
| --- | ---: | ---: |
| 499 px | 196 px | 184 px |
| 500 px | 696 px | 684 px |

These heights are from WebKit calibration in both color schemes. The placeholder keeps the existing 12 px allowance.

The contact sheet shows the 500 px viewport. The top row uses the original grouped estimate. The bottom row uses the refined estimate. Each row shows the reserved height, the transition, and the final WebKit snapshot.

![The same newsletter before and after the active width is resolved](placeholder-comparison.png)

| App viewport | Before | After |
| --- | --- | --- |
| Tokyo Night, 562 × 780 | [Placeholder](before-placeholder.png), [snapshot](dark-500-before.png), [keyboard capture](dark-500-before.mp4) | [Placeholder](after-placeholder.png), [snapshot](dark-500-after.png), [keyboard capture](dark-500-after.mp4) |
| Catppuccin Latte, 561 × 780 | [Snapshot](light-499-before.png) | [Snapshot](light-499-after.png) |
| Tokyo Night, 1140 × 820 | [Snapshot](wide-before.png) | [Snapshot](wide-after.png) |

The one-pane app viewport uses 62 px for frame and message insets, leaving 499 or 500 CSS px for WebKit. The baseline build is db9f7eed4875 with the original grouped estimator. The after build is 3a6ec0d48876. The recordings were made in software-rendered OrbStack.
