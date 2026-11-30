# Keep the visible paragraph while blocking Web images

Open Cabin weekend, allow its map, enter Web view and scroll down three pages. Wait for the glide to finish, then press Space t B. Recordings use an uncommitted one-tenth-speed motion clock in an isolated profile. Each row of a strip reads left to right.

| Layout | Baseline | Updated |
| --- | --- | --- |
| Tokyo Night | [Video](before/dark/flow.mp4) | [Video](after/dark/flow.mp4) · [Detail](after/dark/detail.png) |
| Catppuccin Latte | [Video](before/light/flow.mp4) | [Video](after/light/flow.mp4) · [Detail](after/light/detail.png) |
| 490 px | [Start](before/narrow/deep-before.png) · [End](before/narrow/deep-after.png) · [Video](before/narrow/flow.mp4) | [Start](after/narrow/deep-before.png) · [End](after/narrow/deep-after.png) · [Video](after/narrow/flow.mp4) |
| Sized image, 490 px | | [Video](after/sized/flow.mp4) · [Detail](after/sized/detail.png) |
| Cached blocked page, 490 px | | [Video](after/cached/flow.mp4) · [Blocked image after scrolling up](after/cached/blocked-detail.png) |
| Reduced motion, 490 px | | [Video](after/reduced/flow.mp4) · [Detail](after/reduced/detail.png) |
| Image on screen, Tokyo Night | | [Sequence](after/top-dark/sequence.png) · [Video](after/top-dark/flow.mp4) |
| Image on screen, 490 px | | [Sequence](after/top-narrow/sequence.png) · [Video](after/top-narrow/flow.mp4) |

The narrow baseline moves from Waypoint 023 to 027. All six updated deep runs end on the starting paragraph and at the same position. Their settled before/after stills match byte for byte. The sized run has no vertical tick near the end of the fade. Zero requests were recorded before consent, and one total after the first grant and subsequent revoke. The optional cached detail shows the banner and image tile after blocking.

Independent Opus 5.5 UX scored 8, 8, and 9 out of 10. #617 tracks gaps, unmatched text and resize during the handoff.
