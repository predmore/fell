# Reader transitions for #550, #551 and #559

The running demo uses the Cabin weekend reply with a map served from a private network namespace. The server holds its response for 1.2 seconds and logs requests. Both builds use a disposable one-fifth motion clock. The baseline is main at `93ba24b3`. Unfilled cells follow the end of each video.

| Layout | Before | After |
| --- | --- | --- |
| Tokyo Night, 1280 × 900 | [Delayed image](before/dark/in-flight) · [Fade](before/dark/fade) · [Reversal](before/dark/reversal) · [Revoke](before/dark/fade-revoke) | [Delayed image](after/dark/in-flight) · [Fade](after/dark/fade) · [Reversal](after/dark/reversal) · [Revoke](after/dark/fade-revoke) |
| Catppuccin Latte, 1280 × 900 | [Delayed image](before/light/in-flight) · [Fade](before/light/fade) · [Reversal](before/light/reversal) · [Revoke](before/light/fade-revoke) | [Delayed image](after/light/in-flight) · [Fade](after/light/fade) · [Reversal](after/light/reversal) · [Revoke](after/light/fade-revoke) |
| Tokyo Night, 490 × 900 | [Delayed image](before/narrow/in-flight) · [Fade](before/narrow/fade) · [Reversal](before/narrow/reversal) · [Revoke](before/narrow/fade-revoke) | [Delayed image](after/narrow/in-flight) · [Fade](after/narrow/fade) · [Reversal](after/narrow/reversal) · [Revoke](after/narrow/fade-revoke) |

Each directory includes a keyboard recording, sampled frame strip, stills and HTTP counts. The narrow strips also isolate the [sender row](after/narrow/fade/header.png), [rapid reversal](after/narrow/reversal/header.png), [loading status](after/narrow/in-flight/status.png) and [revocation](after/narrow/fade-revoke/readout.png).

- Pressing `w` during the delayed request shows `web…` and keeps the native placeholder on “Loading image” until its layer leaves. Each run logged zero requests before consent and one shared request through the switch.
- At 490 px, the compact “joined by subject” label stays in place next to the Web tag throughout the fade and reversal. Wide windows retain the split shortcut where it fits.
- Revocation runs about 0.43 seconds after `w` on the slowed clock. In the baseline, after the map disappears, only “Tessa,” remains for several frames. The updated reader keeps the text and link visible as the map disappears. The native blocked tile fades away before the Web tile appears. [Before pixel samples](before/narrow/fade-revoke/visibility.csv) · [After pixel samples](after/narrow/fade-revoke/visibility.csv)
- With reduced motion, the consented native view switches directly to Web. [Frames](reduced/narrow/reduced/frames.png) · [Recording](reduced/narrow/reduced/flow.mp4)

The separate deep-scroll fixture removes the map’s explicit size and adds paragraphs below it. Revoking in settled Web advances the first visible paragraph from Waypoint 023 to Waypoint 027 on both builds. [Main before and after revoke](deep-scroll/before/) · [Updated branch before and after revoke](deep-scroll/after/) · [#564](https://github.com/predmore/fell/issues/564)

The second UX review scored the revised handoff 9/10 after the initial 8/10. It flagged a brief double edge on list bullets, tracked in [#566](https://github.com/predmore/fell/issues/566).

### Revoke during a cold Web open

These runs seed sender consent and hold the first map response for four seconds. Pressing `Space t B` while Fell shows stored text cancels the consented capture. The former handoff drew the stored text and the blocked HTML at once. The updated handoff fades between them in sequence, with text visible through the change. Independent UX review scored this case 9/10.

[Before frames](cold/before/frames.png) · [After frames](cold/after/frames.png) · [After keyboard recording](cold/after/flow.mp4)
