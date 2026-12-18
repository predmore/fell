# Native heading rhythm in the web view (#956, #963)

In HTML mail without its own colours, web-view headings now take the native reader's sizes (20, 18 and 16 px) and spacing (1 em above, 0.35 em below).

The before screenshots run `origin/main` at `50d31410`. The after screenshots run the `fix/956-web-heading-gaps` branch at `e4c605c4`, rebased on it. The later commit `d3c9cb58` changes only the height estimate, for headings in a zero-size wrapper and for sender font sizes the estimate can't read; neither appears in these screenshots. The theme is Tokyo Night. The fixture preview window draws on a neutral grey.

- **Fixture:** `fell --fixture native-wrapping-headings` opens the native reader, and `w` switches to the web view.
- **Cabin shots:** these come from a throwaway, uncommitted demo patch ([cabin-patch.py](cabin-patch.py)) that adds two `h2` headings to Ada's colourless Gmail reply in “Cabin weekend”, so the change shows inside a conversation. The keys are `/Cabin weekend Enter Alt-l j w`.
- **Newsletter:** the Silt & Spindle bulletin has its own colours and gets no reader stylesheet. Its card is pixel-identical before and after; only the clock in the header differs.
- **Native shots:** byte-identical before and after. The native reader now reads its sizes from the shared constant, and paints exactly what it did before.

| State | 1440 × 900 | 760 × 900 |
| --- | --- | --- |
| Fixture, web view | [Before](before/1440-web.png) · [After](after/1440-web.png) | [Before](before/760-web.png) · [After](after/760-web.png) |
| Fixture, native reader | [Before](before/1440-native.png) · [After](after/1440-native.png) | [Before](before/760-native.png) · [After](after/760-native.png) |
| Cabin reply with headings, web view | [Before](before/1440-cabin-web-supplement.png) · [After](after/1440-cabin-web-supplement.png) | [Before](before/760-cabin-web-supplement.png) · [After](after/760-cabin-web-supplement.png) |
| The Silt & Spindle bulletin | [Before](before/1440-newsletter.png) · [After](after/1440-newsletter.png) | [Before](before/760-newsletter.png) · [After](after/760-newsletter.png) |

After only, at 1440 × 900:

- The same cabin reply in the native reader: [After](after/1440-cabin-native-supplement.png).
- The sender's own style wins. “Getting there” carries `style="margin:32px 0 0;font-size:26px"`, so it is 26 px with 32 px above and nothing below: [After](after/1440-cabin-web-author-style-supplement.png).

[Capture script](capture.zsh), [cabin script](cabin.zsh) and [screenshot hashes](SHA256SUMS).
