# Reader folding evidence

The after captures use PR #936 at `6f281e969dca15226eeafae529542f0ed70a43ee`. Each conversation was opened by subject search. The captures show the reader title and the named message or disclosure state. The search match banner comes from that navigation. Tokyo Night is shown at 1440×900, 760×900 and 1920×1080. The light comparison uses Catppuccin Latte at 1440×900.

The before images come from the round-two baseline. The narrow lunch-forward comparison uses the refreshed baseline with Tessa’s message card open.

| Reader state | 1440 before | 1440 after | 760 before | 760 after |
| --- | --- | --- | --- | --- |
| Offsite thread bottom with both attachments | [Before](before/1440-thread12-bottom.png) | [After](after/1440-thread12-bottom.png) | [Before](before/760-thread12-bottom.png) | [After](after/760-thread12-bottom.png) |
| Nerin’s disclaimer and Outlook chain folded | [Before](before/1440-thread12-middle.png) | [After](after/1440-thread12-disclaimer.png) | [Before](before/760-thread12-middle.png) | [After](after/760-thread12-disclaimer.png) |
| Ada’s inline replies with trailing history folded | [Before](before/1440-thread12-inline.png) | [After](after/1440-thread12-inline.png) | [Before](before/760-thread12-inline.png) | [After](after/760-thread12-inline.png) |
| Tessa’s lunch forward at rest | [Before](before/1440-thread12-forward.png) | [After](after/1440-thread12-forward.png) | [Before](before/760-thread12-forward.png) | [After](after/760-thread12-forward.png) |
| Mobile pickup thread at rest | [Before](before/1440-mobile-thread.png) | [After](after/1440-mobile-thread.png) | [Before](before/760-mobile-thread.png) | [After](after/760-mobile-thread.png) |
| Lease forward at rest | [Before](before/1440-lease-forward.png) | [After](after/1440-lease-forward.png) | [Before](before/760-lease-forward.png) | [After](after/760-lease-forward.png) |
| Lease contact details and confidentiality notice visible | [Before](before/1440-lease-forward-scrolled.png) | [After, signature opened](after/1440-lease-signature-open.png) | [Before](before/760-lease-forward-scrolled.png) | [After, signature opened](after/760-lease-signature-open.png) |

- 1920×1080 offsite thread bottom [before](before/1920-thread12-bottom.png) and [after](after/1920-thread12-bottom.png).
- Catppuccin Latte inline replies [before](before/1440-latte-thread12-inline.png) and [after](after/1440-latte-thread12-inline.png).
- Nerin’s signature and disclaimer opened [before](before/1440-thread12-disclaimer.png) and [after](after/1440-thread12-disclaimer-expanded.png).
- Ada’s trailing reply history opened [before](before/1440-thread12-inline-expanded.png) and [after](after/1440-thread12-inline-expanded.png).
- Tessa’s original forward headers and history opened [before](before/1440-thread12-forward-expanded.png) and [after](after/1440-thread12-forward-expanded.png).
- Mobile reply history opened [before](before/1440-mobile-thread-quotes.png) and [after](after/1440-mobile-thread-quotes.png).
- [Keyboard recording](after/1440-thread12-keys.mp4) and [selected frames](after/1440-thread12-frames.png). Pressing `q` opens and closes Ada’s trailing history. Jumping to message seven shows the lunch forward, and pressing `q` opens its original headers and history.
- [Click disclosure](after/1440-thread12-forward-click.png) shows Vela’s original address after clicking the compact forward line.

## Verification

The 20 before and 21 after screenshots were checked for the displayed conversation title and message or disclosure state. All still screenshots have distinct file bytes and decoded pixels. The [SHA-256 manifest](SHA256SUMS) covers the screenshots, recording and frame sheet.
