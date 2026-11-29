# Cold Web opens use the saved permission

The candidate at `284f7971` includes the readable cold-open fallback from #520. Both cold clips start with a saved Web preference and image permission at 490×900. They use Tokyo Night and Catppuccin Latte with the 5× motion fixture and a delayed remote map.

In the prior main run, the narrow body had “Image blocked · Map of the lake path” under “Allowed for this sender.” See `baseline-blocked-caption.png` and the [full baseline clip](https://github.com/predmore/fell/tree/40338f3f2517af57fd4fd839cc232804511d217d/111/final-acceptance/recheck/cold-narrow). With the change, the stored message appears with “Loading remote images…” and Revoke. The permitted raster arrives with the map and the correct settled banner. Each narrow fixture sees one map request.

`web-allow-narrow/i-web-narrow.mp4` explicitly allows images from an already-painted blocked Web card at 490 px. The Web tag, body and blocked caption remain in place when the prompt changes to Loading. The fixture logs zero map requests before consent and one after. The earlier `motion/i-slow.mp4` instead exercises native image loading. Tests cover a fresh open and an already-painted blocked raster, and check that both show the permitted raster on completion.
