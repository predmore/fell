# Native heading rhythm in the web view (#956, #963)

In HTML mail without its own colours, web-view headings now take the native reader's sizes (20, 18 and 16 px) and spacing. That means 1 em above and 0.35 em below, nothing below a heading that ends what shows, and nothing above a heading that opens the mail.

The before screenshots run `origin/main` at `50d31410`. The after screenshots run the `fix/956-web-heading-gaps` branch rebased on it. The theme is Tokyo Night. The fixture preview window draws on a neutral grey.

- **Fixture shots:** captured at `e4c605c4`.
- **Cabin and author-style shots:** captured at `e4c605c4`.
- **Heading-level, opening-heading and load-recording supplements:** captured at `b203ddfe`.

The final head is `ad104708`. The commits after each capture change only the height estimate and the opening-heading rule for cases none of these shots contain: a heading after bare text at the top of the body, and form wrappers.

- **Fixture:** `fell --fixture native-wrapping-headings` opens the native reader, and `w` switches to the web view.
- **Cabin shots:** a throwaway, uncommitted demo patch ([cabin-patch.py](cabin-patch.py)) adds two `h2` headings to Ada's colourless Gmail reply in “Cabin weekend”. The keys are `/Cabin weekend Enter Alt-l j w`.
- **Heading-level and opening-heading shots:** a second throwaway patch ([levels-patch.py](levels-patch.py), script [levels.zsh](levels.zsh)) does two things.
  - Ada's reply opens with an `h1` inside Gmail's `<div dir="ltr">` and carries `h3` to `h6`.
  - Priya's Outlook message in “Venue for the launch” opens with an `h1` as the body's first element. Its keys are `/Two options Enter Alt-l`, then `w`.
- **Newsletter:** the Silt & Spindle bulletin has its own colours and gets no reader stylesheet. Its card is pixel-identical before and after; only the clock in the header differs.
- **Native fixture shots:** byte-identical before and after. The native reader now reads its sizes from the shared constant, and paints exactly what it did before.

| State | 1440 × 900 | 760 × 900 |
| --- | --- | --- |
| Fixture, web view | [Before](before/1440-web.png) · [After](after/1440-web.png) | [Before](before/760-web.png) · [After](after/760-web.png) |
| Fixture, native reader | [Before](before/1440-native.png) · [After](after/1440-native.png) | [Before](before/760-native.png) · [After](after/760-native.png) |
| Cabin reply with two `h2`, web view | [Before](before/1440-cabin-web-supplement.png) · [After](after/1440-cabin-web-supplement.png) | [Before](before/760-cabin-web-supplement.png) · [After](after/760-cabin-web-supplement.png) |
| Cabin reply opening with `h1` in Gmail's wrapper, then `h3`–`h6`, web view | [Before](before/1440-levels-web-supplement.png) · [After](after/1440-levels-web-supplement.png) | [Before](before/760-levels-web-supplement.png) · [After](after/760-levels-web-supplement.png) |
| The same, native reader | [Before](before/1440-levels-native-supplement.png) · [After](after/1440-levels-native-supplement.png) | [Before](before/760-levels-native-supplement.png) · [After](after/760-levels-native-supplement.png) |
| Venue message opening with `h1` as the body's first element, web view | [Before](before/1440-opening-web-supplement.png) · [After](after/1440-opening-web-supplement.png) | [Before](before/760-opening-web-supplement.png) · [After](after/760-opening-web-supplement.png) |
| The same, native reader | [Before](before/1440-opening-native-supplement.png) · [After](after/1440-opening-native-supplement.png) | [Before](before/760-opening-native-supplement.png) · [After](after/760-opening-native-supplement.png) |
| The Silt & Spindle bulletin | [Before](before/1440-newsletter.png) · [After](after/1440-newsletter.png) | [Before](before/760-newsletter.png) · [After](after/760-newsletter.png) |

After only, at 1440 × 900:

- **Native cabin reply:** the cabin reply with two `h2` in the native reader. [After](after/1440-cabin-native-supplement.png).
- **The sender's own style wins:** “Getting there” carries `style="margin:32px 0 0;font-size:26px"`, so it is 26 px with 32 px above and nothing below. [After](after/1440-cabin-web-author-style-supplement.png).
- **Web view loading with no jump:** the [recording](after/1440-web-load-supplement.mp4) and its [frame strip](after/1440-web-load-frames-supplement.png). In “Venue for the launch”, `w` switches Priya's first message from the native reader to the web view. The rule above the “me” row below it is at y = 387 in frames 1–5 (0–1.97 s). It eases to 366 (frame 6, 2.02 s) and 356 (frame 7, 2.06 s) as the native reader's two wrapped lines become one web line. It then holds at 355 through frame 12 (2.29 s, the last change in the 6 s recording). The top of the message's heading stays at y = 239–240 throughout. The recording writes a frame only when the screen changes, so nothing moved after 2.29 s.

[Capture script](capture.zsh), [cabin script](cabin.zsh), [recording script](record.zsh) and [screenshot hashes](SHA256SUMS).
