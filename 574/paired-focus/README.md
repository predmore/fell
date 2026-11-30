# Relative layout work in the paired run

Both debug builds opened QA574 to its visible preview at 1280 × 900 in Tokyo Night. The run sent the first v, then three spaced j moves while visual selection stayed active. The clone used software graphics and the shared build queue was idle during the pair.

| Work measured by FELL_FRAME_LOG | Baseline 0cec5cd7 | Cache 893e4b33 | Relative change |
| --- | ---: | ---: | ---: |
| CPU layout on the first v | 369.783 ms | 0.943 ms | about 392× less |
| Median peak CPU work during each warmed j sample | 606.257 ms | 60.762 ms | about 10× less |
| Median layout work on those same sampled frames | 384.368 ms | 2.140 ms | about 180× less |

For each j sample, the recorded line range spans the input and its visible update. The table uses the frame with the largest CPU reading in that range. Logs, sample ranges and screenshots are in [before](before/) and [after](after/). The supported GPU hardware budget has a separate check in #623.
