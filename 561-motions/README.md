# #561 part 2: word, find, bracket and screen motions

The demo mailbox runs in headless Sway. Keys are sent with `fell-dev keys`. The recording uses a throwaway clock patch that runs motion at one tenth speed.

| File | What it shows |
| --- | --- |
| [slow-dark-motions.mp4](slow-dark-motions.mp4) · [sheet](slow-dark-motions-sheet.png) · [status strip](slow-dark-motions-status.png) | Tokyo Night, 1440 px, "Cabin weekend", one tile per second. The keys: `v ) ) (` steps through sentences ("The cabin …", "A few things …", back). `W W E ge` moves by WORD, to its end, and back to the end of the word before. `2ft` takes the second "t", `;` the next, `,` back again. `j`, then `t.` stops before "dark." and `;` stays put, because no other "." follows on the line. `H`, `L` and `M` take the top, bottom and middle lines on screen, then `y` copies. The status strip shows `2f` while the find waits for its character. |
| [light-pair.png](light-pair.png) · [light-prefix-2t.png](light-prefix-2t.png) · [light-sentence-W-2th.png](light-sentence-W-2th.png) | Catppuccin Latte: `v ) W W 2t` waits with `2t` in the status bar, then `h` stops just before the second "h" ("14t"). |
| [narrow-find-sentence.png](narrow-find-sentence.png) | 520 px, through `/Deposit` search: `v f, ; ) e`. `f,` stops on "80,", `;` finds no other comma on that line and stays, `)` crosses the hard break to the sentence "Deposit …", and `e` ends the word. |
| [slow-dark-back-pages.mp4](slow-dark-back-pages.mp4) · [sheet, two tiles a second](slow-dark-back-pages-sheet.png) · [status strip](slow-dark-back-pages-status.png) | Round 2, a 1440 × 560 window so the message scrolls: `v j $`, then `F t` back to the "t" of "things", `b`, `B`, `gE` to the end of "16th.", and `T a` to just after the "a" of "cabin". `Ctrl-f` glides a page less two lines, and the head, now out of view, goes to the first line shown ("Can't wait.", on its first character), as Vim does. `Ctrl-b` glides back with the head on the last line shown ("The map is below …"). Then `y`. |
| [narrow-help-520.png](narrow-help-520.png) | Help at 520 px: eight short rows (words, find, on screen and pages added) still fit. |

`%` and `{count}%` have no bracketed text in the demo mailbox, so the selection-model tests cover them, along with every motion's Unicode and table edges.
