# Blocked Web reader handoff

The Cabin weekend map runs against a private namespace image host. The reader uses a disposable 1/10-speed motion clock. All clips start with a consented map. During a switch from Native to Web, Space t B blocks images. The re-allow clips press i while the blocked image caption is fading. In each directory the frame sheet reads left to right, top to bottom.

| Layout | Baseline | Updated |
| --- | --- | --- |
| Tokyo Night | [Revoke](before/dark/fade-revoke/sequence.png) · [Re-allow](before/dark/reallow/sequence.png) | [Revoke](after/dark/fade-revoke/sequence.png) · [Re-allow](after/dark/reallow/sequence.png) |
| Catppuccin Latte | [Revoke](before/light/fade-revoke/sequence.png) · [Re-allow](before/light/reallow/sequence.png) | [Revoke](after/light/fade-revoke/sequence.png) · [Re-allow](after/light/reallow/sequence.png) |
| Tokyo Night, 490 px | [Revoke](before/narrow/fade-revoke/sequence.png) · [Re-allow](before/narrow/reallow/sequence.png) | [Revoke](after/narrow/fade-revoke/sequence.png) · [Re-allow](after/narrow/reallow/sequence.png) |

The updated bullets have one edge during the handoff, and a new grant leaves the outgoing caption and text at their painted opacity. The isolated host logged zero requests before consent, one for a single grant and two for a fresh grant after revocation.

The final build also covers re-allow while the blocked Web page is still pending. The native blocked caption gives way to Loading in [Catppuccin Latte](after/light/reallow-early/sequence.png) and at [490 px](after/narrow/reallow-early/sequence.png).
