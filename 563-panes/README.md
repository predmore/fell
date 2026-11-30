# #563: move between panes with Alt-h/j/k/l and Ctrl-w

The demo mailbox runs in headless Sway. Keys are sent with `fell-dev keys` (`-M alt l -m alt` for Alt-l). The recordings use a throwaway clock patch that runs motion at one tenth speed.

| File | What it shows |
| --- | --- |
| [slow-dark-panes.mp4](slow-dark-panes.mp4) · [sheet, two tiles a second](slow-dark-panes-sheet.png) · [key frames](keyframes.png) | Tokyo Night, 1440 px, "Cabin weekend". Keys, in order: `Alt-l`, `Alt-h`, `Alt-l`, `v w`, `Alt-h`, `Ctrl-w l`, `Ctrl-w w`, `Ctrl-w p`, `Alt-h`. The conversation's focus accent and card border come and go as focus moves. After `v w`, `Alt-h` focuses the list and the selected "Tessa," stays highlighted. While `Ctrl-w` waits, which-key lists the pane moves. Key frames, left to right then top to bottom: list, `Alt-l`, `Alt-h`, visual `v w`, `Alt-h` with the selection kept, `Ctrl-w l`. |
| [slow-narrow-panes.mp4](slow-narrow-panes.mp4) · [sheet, two tiles a second](slow-narrow-panes-sheet.png) | 700 px, one pane at a time. `Alt-l` brings the conversation in, and `Alt-h` brings the list back, with the same fade as Enter and Esc. Then `/Cabin` and, from the search field, `Alt-l`: the field keeps its query and the conversation comes in. `Alt-h` goes back to the results. |
| [light-list.png](light-list.png) · [light-conversation.png](light-conversation.png) · [light-help.png](light-help.png) | Catppuccin Latte: the list focused, then after `Alt-l`, and help's Navigation rows ("Focus pane left · alt-h · ctrl-w h" and the others). |
| [dark-list.png](dark-list.png) · [dark-after.png](dark-after.png) | Tokyo Night stills: before the session and after its last key, `Alt-h`. |
