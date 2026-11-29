# Wide HTML mail

The Lakeside Dispatch uses a synthetic three-column newsletter 2,400 CSS px wide. In a roughly 530 px card, the previous fit rendered its 17 px text at roughly 3.8 px. The new wide view draws it at 8.5 CSS px and lets the reader pan. See the [fitted baseline](../335/335-fitted-1x.png) and [2× fitted baseline](../335/335-fitted-2x.png).

| Flow | Evidence |
| --- | --- |
| Default and wide views | [Simple view](dark-simple.png) · [Tokyo Night, start](dark-wide-start.png) · [End](dark-wide-end.png) |
| Dark, light, and narrow | [Tokyo Night](dark-wide-start.png) · [Catppuccin Latte, focused](light-wide.png) · [Catppuccin Latte, released](light-wide-released.png) · [490 px reader](narrow-wide.png) |
| Pan focus | [Focused](dark-wide-back-step.png) · [Released with Escape](dark-wide-released.png) · [Restored by clicking the paper](dark-wide-refocused.png) |
| Pointer input | [Start](wheel-start.png) · [Horizontal wheel](wheel-horizontal.png) · [Shift+wheel](wheel-shift.png) · [Click](pointer-link.png) |
| Keyboard link reveal | [First link](tab-first.png) · [Wrapped link on authored blue](tab-wrapped.png) · [Third-column link on dark paper](tab-third.png) |
| Stock newsletter focus | [Tokyo Night](northpine-tab-dark.png) · [Catppuccin Latte](northpine-tab-light.png) |
| Device scale | [1× start](scale1-start.png) · [2× start](scale2-start.png) · [2× end](scale2-end.png) |

The click on the panned library link passed [its exact destination](opened-url.txt) to a local launcher stub. Both horizontal and Shift-modified wheel events were sent through the headless compositor. Plain wheel scrolling was exercised in a shorter window. The [vertical key check](vertical-key-focus.png) keeps pan focus. [Before](wheel-short-before.png) · [After](wheel-short-after.png)

All captures are from headless Sway. They show the 1× and 2× render paths. Legibility and timing on a physical Omarchy display remain to be checked.

[Pan frames](pan-frames.png) and [interrupted pan frames](pan-interrupted-frames.png) come from a throwaway build with the motion clock advancing at one tenth of its usual rate. The clips show one right pan, then two right commands followed by a left command during the second pan. The document and indicator travel together within the fixed card. The slowed build uses the first-round indicator colours. The normal-clock stills show the revised colours. [Single pan clip](pan-slow.mp4) · [Interrupted pan clip](pan-interrupted.mp4)

The normal clock replay shows Escape releasing focus, followed by `h` returning to the list. [Keyboard clip](keyboard.mp4) · [Palette](palette-pan.png) · [Pan applied](palette-applied.png) · [Help](help-pan.png)
