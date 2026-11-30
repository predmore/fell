# Remote image brightness during renderer fades

The fixture grants image consent, waits for the native map to settle, then switches to Web with `w`. The wide reader uses 1280×900, and the narrow reader uses 490×900. Frame strips and videos use a 1/5-speed motion clock. The reduced-motion run disables animations.

| Layout | Comparison | Before | After |
| --- | --- | --- | --- |
| Tokyo Night | [Comparison](dark-handoff.png) | [Native](before/dark/native.png) · [Web](before/dark/web.png) · [Frames](before/dark/frames.png) · [Video](before/dark/flow.mp4) | [Native](after/dark/native.png) · [Web](after/dark/web.png) · [Frames](after/dark/frames.png) · [Video](after/dark/flow.mp4) |
| Catppuccin Latte | [Comparison](light-handoff.png) | [Native](before/light/native.png) · [Web](before/light/web.png) · [Frames](before/light/frames.png) · [Video](before/light/flow.mp4) | [Native](after/light/native.png) · [Web](after/light/web.png) · [Frames](after/light/frames.png) · [Video](after/light/flow.mp4) |
| Tokyo Night, 490 px | [Comparison](narrow-handoff.png) | [Native](before/narrow/native.png) · [Web](before/narrow/web.png) · [Frames](before/narrow/frames.png) · [Video](before/narrow/flow.mp4) | [Native](after/narrow/native.png) · [Web](after/narrow/web.png) · [Frames](after/narrow/frames.png) · [Video](after/narrow/flow.mp4) |

## Image brightness

Mean luma for the same 56×70 px region of the map, rounded to whole values on a 0–255 scale.

| Layout | Before | After |
| --- | --- | --- |
| Tokyo Night | 101–174 | 174 throughout |
| Catppuccin Latte | 174–198 | 174 throughout |
| Tokyo Night, 490 px | 98–174 | 174 throughout |

Each capture directory contains its per-frame luma CSV. The software-rendered VM was used to inspect visual continuity.

## Additional captures

- Reversing the renderer change keeps the settled map steady. [Frames](after/reversal/dark/frames.png) · [Video](after/reversal/dark/flow.mp4)
- Revoking consent during the fade removes the map immediately and restores the blocked-image placeholder. Both builds briefly replace the unchanged body text with a loading skeleton. [Before frames](before/fade-revoke/dark/frames.png) · [After frames](after/fade-revoke/dark/frames.png) · [After video](after/fade-revoke/dark/flow.mp4)
- With reduced motion, the renderer switches directly and the map stays steady. [Frames](after/reduced/dark/frames.png) · [Video](after/reduced/dark/flow.mp4)
