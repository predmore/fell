# Blocked image captions across renderer switches

Open the personal Cabin reply with the remote map blocked. Press `w` to switch to Web view, then `w` to switch back. Both captures use the slowed motion clock. The delayed fixture server sees no map request.

| Case | Native | Web | Back to native |
| --- | ---: | ---: | ---: |
| Dark 1280 px baseline, “Can't wait.” y | 605 | 663 | 605 |
| Dark 1280 px candidate | 605 | 605 | 605 |
| Light 490 px baseline | 693 | 751 | 693 |
| Light 490 px candidate | 693 | 693 | 693 |

The two candidates retain the whole “Image blocked · Map of the lake path” line in both renderers. The WebKit geometry regression also checks the native reading line and the estimated height at 432 and 530 px. Existing WebKit coverage verifies that the declared 120×80 remote placeholder still measures at its authored size.

Independent Opus UX review scored the final caption 9/10. At both widths the caption ink is the same size as native and sits 2 px lower in Web. The text around it stays in place, and the native view is pixel-identical after the round trip.
