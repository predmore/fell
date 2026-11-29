# #479: reader selection polish

Demo mailbox in headless Sway, 1440 × 900 unless noted. Keys were sent with `fell-dev keys` and the mouse with a virtual pointer. Stacked on #477 (PR #492) and #476 (PR #482).

- `dark-ibeam-gap.png`: the pointer midway between "Hi Ines," and "Thanks for…" is an I-beam. Before, it was an arrow in the gaps between paragraphs. Each text element's I-beam now reaches 14 px into the space around it. Code blocks show the I-beam too.
- `dark-drag-from-gap.png`: a drag that starts in that gap, where the pointer is an I-beam, starts at the edge it moves toward: dragging down, at the start of the next paragraph, so none of the gap's blank lines are copied. A click or double-click in the gap selects nothing. [`drag-from-gap.txt`](drag-from-gap.txt) is what `Ctrl-c` copied. Space beside an image or a control still starts nothing.
- `narrow-520-ibeam-gap.png`: the same at 520 px, with the virtual pointer set up for that width. In round 1 the pointer was mapped for 1440 px and landed elsewhere.
- `dark-right-click-word.png`, `light-right-click-word.png`: a right-click on "shift" with nothing selected selects the word and opens the menu. Before, it did nothing. Over a space or past a line's end, it still does nothing.
- `which-key.png`: `Space c` now lists `a Copy sender's address`.
- `dark-copied-address.png`: after `Space c a`, the status says "Copied teo@harbour.example.org". [`copied-address.txt`](copied-address.txt) is what `wl-paste` returned.
- `palette.png`: ": select" lists "Select text v · space c v", "Copy selection", "Toggle select", and the list's range action renamed from "Visual select" to "Select a range of conversations".
- `help.png`, `light-help.png`, `narrow-520-help.png`: help's Reading section has a new row, "In visual mode · hjkl w b e 0 $ {} gg G  o V y", under "Select text". It is dimmed and indented as part of that action.
- At 1440 × 520 with the quoted text open:
  - `dark-visual-start.png`: `v`.
  - `dark-visual-ctrl-d.png`, `dark-visual-ctrl-d-2.png`: `Ctrl-d` twice. The head moves half a page on screen and the reader scrolls as far, so the head keeps its row, as `Ctrl-d` pages in normal mode.
  - `dark-visual-ctrl-u.png`: `Ctrl-u` moves it back.
  - `dark-visual-g-pending.png`: the first `g` of `gg` shows at the right of the status bar.
  - `dark-visual-gg.png`, `dark-visual-G.png`: `gg` goes to the message's first character, and `G` to its last.
