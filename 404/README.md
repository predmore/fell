# Issue 404: reader text selection and copy (PR 1, native reader, mouse)

Demo mailbox in headless Sway (fell-dev), 1440 × 900 and a 760 × 900 narrow window. The pointer is driven through `zwlr_virtual_pointer_v1`. The thread is Teo Marsh's "Re: Rota for the open day" with its quoted history opened (`q`).

| Shot | What it shows |
| --- | --- |
| `dark-before.png` | The thread before any selection (Tokyo Night). |
| `dark-drag.png`, `light-drag.png` | A drag from mid-paragraph through the signature into the quoted history (Tokyo Night, Catppuccin Latte). |
| `narrow-drag.png` | The same selection after the window narrows to 760 px (one pane). |
| `narrow-rewrap.png` | At 520 px the text rewraps ("shared sheet" moves to the next line) and the selection follows its text. |
| `dark-copied.png` | Ctrl-c: the "Copied" notice in the status bar. |
| `dark-word.png`, `dark-paragraph.png` | A double-click selects "Heron". A triple-click selects the two-line paragraph. |
| `dark-menu.png`, `light-menu.png` | Right-click over a selection: Copy (ctrl-c), in the app's popup colours. |
| `dark-menu-hover.png`, `light-menu-hover.png` | The same row under the pointer: "ctrl-c" stays at AA on the hover fill. |
| `dark-table-code.png`, `light-table-code.png` | A drag from inside a table through a nested numbered list with inline code to a link. `table-code.txt` is what Ctrl-c copied: tab-separated rows, list markers, the nested item on its own line, code without its padding. |
| `copied.txt` | What Ctrl-c put on the clipboard for the drag. `wl-paste -p` returned the same text from the primary selection. |

Selected text is recoloured to reach WCAG AA on the highlight (dimmed history and links included), blended with the highlight's fade. Each line is painted in its own colours outside the selected glyphs and in the recoloured ones inside them, so the shaping cache is untouched. At rest a line is painted in its own colours first and the recoloured line only over the selected glyphs, so italic overhangs keep their ink; while the highlight fades, the original line is clipped to the gaps instead, so the fill is never doubled and nothing turns bold mid-fade.

## Motion strips (1/10 clock)

Each build used a throwaway patch that maps motion time to one tenth of real time. Frames are `grim` captures about 100 ms apart and numbered in red. They were taken in a quiet window on the shared VM.

- `strip-*-word.png`: a double-click on "Heron". The highlight eases in (80 ms at full speed), holds, then fades out (120 ms) on a click elsewhere.
- `strip-*-menu.png`: with text selected, a right-click opens the menu. It fades in with a 3 px rise (80 ms), holds, and on a click elsewhere fades out together with the selection highlight (120 ms).
