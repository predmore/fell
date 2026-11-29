# Headless Sway presentation feedback

Fell db9f7eed4875 ran in a private Sway 1.11 headless session on an arm64 OrbStack VM. The compositor used wlroots 0.19.2 and Pixman. Mesa 26.0.8 used four Lavapipe raster threads and FIFO presentation at 640 × 480. These are software-rendered protocol diagnostics captured while other VM jobs were active.

In the 45-key run, all 100 feedback requests completed. Each request's next commit on the inbox surface came from Mesa and attached a buffer. Sway reported 52 discarded requests on 52 distinct buffer commits and 48 presented requests on 44 distinct buffer commits. The trace recorded a presented scene for all 45 keys.

The separate one-key run followed one `j` key from paint to a visible selection change:

1. Fell requested feedback #53 and #51 for `wl_surface#20`.
2. Mesa attached `wl_buffer#63` and committed it. GPUI then sent its frame-completion commit.
3. Sway reported the same `CLOCK_MONOTONIC` timestamp, 1131100.043205553 s, for both feedback objects. Fell recorded one presentation for the key.
4. A screenshot request that started 31.477 ms before the compositor timestamp and completed 42.692 ms after it showed Northpine Outfitters selected. The next request started 42.937 ms after the timestamp and showed Offsite plan for March selected.

[Wayland ordering](wayland-order.txt) · [Fell trace](single-key-trace.jsonl) · [Screenshot request timestamps](screenshot-times.jsonl)

| Before presentation | After presentation |
| --- | --- |
| ![Northpine Outfitters selected](before-presentation.png) | ![Offsite plan for March selected](after-presentation.png) |

The full 100,000-message workload and multi-second feedback tail are in the [hosted calibration](https://github.com/predmore/fell/actions/runs/46204004109/job/141162366601).
