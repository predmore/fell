# Narrow cold Web opening starts with its loading body

Fixes #523. Before is `56c55fdf`, the #522 stack head. After is `d4596ba7`. All clips use the 490×900 delayed-map fixture with stored Web and sender-image preferences. Animated clips use 5× UI motion. The reduced-motion clip disables animations.

| Case | First visible reader | Greeting y during entry |
| --- | --- | --- |
| Before, Tokyo Night | Frames 87–89 show native HTML and a blocked caption. The loading banner and stored text arrive at 90. | 263 → 301 px |
| After, Tokyo Night | Frame 81 already shows the stored text and loading banner. | 301 px |
| After, Catppuccin Latte | Frame 89 already shows the stored text and loading banner. | 301 px |
| After, reduced motion | Frame 94 opens directly with the stored text and loading banner. | 301 px |

Frame numbers start at zero. The narrow pane still slides horizontally with motion enabled. The map takes over in the existing renderer fade. Each candidate profile logs one map request.

The diagnostic traces show that the first reader frame already has an active thread and prepared HTML, while the search match line is refreshing. The old reader returned an empty set of saved Web frames. The candidate builds its first Web frame and reuses it on subsequent refresh frames. The old code fails the draw-path regression test at the missing stored body assertion. The fix passes all 252 view tests.
