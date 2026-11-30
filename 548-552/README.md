# Reply quotes with row spans and spacer columns

The same synthetic Harbour receipt is shown in a private Sway session. Tokyo Night and Catppuccin Latte use a 1280 × 900 display. The narrow Tokyo Night captures use a 490 × 900 display.

| Layout | Before | After |
| --- | --- | --- |
| Tokyo Night | [Expanded quote](before/dark/reply-expanded.png) | [Expanded quote](after/dark/reply-expanded.png) |
| Catppuccin Latte | [Expanded quote](before/light/reply-expanded.png) | [Expanded quote](after/light/reply-expanded.png) |
| Narrow | [Expanded](before/narrow/reply-expanded.png) · [Scrolled](before/narrow/reply-scrolled.png) | [Expanded](after/narrow/reply-expanded.png) · [Scrolled](after/narrow/reply-scrolled.png) |
| Keyboard flow | [Frames](before/dark/reply-frames.png) · [Recording](before/dark/reply.mp4) | [Frames](after/dark/reply-frames.png) · [Recording](after/dark/reply.mp4) |

Workshop covers both rows of the expanded quote, the first Qty remains empty, and all three amounts line up under Price. The decorative thumbnail column is omitted. In the narrow quote, each Workshop row shows its group label. The [before](before/dark/reader.png) and [after](after/dark/reader.png) reader captures show the received layout. [#565](https://github.com/predmore/fell/issues/565) tracks aligning spans in the received reader.

Opus UX scored [round 1](round-1/dark.png) **8/10** and round 2 **9/10**. Round 2 preserves the spanning cell's divider and repeats its label when the table stacks.
