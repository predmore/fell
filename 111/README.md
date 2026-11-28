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
