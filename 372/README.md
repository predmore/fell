# Reader prose and list spacing

Cabin weekend uses Gmail-style prose and a simple list. In the pairs, native is on the left and themed WebKit is on the right. The candidate native views are the settled frames after the return from WebKit.

| Window | Before | After |
| --- | --- | --- |
| Tokyo Night, 1280 × 900 | [Pair](before/dark-pair.png) | [Pair](round-1/dark-pair.png) |
| Catppuccin Latte, 1280 × 900 | [Pair](before/light-pair.png) | [Pair](round-1/light-pair.png) |
| Tokyo Night, 490 × 900 | [Pair](before/narrow-pair.png) | [Pair](round-1/narrow-pair.png) |

| Measurement | Native baseline | WebKit baseline | Both after |
| --- | ---: | ---: | ---: |
| Wide, intro to first item, glyph top to glyph top | 46 px | 22 px | 46 px |
| Narrow, intro to first item, glyph top to glyph top | 68 px | 44 px | 68 px |
| First item inset from the intro’s first glyph | 25 px | 41 px | 25 px |

The intro and booking paragraph both take two lines in the narrow window. The new comparison fixture also checks a long paragraph at 600 px and 430 px against the native reader.

Press `w` to switch to WebKit and `w` again to return.

- 1280 × 900. [Before](before/dark-switch.mp4) · [After](round-1/dark-switch.mp4) · [After frames](round-1/dark-switch-frames.png)
- 490 × 900. [Before](before/narrow-switch.mp4) · [After](round-1/narrow-switch.mp4) · [After frames](round-1/narrow-switch-frames.png)

The after captures use the native and WebKit renderers from the same candidate build in Fell’s offline demo.

Opus UX round 1 scored **9/10**. The reviewed candidate was `7b60fe58`.
