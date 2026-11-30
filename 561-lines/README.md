# #561 part 1: Vim lines in reader visual mode

The demo mailbox runs in headless Sway at 1440 × 900, 700 × 900 and 520 × 900. Keys are sent with `fell-dev keys`. The recording uses a throwaway clock patch that runs motion at one tenth speed (`FELL_SLOW_CLOCK=1`).

| File | What it shows |
| --- | --- |
| [dark-v-jjww.png](dark-v-jjww.png) | Tokyo Night, `v j j w w`: `j` moves by source line from "Tessa," to the list item, and the head bar sits on "good". |
| [dark-V-j.png](dark-V-j.png) | Then `V j`: whole source lines through "Maya has the key", status `visual line`. |
| [light-V-jj.png](light-V-jj.png) · [light-count-prefix.png](light-count-prefix.png) | Catppuccin Latte, `v j j V j j`, then `3g`: the count and the waiting `g` show at the right of the status bar. |
| [narrow-V.png](narrow-V.png) · [narrow-V-j.png](narrow-V-j.png) · [narrow-v-gjgj.png](narrow-v-gjgj.png) · [narrow-trio.png](narrow-trio.png) | 520 px (#506): `V` takes the whole source line "Booked … up for us." across its two screen lines, `j` adds the hard-break line "Deposit is paid …", and `v gj gj` walks screen lines instead. Opened through `/Deposit` search. Before: [476/narrow-520-lines.png](../476/narrow-520-lines.png), where `V` took one screen line. |
| [narrow-help.png](narrow-help.png) · [light-help.png](light-help.png) | Help: "Select text by line" (`V` in the reader · `Space c V`), "Reselect text" (`g v`), and the visual-mode keys in three short rows that fit at 700 px. |
| [slow-dark-session.mp4](slow-dark-session.mp4) · [sheet](slow-dark-session-sheet.png) · [status strip](slow-dark-session-status.png) | Slowed session, one tile every 0.75 s: `v j j w w e $ j V j o j y gv Esc`. The head bar follows each motion, `$` keeps to line ends on `j`, `o` swaps the ends, `y` fades the highlight out, `gv` brings the lines back, and `Esc` fades them out. |
