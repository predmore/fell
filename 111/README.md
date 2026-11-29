# HTML conversation acceptance for issue 111

Fell's demo ran in a private headless Sway display in the OrbStack VM. The wide captures are 1280 × 900 and the narrow ones are 490 × 900. The light theme is Catppuccin Latte and the dark and narrow sets use Tokyo Night.

| Scenario | Tokyo Night | Catppuccin Latte | Narrow |
| --- | --- | --- | --- |
| Native personal reply | [Dark](baseline/dark-personal.png) | [Light](baseline/light-personal.png) | [490 px](baseline/narrow-personal.png) |
| Newsletter in WebKit | [Dark](baseline/dark-newsletter.png) | [Light](baseline/light-newsletter.png) | [490 px](baseline/narrow-newsletter.png) |
| Blocked image prompt | [Dark](baseline/dark-blocked.png) | [Light](baseline/light-blocked.png) | [490 px](baseline/narrow-blocked.png) |
| Folded Outlook chain | [Dark](baseline/dark-outlook.png) | [Light](baseline/light-outlook.png) | [490 px](baseline/narrow-outlook.png) |

The baseline keyboard recording runs through Tab, `q`, Shift+i, `w` in both directions, and `i`. Ordinary demo senders are unattested, so Shift+i refuses persistent consent. The `.test` image URL enters the unavailable state after one-time consent. [Recording](baseline/keyboard.mp4) · [Contact sheet](baseline/keyboard-frames.png)

A pointer click invoked a local `xdg-open` test stub with `https://cabins.test/booking/4821`. Clicking Load images triggered the same single-message flow. In a copy of the demo database where the label read `cabins.harbor.test`, hovering the link showed `Opens cabins.test` and the destination in the footer. [Click link](baseline/mouse-link.png) · [Click image prompt](baseline/mouse-image.png) · [Mismatch on hover](baseline/mouse-mismatch.png)

The first independent Opus 5.5 review scored **8.5/10** against the 9.5 acceptance bar. The largest gap was that loading images forces a personal reply into WebKit and changes its layout. That work is tracked in [#352](https://github.com/predmore/fell/issues/352).

## Heavy newsletter timing

The timing run used an otherwise unchanged copy of the demo in which the Lakeside Dispatch HTML was extended to 143,358 bytes with 400 table rows. The preceding thread was selected, then `j` and Enter arrived 35 ms apart at the input injector. The capture is from a debug binary on the VM with active compilation. These are software VM observations.

| Sample | UI-thread CPU for the Enter frame | Key to paint | Key to presentation |
| --- | ---: | ---: | ---: |
| First open | 174.8 ms | 176.8 ms | 1,189.1 ms |
| Cached reopen of the same message | 44.4 ms | 48.6 ms | 210.6 ms |

The cold Enter frame cost about 3.9 times as much UI-thread CPU as the cached one. The preceding thread's title was still visible on the first reader frame in the recording, followed by the newsletter header and stored snippet one frame later. The WebKit snapshot installed about 1.62 seconds after the key. The VM sample did not meet the same-frame or 100 ms acceptance targets. Supported-hardware confirmation remains open, including the cached 50-message budget.

[Recording](timing/timing-cold-warm.mp4) · [First 24 presented frames](timing/timing-first-strip.png) · [App frame log](timing/timing-frames.jsonl) · [Presentation trace](timing/timing-trace.jsonl) · [Video timestamps](timing/timing-pts.csv) · [Active build slots](timing/timing-slots.txt)

## Revised capture

| Scenario | Tokyo Night | Catppuccin Latte | Narrow |
| --- | --- | --- | --- |
| Native personal reply | [Dark](revised/dark-personal.png) | [Light](revised/light-personal.png) | [490 px](revised/narrow-personal.png) |
| Newsletter in WebKit | [Dark](revised/dark-newsletter.png) | [Light](revised/light-newsletter.png) | [490 px](revised/narrow-newsletter.png) |
| Blocked image prompt | [Dark](revised/dark-blocked.png) | [Light](revised/light-blocked.png) | [490 px](revised/narrow-blocked.png) |
| Folded Outlook chain | [Dark](revised/dark-outlook.png) | [Light](revised/light-outlook.png) | [490 px](revised/narrow-outlook.png) |

The additional Outlook fixture removes the first reply-header block but retains `#appendonsend`, the divider, and the earlier messages. The earlier messages land in the six-line quote fold. [Divider-only fixture](revised/appendonsend-only.png)

The logo caption ellipsizes on one line in the newsletter. A failed download labels the tile “Image unavailable” alongside the retry prompt. For an unattested sender, Shift+i names the key that loads images for just this message. [Failed image](revised/image-failed.png) · [Unverified sender](revised/sender-unverified.png)

The positive consent run used a throwaway demo profile, a simulated trusted receiving gateway, and an image server bound to loopback in a private network namespace. The app's motion clock advanced at 1/10 speed. `i` displayed the map without writing a sender grant. Shift+i persisted the trust choice for Ada, and `Space t B` cleared it. The renderer change when loading a personal message is visible in both the recording and the sheet.

- [Blocked with a verified sender](revised/verified-blocked.png) · [One-time load](revised/one-time-loaded.png)
- [Sender grant](revised/sender-allowed.png) · [Revoked](revised/sender-revoked.png) · [Keyboard recording](revised/sender-keyboard.mp4) · [SQLite check](revised/sender-preference-check.txt)
- [Slowed `w` recording](revised/w-slow.mp4) · [Frames](revised/w-slow-frames.png) · [Video timestamps](revised/w-slow-pts.csv)
- [Slowed `i` recording](revised/i-slow.mp4) · [Frames](revised/i-slow-frames.png) · [Video timestamps](revised/i-slow-pts.csv)

The `w` sheet shows source video frames 1, 6–14, 17, and 20. The `i` sheet shows every source frame.

The second independent Opus 5.5 review scored **9.0/10**. The stills passed its visual checks. The review identified a low-opacity seam during renderer swaps and overlapping native and web text during image loading. Those smaller findings drove another round. Keeping personal mail native while loading images remains tracked in #352.

## Timing retake while builds were paused

The quiet run used the same 143,358-byte demo newsletter, the normal clock on the round-two debug binary, and the matching FELL_FRAME_LOG and --trace data. No build held a slot during the run.

| Sample | UI-thread CPU for the Enter frame | Key to paint | Key to presentation |
| --- | ---: | ---: | ---: |
| First open | 71.2 ms | 77.3 ms | 325.0 ms |
| Cached reopen | 21.1 ms | 23.9 ms | 55.9 ms |

Cold paint took about 3.4 times the UI-thread CPU of the cached reopen. The previous subject appeared on the first reader frame, and the WebKit snapshot installed about 711 ms after Enter. The first-frame and 100 ms targets still need verification on the target desktop.

The existing ignored benchmark measured the cached 50-message store read and body assembly at 0.58 ms median and 0.67 ms maximum in the same quiet VM. That measurement ends before layout, paint, and presentation, so the 16 ms end-to-end target stays open.

[Recording](quiet-timing/cold-warm.mp4) · [Opening frames](quiet-timing/first-open-strip.png) · [App frame log](quiet-timing/frames.jsonl) · [Presentation trace](quiet-timing/trace.jsonl) · [Store benchmark](quiet-timing/cached-store.txt)

## Third capture

| Scenario | Tokyo Night | Catppuccin Latte | Narrow |
| --- | --- | --- | --- |
| Native personal reply | [Dark](round3/dark-personal.png) | [Light](round3/light-personal.png) | [490 px](round3/narrow-personal.png) |
| Newsletter in WebKit | [Dark](round3/dark-newsletter.png) | [Light](round3/light-newsletter.png) | [490 px](round3/narrow-newsletter.png) |
| Blocked image prompt | [Dark](round3/dark-blocked.png) | [Light](round3/light-blocked.png) | [490 px](round3/narrow-blocked.png) |
| Folded Outlook chain | [Dark](round3/dark-outlook.png) | [Light](round3/light-outlook.png) | [490 px](round3/narrow-outlook.png) |

- Renderer swaps and image-prompt changes retain at least 40% opacity through the handoff. The two renderings of a personal message with remote images no longer overlap. The sheets sample the slowed clips in video-frame order. [Slowed w clip](round3/w-slow.mp4) · [Frames](round3/w-slow-frames.png) · [Timestamps](round3/w-slow-pts.csv) · [Slowed i clip](round3/i-slow.mp4) · [Frames](round3/i-slow-frames.png) · [Timestamps](round3/i-slow-pts.csv)
- Alt text fits the newsletter logo tile, including in a variant with authored white text on a dark surface. A failed tile says “Image unavailable” in both themes. [Dark authored colours](round3/dark-authored-caption.png) · [Failed image in Tokyo Night](round3/image-failed.png) · [Failed image in Catppuccin Latte](round3/light-image-failed.png)
- A verified sender can still be granted persistent permission after a one-time load. The same private image fixture and SQLite check were repeated. [One-time load](round3/one-time-loaded.png) · [Verified sender allowed](round3/sender-allowed.png) · [Revoked](round3/sender-revoked.png) · [SQLite check](round3/sender-preference-check.txt)
- The divider-only Outlook fixture still folds its earlier reply. [Screenshot](round3/appendonsend-only.png)

The third independent Opus 5.5 review scored **9.0/10** against the issue's 9.5 bar. It verified the transition handoff, image states, sender permissions, and Outlook folding. The switch to WebKit while loading images in personal mail remains in [#352](https://github.com/predmore/fell/issues/352).

A separate retake used the 143 KB synthetic Dispatch with a fixed-width table and 400 additional stories. At 490 px, the rendered web body clips the right side of the heading and paragraphs. The stock responsive Dispatch still fits at that width. [Heavy newsletter retake](round3/heavy-narrow.png)

A separate persistence check opened the Cabin weekend reply, pressed `w`, restarted the app, and reopened the reply. WebKit was still selected. Pressing `w` again returned the sender to the native setting. [Before](round3/sender-native-before-w.png) · [After pressing w](round3/sender-web-after-w.png) · [After app restart](round3/sender-web-after-restart.png) · [SQLite check](round3/web-preference-check.txt)

The fourth Opus 5.5 review scored **8.5/10** after seeing the narrow heavy-newsletter reproduction. It also identified a mismatch warning that needed clearer text and a blocked-image label that could stay expanded in the narrow single-action row. The larger findings are tracked in [#352](https://github.com/predmore/fell/issues/352), [#370](https://github.com/predmore/fell/issues/370), and [#372](https://github.com/predmore/fell/issues/372). A separate code review identified a rapid reversal issue tracked in [#371](https://github.com/predmore/fell/issues/371).

## Selected header and warning retake

The same reply at 1280×900 in Catppuccin Latte previously moved the Ada header text from y176 to y130 after `i`. That hid the preceding collapsed reply. The selected header stays at y176 through the failure and subsequent revocation in the new captures. The preceding reply stays visible. [Before the anchor fix](final/light-image-failed-before-anchor.png) · [Blocked](final/light-images-blocked.png) · [Failed after loading](final/light-image-failed.png) · [Revoked](final/light-images-revoked.png)

The 490 px unverified prompt keeps “Remote images blocked” and the full action. A mismatched link now adds an explicit text warning while retaining the destination. [Narrow native](final/narrow-blocked.png) · [Narrow web](final/narrow-web.png) · [Tab focus on the mismatched link](final/mismatch-focus.png)

These captures exercise the selected reader. The final code also guards against holding a different card when a shortcut targets an HTML message from the inbox list.

The fifth Opus 5.5 review scored the revised surfaces **9.4/10** with the tracked follow-ups set aside. In the narrow web view, keeping the grouping shortcut had shortened the sender address. The final build gives the address priority and keeps the grouping label when it fits. At 490 px, the header shows the full sender and the web badge, and the pointer hover still identifies the actual link destination. [Before](final/narrow-web.png) · [Final native header](final/narrow-blocked.png) · [Final web header](final/narrow-web-sender.png) · [Narrow web hover](final/narrow-mismatch-hover.png)

A settled wide native capture shows the complete card after returning from web mode. [Wide native](final/wide-native-settled.png)

The sixth independent Opus 5.5 review scored the revised PR surfaces **9.5/10** and full #111 acceptance **8.6/10** with the follow-ups in view. Native image loading, clipping in tall fixed-width newsletters and renderer differences remain open. The narrow hover separator and URL truncation are already tracked in [#356](https://github.com/predmore/fell/issues/356). The hardware timing acceptance remains open.
