# #579: blockwise visual mode (`Ctrl-v`) in the reader

The demo mailbox runs in headless Sway. "October readings" is the demo's data-table message. The narrow shot uses the temporary "Harbour map" demo message, added for these captures and not committed. Keys are sent with `fell-dev keys`.

| File | What it shows |
| --- | --- |
| [first-column.png](first-column.png) | Tokyo Night, 1440 px. `Ctrl-v`, then `jj`: the block runs from the first line's first letter to the head on "U" of "Upper Meadow". Every screen line between takes the glyphs in that x-range ("He", "wa", "S", "U"). The status reads `visual block`. |
| [dark-table.png](dark-table.png) | A block from "1,240" down to "61.3": the Elevation and Rain columns of every row, with the head on "3". The block is a pixel rectangle, so "142.0" is cut at the rectangle's right edge ("142."). `y` copies one line per row, with the cells of a row joined by tabs. The unit tests check that; the VM has no clipboard tool to read it back here. |
| [light-table-dollar.png](light-table-dollar.png) | Catppuccin Latte: the same block after `$`. Each row runs to its line's end, including the wrapped Notes lines, as Vim's `$` does in a block. |
| [narrow-prose.png](narrow-prose.png) | 520 px, prose. `Ctrl-v` from the list waits for the reader (#576). Then `0`, `o` and `ee` on "Bring a torch, and a", and `k`: the same x-range on both screen lines. |
| [slow-block.mp4](slow-block.mp4) · [sheet, one tile a second](slow-block-sheet.png) | Slowed tenfold, in the table. `Ctrl-v` fades the block in (6–9 s). `jjj` and `w`/`e` grow it, each row's highlight arriving with the head. `y` (about 24 s) copies, and the highlight fades out, as the other visual modes do. |
