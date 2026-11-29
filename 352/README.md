# Native remote images for #352

The Cabin weekend demonstration uses a synthetic sender and map. The HTTP server and the demo run in an isolated network namespace. The capture build trusts the fixture’s sender attestation and slows animation elapsed time by 10×. The reduced-motion sample also sets FELL_REDUCE_MOTION=1.

The reply stays native when an image is allowed using the keyboard or mouse. Its 480-pixel-wide figure keeps the same reserved area, and the selected text regions above and below the image are pixel-identical before and after consent in both themes and at 490 px. [Geometry comparisons](reader-geometry.txt)

| Sample | Blocked | Loaded or unavailable | Action recording |
| --- | --- | --- | --- |
| Tokyo Night, 1280 px | [Still](dark/blocked.png) | [One-time](dark/one-time-loaded.png), [sender](dark/sender-allowed.png), [revoked](dark/revoked.png) | [i recording](dark/one-time.mp4), [frames](dark/one-time-frames.png) |
| Catppuccin Latte, 1280 px | [Still](light/blocked.png) | [Sender](light/sender-allowed.png), [revoked](light/revoked.png) | [I recording](light/sender.mp4), [frames](light/sender-frames.png) |
| Tokyo Night, 490 px | [Still](narrow/blocked.png) | [One-time](narrow/one-time-loaded.png), [sender](narrow/sender-allowed.png), [revoked](narrow/revoked.png) | [Mouse recording](narrow/mouse.mp4), [frames](narrow/mouse-frames.png) |
| Catppuccin Latte, missing image, 1280 px | [Still](missing/blocked.png) | [Unavailable](missing/unavailable.png), [failed retry](missing/unavailable-after-retry.png) | [Mouse retry](missing/retry.mp4), [frames](missing/retry-frames.png) |
| Catppuccin Latte, missing image, 490 px | [Still](missing-narrow/blocked.png) | [Unavailable](missing-narrow/unavailable.png), [failed retry](missing-narrow/unavailable-after-retry.png) | [Mouse retry](missing-narrow/retry.mp4), [frames](missing-narrow/retry-frames.png) |
| Tokyo Night, reduced motion | [Still](reduced/blocked.png) | [Loaded](reduced/one-time-loaded.png) | [i recording](reduced/one-time.mp4), [frames](reduced/one-time-frames.png) |

The one-time action leaves remote_images unset for the sender. Shift+i sets it, and revocation clears it. The permitted dark sequence reuses the same download when upgrading from message to sender consent. The narrow missing-image server receives one request for the initial load and another for Retry. [Saved preferences](dark/permissions.txt), [successful download](dark/requests.log), [failed download and retry](missing-narrow/requests.log)

Opus 5.5 scored the first round **8.5/10** because the one-time allowance label did not fit at 490 px. [First-round screenshot](round1/narrow-one-time-loaded.png)

## Image dimensions and scroll position

With sizing unavailable, the image grows toward its intrinsic height. In a long message, text under that figure can move even when the reader holds the message header. The synthetic reproduction moves the same “Milestone number 15” line down by 298 px. #410 tracks preserving the visible text in that case. [Scrolled before loading](scroll/before.png), [after loading](scroll/after.png)

The second Opus 5.5 review scored **9/10**. The message and sender consent labels fit at 490 px, and a repeated failure shows “Image still unavailable.” The judge confirmed the native layout and reduced-motion transition from the recordings.
