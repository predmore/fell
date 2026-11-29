# Learn the native table column after scrolling settles

Code head `dce95113` includes main at `23bb3386`. The mirrored replay compares it to `506a0218`.

The mirrored table puts an introduction above the map in the left cell and a caption below it. The keyboard glide passes through a brief gap on the right before stopping on right text beside the caption. The earlier head records the left column during that glide and moves the right text up 167 px when the map grows. The fixed head learns a column only once the glide or wheel movement has settled. The right text stays at its original height.

The original table was replayed by keyboard with the viewport stopping on right text and in its inner gap, and by wheel with a pause on right text before entering the gap. The gap replay also runs in Catppuccin Latte at 1280 px and Tokyo Night at 780 px.

Each fixed replay holds the line at 0 px of movement in every recorded image-growth frame, 820 frames across six runs. The mirrored GPUI test failed at the first growth step before the correction and passes with it.
