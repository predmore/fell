# Web reader image growth

The delay fixture starts in Web view with Ada's unsized map blocked. The app pages below the banner and map before granting sender permission with `I`. A loopback server holds the response for 2.2 seconds. The app motion clock runs at one-fifth speed for these recordings.

The baseline rerender moves the visible Milestone 5 by 240 px (y=201 to y=441). In the candidate, the text stays within 1 px in every recorded frame at dark and light 1280×900 and dark 490×900. The wide reader crops match before and after the raster replacement. In the narrow view the marker is 1 px higher in the settled screenshot. Every run returns to its original position after paging up and back.

- `load-frames.png` and `load.mp4` show the hold and raster replacement.
- `status-frames.png` shows the loading notice while the banner is offscreen, followed by the idle status.
- `rendered-map.png` shows the image after paging up, with Milestones 1–3 below it in the wide reader.
- `paging-frames.png` and `paging.mp4` show `Ctrl-u` and `Ctrl-d` after loading.
- `alignment.txt` measures the visible line over all decoded frames of the recording. The two request logs verify the fetch begins only after consent.
- The dark visible run shows the inline loading and Revoke controls, the image growing in view, and the return to a blocked banner after Revoke.

Opus 5.5 rated the scoped UX **9/10**. In the follow-up build, an active raster fade keeps the layers aligned during reader navigation, and controls after a clipped raster follow its height. The app regression checks image growth above the visible line, image growth below it, and reduced motion. The isolated WebKit test verifies that the decoded raster moves the expected anchor.

The separate interrupt replay presses Ctrl-d during the slowed image crossfade. The page glide takes effect immediately and reaches Milestone 13. The recording is in `dark-offscreen-interrupt/load.mp4`.
