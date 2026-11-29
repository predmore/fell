# Reader geometry when switching renderers

Candidate `96a9ab43` on main after #464. The standard demo opens **Cabin weekend** in native view, switches to WebKit with `w`, and returns with `w`. The numbered-list and author-reset comparisons use the same demo with two synthetic body variants.

| Window | Native and WebKit | Header before and after | Keyboard round trip |
| --- | --- | --- | --- |
| Tokyo Night, 1280 × 900 | [Pair](round-1/reader-dark-pair.png) | [Comparison](round-1/header-dark-comparison.png) | [Recording](round-1/round-trip-wide.mp4) · [Frames](round-1/header-dark-head-frames.png) |
| Catppuccin Latte, 1280 × 900 | [Pair](round-1/reader-light-pair.png) | [Comparison](round-1/header-light-comparison.png) | |
| Tokyo Night, 490 × 900 | [Pair](round-1/reader-narrow-pair.png) | [Comparison](round-1/header-narrow-comparison.png) | [Recording](round-1/round-trip-narrow.mp4) · [Frames](round-1/header-narrow-head-frames.png) · [Slowed frames](round-1/header-narrow-slow-head-frames.png) |

- **#466**. The wide, light and narrow native headers match their initial pixels after returning. In the wide capture, the grouping label starts at x=882 before the first key and after the return. In the narrow capture, the full shortcut returns when the badge has finished leaving. The slowed frames show the shipping layout with only the motion clock running at one tenth speed.
- **#468**. The [author-reset comparison](round-1/paragraph-reset-light-comparison.png) starts both crops at the greeting. The reset closes the gap by 24 px per paragraph break. The WebKitGTK test compares the change in real snapshot height with the change in reserved height.
- **#465**. The [image comparison](round-1/image-dark-comparison.png) holds the map placeholder at 480 × 320. Its WebKit top edge is one raster pixel lower. The line below starts at y=806 in both renderers, up from y=812 in the earlier WebKit capture. The [recording frames](round-1/below-image-motion-frames.png) show that line and the fold during the cross-fade.
- **#467**. The list with a bare introduction and labels 98, 99 and 100 has the same item positions and wrapping in [wide](round-1/ordered-dark-comparison.png) and [narrow](round-1/ordered-narrow-comparison.png) views. The WebKitGTK test separately covers Gmail font-only introductions and checks 100 and 101 against literal glyphs at 22 px.

The comparison uses the #469 wide and light captures and a fresh narrow capture of its merged revision, `e6a630c4`. The synthetic body variants were also rebuilt at that revision. The candidate recordings use the regular binary except for the explicitly slowed frame sheet.

An independent Sol QA pass repeated the flow with reduced motion at 490 × 900. It confirmed a pixel-identical [native return](round-1/reduced-motion-returned.png), a stable scroll position below the [blocked map](round-1/reduced-motion-below-image.png), and the expected renderer after rapid successive presses with motion enabled.

## Round 2 and final verification

Round 1 scored 9 for #466, 7 for #468, 9 for #465 and 9 for #467. The author's universal margin reset shortened the WebKit card enough to expose 46 px of the previous message, and the native return kept the new y. Round 2 scored **9/10 on all four issues** after reserving scroll range for the visible last-card header. The reservation persists through clicks and scrolling.

The final captures use `6259f68d` on main after #470. The follow-up guard limits the reservation to a visible header so a deeply scrolled, much shorter renderer cannot leave an empty viewport. The wide reset recording keeps the card top at y=114 across all 160 sampled frames of `w`, Down and `w`. The native and returned headers match in wide and narrow, and Down leaves the short WebKit card in place.

| Window | Native and WebKit | Header before and after | Keyboard round trip |
| --- | --- | --- | --- |
| Tokyo Night, 1280 × 900 | [Pair](round-2/reader-dark-pair.png) | [Comparison](round-2/header-dark-comparison.png) | [Recording](round-2/round-trip-wide.mp4) |
| Catppuccin Latte, 1280 × 900 | [Pair](round-2/reader-light-pair.png) | [Comparison](round-2/header-light-comparison.png) | |
| Tokyo Night, 490 × 900 | [Pair](round-2/reader-narrow-pair.png) | [Comparison](round-2/header-narrow-comparison.png) | [Recording](round-2/round-trip-narrow.mp4) |

- Paragraph reset in [light](round-2/reset-visible-light-strip.png) and [narrow](round-2/reset-visible-narrow-strip.png). [Light motion frames](round-2/reset-visible-light-motion.png) · [Recording](round-2/reset-visible-light-switch.mp4).
- [Standalone image geometry](round-2/image-dark-comparison.png) and [author margin rhythm](round-2/paragraph-reset-light-comparison.png).
- Numbered lists and bare introduction in [wide](round-2/ordered-dark-comparison.png) and [narrow](round-2/ordered-narrow-comparison.png).
