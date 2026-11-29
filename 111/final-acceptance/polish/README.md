# HTML reader acceptance fixes

Candidate `50a5d7a8e524c701ccbf94b4027f8d37003eddb0` on main `cdea91f0` (#475). The same demo conversations and isolated image server are used as in the preceding acceptance matrix.

| Reader case | Tokyo Night | Catppuccin Latte | 490 px |
| --- | --- | --- | --- |
| Native personal reply | [Dark](matrix/dark-personal.png) | [Light](matrix/light-personal.png) | [Narrow](matrix/narrow-personal.png) |
| WebKit newsletter | [Dark](matrix/dark-newsletter.png) | [Light](matrix/light-newsletter.png) | [Narrow](matrix/narrow-newsletter.png) |
| Blocked-image prompt | [Dark](matrix/dark-blocked.png) | [Light](matrix/light-blocked.png) | [Narrow](matrix/narrow-blocked.png) |
| Outlook chain, history folded | [Dark](matrix/dark-outlook-folded.png) | [Light](matrix/light-outlook-folded.png) | [Narrow](matrix/narrow-outlook-folded.png) |

The match row keeps its space as focus moves from the selected search preview into the reader. Its excerpt uses the configured reader font, trims with an ellipsis, and omits plain-text list markers while keeping the highlights. The image description uses the reader's font. The WebKit right gutter uses the same opaque authored paper as the left.

- [Slowed Enter handoff](focus/enter-focus-frames.png)
- [Keyboard recording](keyboard/keyboard.mp4) · [Recording strip](keyboard/keyboard-frames.png) · [Stored preferences](keyboard/sender-preference.txt)
- [Slowed renderer switch](motion/w-slow-frames.png) · [Slowed image load](motion/i-slow-frames.png) · [Denser arrival strip](motion/i-arrival-frames.png)
- [Settled restart with decoded map](keyboard/restarted-settled.png) · [Cold Web open](keyboard/cold-web-open-frames.png)
- [Mouse link hover](mouse/hover-link.png) · [Image description](mouse/hover-image-description.png) · [Mouse image load](mouse/clicked-load.png) · [Opener log](mouse/xdg-open.log)
- [Oversized newsletter opens in Simple view](tall/opening.png) and [reaches its footer at 490 px](tall/tail.png).

83 targeted app tests, 135 fell-render tests, scoped Clippy, formatting, and dependency checks passed. The fell-core temp-directory check passed 1158 tests with five ignored and zero leaked entries.

Blocked-image placeholder geometry across renderers is tracked in #480. The GPU budgets remain in #83.
