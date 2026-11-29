# Learn the reading column from the settled scroll offset

Code head `76fac20e` includes main at `23bb3386`. The reduced-motion replay compares it with `dce95113`.

With reduced motion on, rapidly press Down to cross the mirrored table and stop beside the left caption. Press `i` and wait for the delayed map. The previous head moves the right text up 167 px. The fixed head leaves the right text at the same height. It also holds on the regular keyboard and wheel paths, including light and narrow windows. Across the six fixed recordings the line moves 0 px in all 820 sampled growth frames.

GPUI tests cover reduced-motion Down keys, wheel events, direct scroll-offset writes as used by a scrollbar drag, and leaving and returning to a previously read column. Restoring the old column-clearing assignment makes the leave-and-return test move the text 22 px on the first image-growth step.
