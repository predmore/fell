# A large linked table in the native reader

QA574 is a 2,000-row table with one link per row and an inline image in the first row. Type v, move to the last row with 9999j, and return with 9999k. The mouse recording starts the drag on the first link and selects through the line below it. Tab focuses the links and y copies their destination. The resize stills retain the selected text while the view width changes.

| Layout | Baseline | Updated |
| --- | --- | --- |
| Tokyo Night, 1280 px | [Reader](before/dark/reader.png) · [Opening from search](before/dark/keyboard.mp4) | [Reader](after/dark/reader.png) · [Keyboard](after/dark/flow.mp4) · [Drag](after/dark/drag.mp4) |
| Catppuccin Latte, 1280 px | [Reader](before/light/reader.png) | [Reader](after/light/reader.png) |
| Tokyo Night, 490 px | [Reader](before/narrow/reader.png) | [Reader](after/narrow/reader.png) |
| Tokyo Night, 320 px, stacked | [Reader](before/stacked/reader.png) | [Reader](after/stacked/reader.png) · [Keyboard](after/stacked/flow.mp4) · [Drag](after/stacked/drag.mp4) |

All four settled body screenshots match the baseline byte for byte. Keyboard selection reaches Depot 1999 in [the grid](after/dark/end.png) and [stacked reader](after/stacked/end.png). The [first link](after/dark/link-first.png), [next link](after/dark/link.png), and [copy notice](after/dark/copied.png) show the regular Tab path. The test suite also covers moving focus and copying from a previously offscreen row.

In a separate [490 px recording](after/delayed-image/flow.mp4), one unsized image above the viewport takes 2.2 seconds to arrive from the private fixture server. The reading marker stays at y=144 as the row grows. The [request and anchor log](after/delayed-image/counts.txt) records zero requests before consent and one afterward. The [loaded image](after/delayed-image/image-loaded.png) is visible after scrolling back up.

The final build keeps measured geometry when the reader briefly holds a passive preview. [First visual entry and keyboard links](after/first-focus/flow.mp4) shows the first v, Shift-Tab from the first link to [offscreen Depot 1999](after/first-focus/link-offscreen.png), [copying it](after/first-focus/copied-offscreen.png), and Tab wrapping back. The final [settled resize](after/first-focus/stacked-resize.png) retains the [stacked selection](after/first-focus/stacked-before-resize.png).

[Paired CPU layout comparison](paired-focus/README.md)
