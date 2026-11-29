# #476: keyboard visual mode in the reader

Demo mailbox ("Re: Rota for the open day") in headless Sway, 1440 × 900 unless noted. Keys were sent with `fell-dev keys`. Strips are 0.1 s frames under a 1/10 motion clock (a throwaway patch, not committed).

- `dark-before.png`: the reader before `v`.
- `dark-v-from-list.png`: `v` pressed in the list opens the reader and starts visual mode on "H". The status reads `visual`.
- `dark-v.png`: `v` in the reader.
- `dark-motions.png`: then `j w w e`.
- `dark-3j.png`: then `$ 3j`.
- `dark-lines.png`: then `V` (whole lines).
- `dark-yanked.png`: then `y`. "Copied" shows, visual mode ends and the highlight fades. [`yanked.txt`](yanked.txt) is what `wl-paste` returned.
- `light-char.png`, `light-lines.png`: Catppuccin Latte.
- `narrow-760-*.png`, `narrow-520-*.png`: narrow windows.
- `palette.png`: `:` and "select" list "Select text v" and "Copy selection ctrl-c".
- `which-key.png`: `Space c` lists `v Select text` and `y Copy selection`.
- `help.png`: the `?` key list.
- `strip-{dark,light}-v-in.png`: the 80 ms fade-in on `v`.
- `strip-{dark,light}-y-out.png`: the 120 ms fade-out on `y`.
