# Shared consented image downloads

The demo cabin image host was isolated on the cloned VM’s loopback interface. It delays each response for 1.2 seconds and logs every request before responding. The native source contains a dot segment, and both renderers use the canonical `/map.png`. Each scenario opens a fresh demo profile. Tokyo Night and Catppuccin Latte run at 1280×900, and narrow Tokyo Night at 490×900. The motion clock was slowed 5× for the frame strips.

| Scenario | Before | After |
| --- | --- | --- |
| `i`, then `w` when the server is still holding the image | 0 blocked, 1 at switch, 2 after | 0 blocked, 1 at switch, 1 after |
| `w`, then `i` in Web, then `w` after the image appears | 0 blocked, 1 at switch, 2 after | 0 blocked, 1 at switch, 1 after |
| `i`, revoke while the server holds the response, then `i` again | 0 blocked, 1 in flight, 1 after revoke, 2 after fresh consent | 0 blocked, 1 in flight, 1 after revoke, 2 after fresh consent |

| Layout | Before | After |
| --- | --- | --- |
| Tokyo Night | [In-flight](before/dark/in-flight) · [Web-first](before/dark/web-first) · [Revoke](before/dark/revoke) | [In-flight](after/dark/in-flight) · [Web-first](after/dark/web-first) · [Revoke](after/dark/revoke) |
| Catppuccin Latte | [In-flight](before/light/in-flight) · [Web-first](before/light/web-first) · [Revoke](before/light/revoke) | [In-flight](after/light/in-flight) · [Web-first](after/light/web-first) · [Revoke](after/light/revoke) |
| Narrow Tokyo Night | [In-flight](before/narrow/in-flight) · [Web-first](before/narrow/web-first) · [Revoke](before/narrow/revoke) | [In-flight](after/narrow/in-flight) · [Web-first](after/narrow/web-first) · [Revoke](after/narrow/revoke) |

Each directory includes the request log, checkpoint counts, screenshots, a keyboard recording, and frame strips. The Web-first after recording reaches the native image without the second loading interval. During revocation the map remains blocked until the new consent.
