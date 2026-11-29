# Stable All Inboxes account labels

The captures use `910c06dde6e9`, stacked on #458, with Fell’s two-account offline fixture in headless Sway. The wide recordings use one-twentieth motion speed. The narrow recording uses one-tenth speed.

Mark Owen and Nina, move them to Archive, wait for Ivo’s row to settle at the top, then undo. The account labels keep the same horizontal position even when the widest date stops being drawn. The date column holds its widest measurement across reads in the same layout. Changing the list width or rebuilding the folder or theme layout recomputes it. This can leave some extra space for dates after a permanent Move or a same-folder page jump.

| Scenario | Motion | Settled views | Replay |
| --- | --- | --- | --- |
| Tokyo Night, 1000 × 700 | [Strip](after/all-dark/move-undo-strip.png) | [Selected](after/all-dark/selected.png) · [Moved](after/all-dark/moved.png) · [Undone](after/all-dark/restored.png) | [Move and Undo](after/all-dark/move-undo.mp4) |
| Catppuccin Latte, 1000 × 700 | [Strip](after/all-light/move-undo-strip.png) | [Selected](after/all-light/selected.png) · [Moved](after/all-light/moved.png) · [Undone](after/all-light/restored.png) | [Move and Undo](after/all-light/move-undo.mp4) |
| Tokyo Night, 490 × 700 | [Strip](after/all-narrow/move-undo-strip.png) | [Selected](after/all-narrow/selected.png) · [Moved](after/all-narrow/moved.png) · [Undone](after/all-narrow/restored.png) | [Move and Undo](after/all-narrow/move-undo.mp4) |

The comparisons show the end of the slide on the left and the settled list on the right. The top row is the parent build where the labels jump. The bottom row is the revised build. [Wide comparison](wide-comparison.png) · [Narrow comparison](narrow-comparison.png)

Opus UX review scored this 9/10. Across all three revised recordings, each account label stayed at the same horizontal coordinate through Move, settle and Undo. In the parent dark and narrow recordings, it shifted 41 px at settle and moved back on Undo.

The post-rebase Tokyo Night replay uses `bb3ab402a4d3cbd434b78243d8afa2cb1a1b8abd`. It shows the same steady labels through the picker exit, reader handoff, list settle and Undo. [Strip](rebased/move-undo-strip.png) · [Replay](rebased/move-undo.mp4)

[Original wide frames](before/wide.png) · [Original narrow frames](before/narrow.png) · [Parent replays](../438/README.md)
