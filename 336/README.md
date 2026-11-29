# HTML mail polish

These captures use the Fell demo on headless Sway. The long almanac is synthetic mail with 140 sections. The stock themes are Tokyo Night and Catppuccin Latte. The narrow reader is 490 px wide.

| Flow | Before | After |
| --- | --- | --- |
| Newsletter and blocked image tiles | [Tokyo Night](dark-before.png) | [Tokyo Night](dark.png) · [Catppuccin Latte](light.png) · [Narrow](narrow.png) · [Tiny tiles](tiles.png) |
| Author-coloured mail links | [Duplicate footer rows](newsletter-footer-before.png) | [Footer](footer.png) · [Tab focus](tab.png) · [Pointer hover](hover.png) · [Keyboard and mouse clip](links.mp4) |
| Continue in Simple view | [Continuation row](almanac-row-before.png) · [Landing](almanac-landed-before.png) · [Clip](almanac-before.mp4) | [Continuation row](almanac-row.png) · [Light theme](almanac-light-row.png) · [Landing](almanac-landed.png) · [Frames](almanac-frames.png) · [Clip](almanac.mp4) |

A virtual pointer click on “View in browser” passed the [demo destination](opened-url.txt) to a local launcher stub.

The outgoing almanac snapshot ends at the faded “034 · New ramp” heading. The new Simple view resumes at 034. The baseline landed at 035. The continuation key frame keeps the snapshot visible while the reader prepares Simple view.

The contact sheet reads left to right, then top to bottom. The first panel is the resting row. The second panel is the first recorded frame after `w`. Panels 3–8 keep the outgoing snapshot on screen, panel 9 shows it fading, and panels 10–12 show Simple view. The recorder's larger gap between panels 9 and 10 coincides with the first native paint on the CPU renderer.

The key frame used about 99.8% less UI-thread CPU in the debug VM replay. Wall time varied with shared VM contention, and the first native paint was expensive on the CPU renderer. The 8 ms release budget still needs a check on real GPU hardware.

The wide-layout design comparison has its own [WebKit prototype captures](../335). The follow-up is [#351](https://github.com/predmore/fell/issues/351).
