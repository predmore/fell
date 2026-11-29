# Cold newsletter opening for #385

The app starts at 490 × 900 in Tokyo Night. The previous selection is the “Row height for the inbox” demo message. After that preview settles, `j` selects the 143 KB synthetic Dispatch newsletter and Enter opens it. Escape and a second Enter reopen the same message from cache.

The baseline’s first recorded reader frame shows the previous subject. The first revision’s first recorded reader frame already shows “The week the river slowed” and the stored list snippet. The final revision reserves the card while it waits for the full message. The stored text appears in the message body where it will remain while the web page formats. The deterministic test also delivers a ready store reply before the first render and verifies that the first frame can draw the selected title before accepting the body layout.

[Baseline frames](baseline/open-frames.png) · [Baseline frame timestamps](baseline/open-frames.csv) · [Baseline recording](baseline/opens.mp4)

[Fixed frames](fixed/open-frames.png) · [Fixed frame timestamps](fixed/open-frames.csv) · [Fixed recording](fixed/opens.mp4)

## Paired software VM measurement

Both captures used the same isolated display, normal animation clock, local demo database, and OrbStack quiet window. The VM renders in software. The two binaries are debug builds. The baseline includes staged WebKit continuation from #367. The subsequent main-only change before the candidate build updates draft publication tracking.

[CPU comparison](comparison.md) · [Baseline frame log](baseline/frames.jsonl) · [Baseline presentation trace](baseline/trace.jsonl) · [Fixed frame log](fixed/frames.jsonl) · [Fixed presentation trace](fixed/trace.jsonl)

The first revision’s cold key frame reduced UI-thread CPU by roughly 72%. The WebKit snapshot still installed about 0.77 s after Enter in the software VM. The GPU timing and presentation budgets remain open under #83.

## First UX round

Opus 5.5 scored the first revision **7/10**. The frame showed the correct subject, but the temporary text moved down into the card when the message loaded.

[First revision, narrow](round1/motion-narrow/open-frames.png) · [First revision, wide](round1/motion-dark/open-frames.png)

## Reserved-card motion

The wide captures are 1280 × 900 and the narrow capture is 490 × 900. Animation elapsed time runs at 1/10 speed. The wide frame strips crop to the reader.

| Theme and width | Key and first reader frames | Card and body arrival | Settled view | Recording |
| --- | --- | --- | --- | --- |
| Tokyo Night, wide | [First frames](motion-dark/open-frames.png) | [Body frames](motion-dark/body-frames.png) | [Still](motion-dark/settled.png) | [MP4](motion-dark/open.mp4) |
| Catppuccin Latte, wide | [First frames](motion-light/open-frames.png) | [Body frames](motion-light/body-frames.png) | [Still](motion-light/settled.png) | [MP4](motion-light/open.mp4) |
| Tokyo Night, narrow | [First frames](motion-narrow/open-frames.png) | [Body frames](motion-narrow/body-frames.png) | [Still](motion-narrow/settled.png) | [MP4](motion-narrow/open.mp4) |

Opus 5.5 scored the reserved-card revision **9/10**. The selected title appears on the first reader frame at all three sizes. The stored text first appears in its final body slot. The reserved card’s lower border briefly crosses the image banner during the fade. The settled narrow newsletter still clips under #370.
