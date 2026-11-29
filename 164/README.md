# Issue 164 inbox evidence

The release builds use the same demo corpus and headless Sway session. The settled captures show the same inbox before and after in Tokyo Night, Catppuccin Latte and a 490 px window. The keyboard recordings open a conversation, return with Esc, and switch to Sent and back.

| View | Baseline | Fitted-line cache |
| --- | --- | --- |
| Tokyo Night | [Screenshot](dark-before.png) | [Screenshot](dark-after.png) |
| Catppuccin Latte | [Screenshot](light-before.png) | [Screenshot](light-after.png) |
| 490 px Tokyo Night | [Screenshot](narrow-before.png) | [Screenshot](narrow-after.png) |
| Keyboard flow | [MP4](keys-before.mp4) · [Frames](keys-before.png) | [MP4](keys-after.mp4) · [Frames](keys-after.png) |

The updated build also resizes from 490 to 760 px, switches to Catppuccin Latte and returns to 490 px. The snippets refit throughout and the palette updates in place. [Resize and theme MP4](resize-theme.mp4) · [Frames](resize-theme.png)

## Release frame CPU

Two batches alternated baseline `171b869` and the same base with the fitted-line patch `f735bfb`. Each batch started three fresh demo mailboxes per build with 45 additional fixture threads. `FELL_FRAME_LOG` supplied UI-thread CPU for the first frame tagged Escape and the first frame after folder rows arrived. The second batch measured the peak frame for each resize and repeated already-used widths in one-pane mode.

Across both batches the first Escape frame had a median paired ratio of **0.885×** and a ratio of pooled medians of **0.980×**. Warm Escape was **0.995×** across 36 samples per build. The first frame with Inbox rows was **0.876×** across both batches. The initial batch's one-minute VM load average went from 7.12 to 3.79. The second batch went from 3.49 to 1.69.

The second batch below includes the peak resize measurements. The results for cold paths vary. The first return from Sent to Inbox took more CPU in both batches (1.188× and 1.264×). Repeated returns to Inbox used 0.983× and 0.906×. The first Inbox return measures the whole frame, including the folder transition.

| Frame | After ÷ before | Samples per build |
| --- | ---: | ---: |
| first rows | 0.842× | 3 |
| first escape | 0.994× | 3 |
| warm escape | 1.080× | 18 |
| new narrow width | 1.191× | 3 |
| known narrow width | 0.957× | 15 |
| open split | 0.506× | 3 |
| close split | 0.536× | 3 |
| first gs | 0.801× | 3 |
| first gi | 1.264× | 3 |
| warm gs | 1.062× | 6 |
| warm gi | 0.906× | 6 |

Run the same experiment in a private Wayland session with `python3 paired.py BEFORE_FELL AFTER_FELL OUTPUT 3`. Use `python3 compare.py OUTPUT/before/statistics.json OUTPUT/after/statistics.json` for ratios.
