# #576, #577, #594, #595: reader visual mode follow-ups

The demo mailbox runs in headless Sway, with one temporary demo message added for these captures and not committed. "Harbour map for Saturday" has two short paragraphs, a 600 × 1800 inline image, and two more paragraphs. Keys are sent with `fell-dev keys`. The slowed recording uses the throwaway clock patch that runs motion at one tenth speed.

| File | What it shows |
| --- | --- |
| [dark-list-vj.png](dark-list-vj.png) | **#576.** Tokyo Night, 1440 px. With the list focused on Ines's message, `vj` is typed in one burst, before the reader has drawn the text. The list cursor stays on Ines, and `j` extends the selection to the next line. Before this change, `j` moved the list to Northpine. |
| [slow-dark-ctrl-f.mp4](slow-dark-ctrl-f.mp4) · [sheet, one tile a second](slow-dark-ctrl-f-sheet.png) · [first page glide, 4 fps](slow-dark-ctrl-f-glide.png) | **#594**, slowed tenfold. Steps, by time: <br>• 2 s: `vj` from the list. <br>• 8 s: `Ctrl-f`. The next page is all image, and it glides there. On main the page stuck and the reader jumped back to the head. The head waits above. <br>• 14 s: `Ctrl-f` reaches "After the map", and the head goes to its first letter, as Vim's `startofline` puts it. <br>• 20 s: `Ctrl-b` pages back into the image, and the head stays. <br>• 26 s: `y` copies and leaves visual mode. |
| [dark-ctrl-f-strip.png](dark-ctrl-f-strip.png) (from [1](dark-ctrl-f-1.png), [2](dark-ctrl-f-2.png), [3](dark-ctrl-f-3.png)) | The same at normal speed: three `Ctrl-f` presses. The third stops with the message's last line on screen, as before. |
| [light-577-wide.png](light-577-wide.png) (from [1](light-577-1-wide.png), [2](light-577-2-wide-j.png)) | **#577**, Catppuccin Latte at 1440 px: `g$` on the first paragraph's first screen line ("ferry"), then `j`, which goes to the end of the shorter next line ("matches."). |
| [light-577-narrow.png](light-577-narrow.png) (from [3](light-577-3-narrow.png), [4](light-577-4-narrow-k.png)) | Then the window narrows to 520 px and the text rewraps. `k` goes from "matches." to the line directly above it, at the head's x ("pas\|t"). Vim, which counts its goal column in characters, would land on "ferr\|y". Keeping the goal through a rewrap is filed as #613. Before this change, `k` used the column and screen row taken at 1440 px, and landed on the first screen line at an x that is now off the card. |

`v` on a partly visible cursor line, and repeated `ip`/`ap` across empty elements (#595), have unit tests and no screenshots. The cursor line glides into view through the same reveal as other starts.

## Round 2

| File | What it shows |
| --- | --- |
| [595-v-before-after.png](595-v-before-after.png) (from [before](595-before-v.png) and [after](595-after-v.png)) | **#595.** A short window (1440 × 304). The reader cursor is on "Sam has the keys", which the bottom of the view cuts in half. `v` starts on its "S", and the reader glides the line fully into view. Before this change, `v` started on the first line in view ("Here"). |
| [slow-595-v.mp4](slow-595-v.mp4) · [frames at 4 fps](slow-595-v-glide.png) | The same, slowed tenfold: the glide takes three or four tiles (about 100 ms real), and the head mark fades in with it. |

Also in round 2: the status bar reads `visual` (or `visual line`) from the moment `v` (or `V`) is pressed, while the start waits for its text. The demo's bodies are local and the wait lasts a frame, so it can't be captured here. A unit test covers it.
