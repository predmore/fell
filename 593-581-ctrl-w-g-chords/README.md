# #593 and #581: Ctrl-w in the palette and pickers; `g` chords in help

The demo mailbox runs in headless Sway. Keys are sent with `fell-dev keys`.

| File | What it shows |
| --- | --- |
| [dark-palette-ctrl-w.mp4](dark-palette-ctrl-w.mp4) · [sheet, one tile a second](dark-palette-ctrl-w-sheet.png) | Tokyo Night, 1440 px. `:` then "go to sent". `Ctrl-w` leaves "go to ", a second `Ctrl-w` leaves "go ", and `Ctrl-u` clears the field. Then `m`, "arch ive", and `Ctrl-w` leaves "arch ", which matches Archive again. |
| [dark-palette-typed.png](dark-palette-typed.png) · [dark-palette-ctrl-w.png](dark-palette-ctrl-w.png) | The palette before and after `Ctrl-w`. The bindings column writes `gi`, `gs` and `gd` as chords, with `space f i` kept spaced. |
| [dark-help.png](dark-help.png) | Help's Navigation section: `gg`, `gi`, `gs`, `gd`, with `ctrl-w h` and `space f i` still spaced. |
| [light-help-visual.png](light-help-visual.png) | Catppuccin Latte: "Reselect text" reads `gv`, matching the `gv` in the visual-mode rows below it. |
| [light-move-typed.png](light-move-typed.png) · [light-move-ctrl-w.png](light-move-ctrl-w.png) | The move picker before and after `Ctrl-w`. |
| [narrow-help-visual.png](narrow-help-visual.png) · [before-narrow-help-main.png](before-narrow-help-main.png) | 520 px, after and before (main at #589, from `561-objects/narrow-help-520.png`): "Reselect text" changes from `g v` to `gv`. |
