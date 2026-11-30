# #561 part 3: text objects

The demo mailbox runs in headless Sway, with one temporary demo message added for these captures and not committed: "Lantern walk notes", which has parentheses, square brackets, curly and straight quotes, and three paragraphs. Keys are sent with `fell-dev keys`. The recording uses a throwaway clock patch that runs motion at one tenth speed.

| File | What it shows |
| --- | --- |
| [slow-dark-objects.mp4](slow-dark-objects.mp4) · [sheet, one tile a second](slow-dark-objects-sheet.png) · [status strip](slow-dark-objects-status.png) | Tokyo Night, 1440 px. Steps, by time: <br>• 2–9 s: `v f (` selects to the bracket, then `Esc`; `v` starts again on the "(", where the last selection ended (Vim's cursor stays there). <br>• 11 s: `i(` takes "the long meeting, sorry", and `y` copies it. <br>• 19 s: `v a(` from where that ended takes "(the long meeting, sorry)". <br>• 25–28 s: `Esc`, then `v f w`, then `Esc`. <br>• 32 s: `v i"` takes the curly-quoted "we need twenty lanterns, not twelve". <br>• 34 s: `a"` adds the quotes and the space after them, and `y` copies. <br>• 40 s: `v }` goes on to the next paragraph, then `f b` stops on "bring". <br>• 46 s: `Esc`, then `v i[`. "bring" is not inside the square brackets, so nothing changes, quietly, as in Vim. <br>• 51 s: `i(` takes "bring the spare wicks [the blue box] and matches". <br>• 57 s: `Esc`, `v ip` takes the paragraph as whole lines (`visual line`), and `y` copies. |
| [light-trio.png](light-trio.png) · [light-prefix-i.png](light-prefix-i.png) · [light-i-bracket.png](light-i-bracket.png) · [light-i-bracket-grow.png](light-i-bracket-grow.png) | Catppuccin Latte: `v j j f b ;` to "blue", `Esc`, then `v i`. The waiting `i` shows at the right of the status bar. `[` takes "the blue box", and `i(` grows the selection to the pair around it. |
| [narrow-ip.png](narrow-ip.png) | Round 2, 520 px: `v ip` on the first paragraph, which wraps onto three screen lines, takes all of them as whole lines (`visual line`). |
| [narrow-help-520.png](narrow-help-520.png) | Help at 520 px: the objects row ("Objects after i or a") fits under the motion rows. |

## Round 2: the reader cursor

The first recording above predates the cursor fix. In it, `v` after `y` started at the selection's end, and the "This message has no formatted body" notice at 15–16 s came from a stray `W` typed in normal mode while recording.

| File | What it shows |
| --- | --- |
| [slow-dark-cursor.mp4](slow-dark-cursor.mp4) · [sheet, one tile a second](slow-dark-cursor-sheet.png) | Steps, by time: <br>• 2–7 s: `v f (`, then `Esc`. <br>• 8 s: `v` starts on the "(", where `Esc` left the cursor. <br>• 11 s: `i(`, then `y` copies. <br>• 16 s: `v` starts on the "t" of "the", the start of what `y` copied, as Vim's cursor goes after a yank. <br>• 19 s: `a(` takes "(the long meeting, sorry)", and `y` copies. |
| [slow-dark-click.mp4](slow-dark-click.mp4) · [sheet](slow-dark-click-sheet.png) | A click on "lanterns" puts the cursor there (2 s). `v` starts on that letter (6 s), `iw` takes "lanterns" (9 s), and `y` copies it (12 s). |

Help's objects row now also lists the backtick quote; that's a text change only.
