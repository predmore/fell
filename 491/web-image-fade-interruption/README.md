# Interrupted Web image fade

Code head `ec0eb4ac`, compared with main `94652061`.

The reader starts below the delayed map. Allow images and widen the scrollport during the Web crossfade. The wide window goes from 1280 to 1320 px and the narrow window goes from 780 to 820 px. The recorded profiles keep the 600 px Web measure. Motion is slowed 15× for inspection.

The dark baseline's reading line moves down 193 px. In the dark, light and narrow candidates the recorded line is within 1 px throughout. The deterministic tests cover both outgoing choices during a second raster handoff and rescaling the same raster.

See `resize-detail.png` for adjacent frames and `alignment.txt` for the sampled offsets.
