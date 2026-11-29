# #476: keyboard visual mode in the reader

Demo mailbox ("Re: Rota for the open day") in headless Sway, 1440 × 900 unless noted. Keys were sent with `fell-dev keys` and the mouse with a virtual pointer. Strips are 0.1 s frames under a 1/10 motion clock (a throwaway patch, not committed). Each frame takes longer than 0.1 s in practice, because grim needs time per frame.

Round 2, at head 957c72b0. A 2 px accent bar marks the head, the end that moves.

- `dark-before.png`: the reader, quoted text open.
- `dark-v.png`: `v` selects "H", with the bar after it. The status reads `visual`.
- `dark-head.png`: then `w w`. The head is on ",", with the bar after it.
- `dark-o.png`: then `o`. The head is back on "H", with the bar before it.
- `dark-motions.png`: `v j w w e`.
- `dark-count.png`: then `$ 3`. The count "3" shows at the right of the status bar.
- `dark-3j.png`: then `j`. After `$`, `j` keeps to line ends ("…link him|").
- `dark-lines.png`: then `V`. The status reads `visual line`.
- `dark-yanked.png`: then `y`. "Copied" shows and the status returns to normal. [`yanked.txt`](yanked.txt) is what `wl-paste` returned.
- `glide-before.png`, `glide-after.png`: at 1440 × 520, `v` then `12j`. The reader glides so the head ("wrote:") stays in view, 48 px from the edge.
- `dark-drag-in-visual.png`: a mouse drag in visual mode replaces the selection and stays in visual mode, with the bar at the drag's end.
- `dark-drag-then-l.png`: then `l`. The head moves on to the next paragraph's "O".
- `dark-no-text.png`: `v` on a web-view message says "No text to select in this message".
- `light-char.png`, `light-lines.png`: Catppuccin Latte, `v j w w e` and then `$ 3j V`.
- `narrow-760-*.png`, `narrow-520-*.png`: narrow windows.
- `palette.png`: `:` and "select" list "Select text v" and "Copy selection ctrl-c".
- `which-key.png`: `Space c` lists `v Select text` and `y Copy selection`.
- `help.png`: `?`, scrolled to Reading. It ends "Select text v · space c v".
- `strip-{dark,light}-v-in.png`: the highlight and bar fading in on `v`.
- `strip-{dark,light}-y-out.png`: the fade-out on `y` (round 1 build; the fade is unchanged).
