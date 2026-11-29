# Web selection follow-ups

The Lakeside Dispatch fixture is open in a panned Wide view on a private Sway display. The split reader is 960 × 760 and the narrow reader is 490 × 760.

| Evidence | What to look for |
| --- | --- |
| [Clip before](clip-before.png) and [Tokyo Night](dark-clip.png) | The same drag across “Harbour timetable” now selects the painted text inside the pointer-disabled ellipse. |
| [Catppuccin Latte](light-clip.png) and [490 px](narrow-clip.png) | The highlight follows the same text after a theme change and at the narrow reading width. |
| [Edge before](edge-before.png) and [edge after](dark-edge.png) | A backward drag from (660, 209) to (565, 181) leaves through the top of the card. The selection ends at the pointer's horizontal position inside the title. |
| [Recording](copy.mp4) and [frame strip](drag-frames.png) | The pointer crosses the top edge, then selects the clipped text and copies it with Ctrl-C. |
| [Copy feedback](dark-copy.png) | The status bar shows “Copied” while the selected line stays highlighted. |

The wrapped-mail probe measured 130 paragraphs followed by a footer at 440 CSS pixels wide. All paragraphs and the footer fit within the bitmap.

| Probe | Visible characters in the selection map | Paragraphs and footer |
| --- | ---: | ---: |
| Before | 18,880 / 20,820 | 118 / 131 |
| After | 20,820 / 20,820 | 131 / 131 |

The captures use the normal motion clock on a CPU-rendered VM.
