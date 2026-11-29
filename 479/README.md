# #479: reader selection polish

Demo mailbox in headless Sway, 1440 × 900 unless noted. Keys were sent with `fell-dev keys` and the mouse with a virtual pointer. Stacked on #477 (PR #492) and #476 (PR #482).

- `dark-ibeam-gap.png`: the pointer midway between "Hi Ines," and "Thanks for…" is an I-beam. Before, it was an arrow in the gaps between paragraphs. Each text element's I-beam now reaches 14 px into the space around it. Code blocks show the I-beam too.
- `narrow-520-ibeam-gap.png`: the same at 520 px.
- `dark-right-click-word.png`, `light-right-click-word.png`: a right-click on "shift" with nothing selected selects the word and opens the menu. Before, it did nothing. Over a space or past a line's end, it still does nothing.
- `which-key.png`: `Space c` now lists `a Copy sender's address`.
- `dark-copied-address.png`: after `Space c a`, the status says "Copied teo@harbour.example.org". [`copied-address.txt`](copied-address.txt) is what `wl-paste` returned.
- `palette.png`: ": select" lists "Select text v · space c v", "Copy selection", "Toggle select", and the list's range action renamed from "Visual select" to "Select a range of conversations".
- `help.png`, `light-help.png`, `narrow-520-help.png`: help's Reading section has a new row, "In visual mode · hjkl w b e 0 $ {} G · o V y", under "Select text".
- `dark-visual-start.png` → `dark-visual-ctrl-d.png` → `dark-visual-G.png` → `dark-visual-gg.png`: at 1440 × 520 with the quoted text open:
  - `v` starts visual mode;
  - `Ctrl-d` moves the head half a page and the reader follows;
  - `G` goes to the message's last character;
  - `gg` goes back to its first.

Also in this PR, covered by unit tests rather than shots:
- `j`/`k` keep to a table cell's column beside a taller cell.
- `v` on a message scrolled out of view starts on the nearest line on screen, and a `v` that waited for its text glides it into view.
- A Shift-click before a visual anchor keeps the anchor's character.
- The head mark after a soft hyphen sits on its glyph.
