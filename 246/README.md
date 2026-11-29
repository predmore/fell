# Reading mode polish for #246

Both release builds use a temporary 1/10-speed clock and the same synthetic quoted station table in private Sway. The baseline is `ddbfc14` and round 1 is `58c1a9d`. Each run opens the conversation, enters reading mode with `z`, lets it settle, and presses `z` again to return. The frame logs confirmed both transitions settled at every width.

| Viewport and theme | Before | Round 1 |
| --- | --- | --- |
| 760 × 900, Tokyo Night | [Normal](round1/760-before-normal.png) · [Reading](round1/760-before-reading.png) · [Entry](round1/760-before-entry.png) · [Exit](round1/760-before-exit.png) · [MP4](round1/760-before-toggle.mp4) | [Normal](round1/760-after-normal.png) · [Reading](round1/760-after-reading.png) · [Entry](round1/760-after-entry.png) · [Exit](round1/760-after-exit.png) · [MP4](round1/760-after-toggle.mp4) |
| 1000 × 900, Tokyo Night | [Normal](round1/1000-before-normal.png) · [Reading](round1/1000-before-reading.png) · [Entry](round1/1000-before-entry.png) · [Exit](round1/1000-before-exit.png) · [MP4](round1/1000-before-toggle.mp4) | [Normal](round1/1000-after-normal.png) · [Reading](round1/1000-after-reading.png) · [Entry](round1/1000-after-entry.png) · [Exit](round1/1000-after-exit.png) · [MP4](round1/1000-after-toggle.mp4) |
| 1440 × 900, Catppuccin Latte | [Normal](round1/1440-before-normal.png) · [Reading](round1/1440-before-reading.png) · [Entry](round1/1440-before-entry.png) · [Exit](round1/1440-before-exit.png) · [MP4](round1/1440-before-toggle.mp4) | [Normal](round1/1440-after-normal.png) · [Reading](round1/1440-after-reading.png) · [Entry](round1/1440-after-entry.png) · [Exit](round1/1440-after-exit.png) · [MP4](round1/1440-after-toggle.mp4) |

The 1000 px table changes between stacked rows and a grid. The outgoing layout keeps its full slot as it fades and the incoming layout appears once it fits. The message card keeps the recipients row independent of the changing layouts. Opus scored round 1 **7/10**. Round 1 used a three-pixel rule on the table's left edge. The settled table fit both pane sizes, but the handoff briefly hid the text and let the card edges show through the fading grid.

[Fixture](quoted-station-table.html) · [Fixture setup](patch-quoted-table.py) · [Temporary clock patch](slow-clock.py)

## Round 2

Opus scored round 2 **8/10**. It confirmed the handoff and table backing and flagged the gap below the table at 1000 px and the narrow card edge reversing direction on exit.

The handoff starts the incoming layout at 40% opacity and keeps a backing under the fading grid. The list starts returning while the reading layout fades, within the space available alongside the table. The final rule is two pixels.

| Viewport and theme | Settled | Slowed transition |
| --- | --- | --- |
| 760 × 900, Tokyo Night | [Normal](round2/760-normal.png) · [Reading](round2/760-reading.png) | [Entry](round2/760-entry.png) · [Exit](round2/760-exit.png) · [MP4](round2/760-toggle.mp4) |
| 1000 × 900, Tokyo Night | [Normal](round2/1000-normal.png) · [Reading](round2/1000-reading.png) | [Entry](round2/1000-entry.png) · [Exit](round2/1000-exit.png) · [MP4](round2/1000-toggle.mp4) |
| 1440 × 900, Catppuccin Latte | [Normal](round2/1440-normal.png) · [Reading](round2/1440-reading.png) | [Entry](round2/1440-entry.png) · [Exit](round2/1440-exit.png) · [MP4](round2/1440-toggle.mp4) |

Round 2 was recorded from `20e617c`. The same patch rebased without changes onto `9aa3b73`. All three recordings use the same quoted station table and layout settings as round 1.

## Round 3

Opus scored round 3 **8/10**. The 1000 px gap and the 760 px edge reversal were gone. The 1440 px card still changed speed at the handoff, and the smaller grid briefly kept the larger grid’s height.

Recorded from `1d67ceb`. The card grows and shrinks with the stacked table under a fading lower edge. The grid keeps its own height. In the 760 px recording the card's right edge moves from 688 to 736 px on exit without reversing direction.

| Viewport and theme | Settled | Slowed transition |
| --- | --- | --- |
| 760 × 900, Tokyo Night | [Normal](round3/760-normal.png) · [Reading](round3/760-reading.png) | [Entry](round3/760-entry.png) · [Exit](round3/760-exit.png) · [MP4](round3/760-toggle.mp4) |
| 1000 × 900, Tokyo Night | [Normal](round3/1000-normal.png) · [Reading](round3/1000-reading.png) | [Entry](round3/1000-entry.png) · [Exit](round3/1000-exit.png) · [MP4](round3/1000-toggle.mp4) |
| 1440 × 900, Catppuccin Latte | [Normal](round3/1440-normal.png) · [Reading](round3/1440-reading.png) | [Entry](round3/1440-entry.png) · [Exit](round3/1440-exit.png) · [MP4](round3/1440-toggle.mp4) |

## Round 4

Opus scored round 4 **8/10**. The card no longer changes speed at the handoff and the cavity is gone. The grid itself still jumped between its two widths at 1440 px.

Recorded from `ded4092`. Both card edges move on a single curve. The short table takes its own height at the handoff, including when both layouts are grids. Tables that overhang the moving card keep their measure and stay inside the pane.

| Viewport and theme | Settled | Slowed transition |
| --- | --- | --- |
| 760 × 900, Tokyo Night | [Normal](round4/760-normal.png) · [Reading](round4/760-reading.png) | [Entry](round4/760-entry.png) · [Exit](round4/760-exit.png) · [MP4](round4/760-toggle.mp4) |
| 1000 × 900, Tokyo Night | [Normal](round4/1000-normal.png) · [Reading](round4/1000-reading.png) | [Entry](round4/1000-entry.png) · [Exit](round4/1000-exit.png) · [MP4](round4/1000-toggle.mp4) |
| 1440 × 900, Catppuccin Latte | [Normal](round4/1440-normal.png) · [Reading](round4/1440-reading.png) | [Entry](round4/1440-entry.png) · [Exit](round4/1440-exit.png) · [MP4](round4/1440-toggle.mp4) |

## Round 5

Recorded from `78a3bd2`. A table that fits as a grid at both widths stays visible while its width changes. Stacked-to-grid transitions use the feathered table edge from the earlier rounds.

| Viewport and theme | Settled | Slowed transition |
| --- | --- | --- |
| 760 × 900, Tokyo Night | [Normal](round5/760-normal.png) · [Reading](round5/760-reading.png) | [Entry](round5/760-entry.png) · [Exit](round5/760-exit.png) · [MP4](round5/760-toggle.mp4) |
| 1000 × 900, Tokyo Night | [Normal](round5/1000-normal.png) · [Reading](round5/1000-reading.png) | [Entry](round5/1000-entry.png) · [Exit](round5/1000-exit.png) · [MP4](round5/1000-toggle.mp4) |
| 1440 × 900, Catppuccin Latte | [Normal](round5/1440-normal.png) · [Reading](round5/1440-reading.png) | [Entry](round5/1440-entry.png) · [Exit](round5/1440-exit.png) · [MP4](round5/1440-toggle.mp4) |

Round 5 scored **8/10**. The table resized continuously at 1440 px. One frame at the end of the 1000 px exit omitted the table.

## Round 6

Recorded from `0c81d884`. The active table begins painting directly once its layout reaches its natural height. Opus scored **9/10** and found no blocking issue. The 1000 px table stayed visible throughout the exit in both the 125-frame recording and the 116-frame repeat.

| Viewport and theme | Settled | Slowed transition |
| --- | --- | --- |
| 760 × 900, Tokyo Night | [Normal](round6/760-normal.png) · [Reading](round6/760-reading.png) | [Entry](round6/760-entry.png) · [Exit](round6/760-exit.png) · [MP4](round6/760-toggle.mp4) |
| 1000 × 900, Tokyo Night | [Normal](round6/1000-normal.png) · [Reading](round6/1000-reading.png) | [Entry](round6/1000-entry.png) · [Exit](round6/1000-exit.png) · [MP4](round6/1000-toggle.mp4) · [Repeat](round6/1000-repeat.mp4) |
| 1440 × 900, Catppuccin Latte | [Normal](round6/1440-normal.png) · [Reading](round6/1440-reading.png) | [Entry](round6/1440-entry.png) · [Exit](round6/1440-exit.png) · [MP4](round6/1440-toggle.mp4) |

## Reconciled with main

Recorded from `6eaf15e7`, whose product code matches `6ac1649f`. Main caps both cards at the font-scaled 40 em measure. At 760 px the card translates at a constant width and the grid stays fixed. Opus scored the reconciled captures **9/10**. The table stays visible through the 120-frame 1000 px recording, the grid resizes continuously at 1440 px, and the recipients remain steady in both themes. The 760 px normal still was retaken after the conversation finished opening.

| Viewport and theme | Settled | Slowed transition |
| --- | --- | --- |
| 760 × 900, Tokyo Night | [Normal](reconciled/760-normal.png) · [Reading](reconciled/760-reading.png) | [Entry](reconciled/760-entry.png) · [Exit](reconciled/760-exit.png) · [MP4](reconciled/760-toggle.mp4) |
| 1000 × 900, Tokyo Night | [Normal](reconciled/1000-normal.png) · [Reading](reconciled/1000-reading.png) | [Entry](reconciled/1000-entry.png) · [Exit](reconciled/1000-exit.png) · [MP4](reconciled/1000-toggle.mp4) |
| 1440 × 900, Catppuccin Latte | [Normal](reconciled/1440-normal.png) · [Reading](reconciled/1440-reading.png) | [Entry](reconciled/1440-entry.png) · [Exit](reconciled/1440-exit.png) · [MP4](reconciled/1440-toggle.mp4) |

Run `python3 reconciled/check-table-frames.py reconciled/1000-toggle.mp4` here to scan for an isolated loss of table ink.
