# Tall newsletter snapshots

The narrow comparison uses the 400-row Lakeside Dispatch demo from issue #370. On the baseline the right side of the WebKit paper is cropped. The candidate shows the same message in Simple view on first and cached open, with the full headline, text, and links. The two settled candidate screenshots are pixel-identical.

The desktop comparisons use the same Dispatch fixture with an 18 px UI font. Its font-scaled reader card accommodates the authored newsletter width. The screenshots were taken in Tokyo Night at 1200 px and Catppuccin Latte at 1440 px. The candidate desktop stills show settled WebKit after a retry in the shared VM.

The keyboard recording uses a shorter Dispatch variant with a fixed-width archive section above the WebKit height limit. The recording starts in Simple view with the Wide view action. The `w` key opens the full-width raster, and `Tab` moves focus to links. The last still shows the focus ring on “Read the full story” and its destination in the status line.

The captures use seeded demo data in isolated Sway. The baseline is `63e3af7d` and the candidate is `e4ac34ab`. The later cache and sender-preference fixes are covered by reader tests. The keyboard clip uses a slowed animation clock on the CPU-rendered VM.

## Native-image reconciliation

The follow-up 490 px capture uses revision `8d78cc12`, which includes native remote images. The first and cached opens still match. The compact Simple view notice now leaves room for Load images. Pressing `i` changes the notice and image placeholders to their native loading state, while the newsletter text and links remain readable. The offline fixture then shows unavailable images and offers Retry.
