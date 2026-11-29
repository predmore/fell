# HTML reader acceptance

Captured on main at `95bae72694d9a8fc262ca51eaa236670455c4a18`. The disposable demo profile uses the fixture mail and an isolated, delayed image server. Test-only hooks control the motion clock and mark the demo sender as verified. The screenshots and normal keyboard recording use the regular motion clock.

| Reader case | Tokyo Night | Catppuccin Latte | 490 px |
| --- | --- | --- | --- |
| Native personal reply with a table, nested list and quote | [Dark](matrix/dark-personal.png) | [Light](matrix/light-personal.png) | [Narrow](matrix/narrow-personal.png) |
| WebKit newsletter with authored layout | [Dark](matrix/dark-newsletter.png) | [Light](matrix/light-newsletter.png) | [Narrow](matrix/narrow-newsletter.png) |
| Blocked-image prompt for a verified sender | [Dark](matrix/dark-blocked.png) | [Light](matrix/light-blocked.png) | [Narrow](matrix/narrow-blocked.png) |
| Outlook chain with history folded | [Dark](matrix/dark-outlook-folded.png) | [Light](matrix/light-outlook-folded.png) | [Narrow](matrix/narrow-outlook-folded.png) |

The oversized newsletter uses Simple view at 490 px. Paging reaches Passage 110 and Unsubscribe. [Opening](tall/opening.png) · [Footer](tall/tail.png)

[Keyboard recording](keyboard/keyboard.mp4) and [frame strip](keyboard/keyboard-frames.png) cover Tab link focus, the mismatched destination, `q` opening and closing history, `w` switching renderers, `i` loading the native map for one message, and `I` allowing the sender. The request log contains no map fetch before consent. `i` leaves the sender permission off. `I` grants it, and both that permission and the Web view choice survive restart. [Stored preference checks](keyboard/sender-preference.txt) · [Restarted reader](keyboard/restarted-permission.png)

The motion samples use a one-fifth clock. [Renderer switch strip](motion/w-slow-frames.png) · [Native image arrival strip](motion/i-slow-frames.png) · [Rendered map](motion/images-loaded.png)

Mouse hover shows the actual link target and full clipped image description. Clicking the booking link passes `https://cabins.test/booking/4821` to the demo opener. Clicking Load images fetches and paints the map. [Hover link](mouse/hover-link.png) · [Image description](mouse/hover-image-description.png) · [Click to load](mouse/clicked-load.png) · [Opener log](mouse/xdg-open.log)

All 70 targeted app tests passed, including the inbox render-corpus comparison. All 135 fell-render tests and scoped Clippy passed. The end-to-end GPU budget is tracked in #83.

The first independent Opus gate scored **8.8/10** on the full set captured at `83e83fbe`. The captures in this folder repeat the matrix on main after #474. The restart retake shows the saved Web renderer and the full decoded map. [Settled restart](keyboard/restarted-settled.png) · [Slowed cold open](keyboard/cold-web-open-frames.png)

The blocked-image renderer spacing issue is tracked in #480. The Web raster shift after successful image growth and the reading-column ambiguity remain in #473 and #471.
