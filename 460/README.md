# Verified-sender image feedback in Web view

Open the Cabin reply returned by searching for `headlamp`. The copied demo profile pins Ada's message to Web view and marks the sender verified. The message header shows `web`. Each sample records the number of WebKit snapshot events and the isolated server's requests. The fixture makes no image request before `I`.

The fixture server holds the map for 2.2 seconds. The recordings use a one-fifth motion clock. The baseline uses the same build with the explicit sender-loading feedback disabled.

| Sample | While the request is pending | On completion |
| --- | --- | --- |
| Dark, visible, 1280 px | Banner shows “Loading remote images…” and Revoke. The status bar keeps the sync line. | The decoded map renders and the banner confirms sender permission. `Space t B` restores the blocked banner. |
| Light, visible, 1280 px | Banner shows loading and Revoke. The status bar keeps the sync line. | The banner shows “Image not found”, Retry and Revoke. |
| Dark, offscreen, 1280 px | The status bar shows “Loading images…” in the same place as other notices. | The notice fades away, and paging up reveals the decoded map. |
| Light, offscreen, 490 px | “Loading images…” fits in the narrow status slot. | “Image unavailable · i to retry” appears in that slot. Milestone 4 stays at y=271 in all three stills. |
| Dark, visible baseline | The banner confirms permission while the transfer is still pending. | The map renders when the request completes. |
| Dark, offscreen baseline | The status bar shows the sync line throughout the hold. | The map renders when the request completes. |

In both dark offscreen success runs, Milestone 4 stays at y=117 during the hold and moves to y=357 on the Web raster replacement. The existing snapshot-position behavior is tracked in #473.

`before.png`, `loading.png` and `outcome.png` show the settled states. `load.mp4`, `load-frames.png` and `status-frames.png` show the transitions. The capture build uses committed product code at `d625ae2b` plus temporary fixture hooks for the motion clock, demo sender verification and baseline selection.

The reader crop is pixel-identical during the delayed response in both dark offscreen runs. In the narrow failure case it is pixel-identical before, during and after the request.

Independent Opus UX review, round 1: **9/10**. It verified the rendered map, one loading notice at a time, the narrow retry hint and its dismissal, and the blocked state after revocation. Opus code review approved.
