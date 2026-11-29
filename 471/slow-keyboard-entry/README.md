# Slow keyboard entry into a native table

Corrected head `506a0218`, compared with the prior PR head `421f7eba`.

From above the table, use the reader's Down action to glide across the shared start of the row. Stop with the right cell's first paragraph crossing the viewport top, or press Down again to stop in the gap after that paragraph. Press `i` and wait for the delayed map in the left cell. `entry.mp4` shows the keyboard scroll and `load.mp4` shows the subsequent image growth. Motion is slowed 8× for inspection.

The earlier PR head moved the right reading line up 167 px on the stop-on-text path. On the corrected head the line moves 0 px in every sampled load frame. The stop-in-gap path also holds at 0 px in dark, light and narrow windows. The fixtures each make one map request.

The two GPUI tests move one pixel at a time from the row's shared start and stop on right text or inside its gap. Both failed on the earlier PR head at the first growth step and pass with the correction.
