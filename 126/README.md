# Issue 126 frame times

The release demo ran on a hosted Ubuntu runner with a software-rendered Weston session. Before and after captures use the same selected conversation and stock Omarchy colors.

| Layout | Before | Readout enabled | Readout dismissed by click |
| --- | --- | --- | --- |
| Tokyo Night, 1440 × 900 | [Before](dark-before.png) | [Keyboard](dark-after.png) | [Dismissed](dark-closed.png) |
| Catppuccin Latte, 1440 × 900 | [Before](light-before.png) | [Command palette](light-after.png) | [Dismissed](light-closed.png) |
| Tokyo Night, 760 × 900 | [Before](narrow-before.png) | [Right-click](narrow-after.png) | [Dismissed](narrow-closed.png) |

The [keyboard recording](keys.mp4) shows `Space ? p` to open the readout, `j` and `k` to update the values, then `Space ? p` to close it. The [status bar contact sheet](keys-status-frames.png) follows the recording in row-major order. The [arrival](readout-arrival-frames.png) and [exit](readout-exit-frames.png) strips show consecutive captured frames.

In each layout, the dismissed screenshot is pixel-identical to the before screenshot. The figures show render-through-CPU-paint samples from the demo.

The first round's enabled screenshots are available for [Tokyo Night](round-1/dark-after.png), [Catppuccin Latte](round-1/light-after.png), and [narrow Tokyo Night](round-1/narrow-after.png). The second round adds a dot between the two metrics.
