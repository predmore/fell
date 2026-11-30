# Compose viewport evidence

The private Wayland session uses the demo mailbox and synthetic drafts. The 900 px display gives compose a 450 px tile. The 700 px display yields a narrower tile.

- `caret-before.png` and `caret-after-same-draft.png` show the same draft after G. The baseline leaves the caret below the visible body.
- `keyboard-verified.mp4` shows two Enter edits at the end of a 5,000-source-line draft, then gg, counted j, and G. `keyboard-verified-frames.png` shows the sequence.
- `wheel.mp4` starts at the end of the same draft. Wheel-up reveals previously unseen rows around Line 2400. The click unfolds its markers and puts the caret on the word clicked. The three wheel stills and contact sheet record the stages.
- The Markdown fixture compares styled paragraphs, quotes, ordered lists, fenced code and an inline image before and after. The HTML preview shows the same joined prose. The paragraph click recording maps a click on the joined line to the correct source line.
- The link and wrapped row pairs show placement after a folded destination and on a continuation row. `middle-paste.png` shows a primary-selection paste into a separate line.
- `quote-slow.mp4` shows the quote opening and closing and the caret remaining visible. `held-j.mp4` shows repeated movement across the bottom of the viewport. These were recorded with a tenfold slower motion clock before the final wheel-anchor fix.
- `caret-light.png` uses Catppuccin Latte. The dark captures use Tokyo Night.

## Long draft CPU comparison

Both builds use the debug profile and the same 5,000-source-line draft. A key replay types 24 characters on the first source line with reduced motion. The baseline records 23 key frames and the update records 24. The frame log's `cpu_ms` column measures UI-thread CPU time during frame construction and painting.

| UI-thread frame CPU time | Baseline | Updated |
| --- | ---: | ---: |
| Median | 558.98 ms | 6.94 ms |
| 95th percentile | 710.68 ms | 14.43 ms |

The baseline binary is 265ece2d. The update is a86c52f5. Later changes adjust scroll estimates and preserve joined Markdown paragraphs. The replay edits a one-source-line paragraph. OrbStack uses software rendering, so this comparison measures relative CPU cost. Real GPU validation of the 8 ms input-to-frame budget is tracked in #611.
