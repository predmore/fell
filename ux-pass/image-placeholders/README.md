# Fell image placeholders

Part of [#900](https://github.com/predmore/fell/issues/900). Captures use the offline demo in an isolated Sway session. The before build is `e6c731cb454e9a459e3ea660648702527919129d` from `origin/main`.

| Message | Tokyo Night 1440×900 | Catppuccin Latte 1440×900 | Tokyo Night 760×900 |
| --- | --- | --- | --- |
| Cabin weekend, native | [Before](before/dark-cabin.png) · [After](after/dark-cabin.png) | [Before](before/light-cabin.png) · [After](after/light-cabin.png) | [Before](before/narrow-cabin.png) · [After](after/narrow-cabin.png) |
| Northpine Outfitters, HTML paper | [Before](before/dark-northpine.png) · [After](after/dark-northpine.png) | [Before](before/light-northpine.png) · [After](after/light-northpine.png) | [Before](before/narrow-northpine.png) · [After](after/narrow-northpine.png) |

- Cabin weekend opens from `/cabin`. The second message has a reserved map. At 280 px, `Tab` reaches the booking link, then the clipped map description. Compare the [before](before/dark-clipped-description.png) and [after](after/dark-clipped-description.png) popups or see the [keyboard recording](after/clipped-description.mp4) and its [frame strip](clipped-description-frames.png).
- Northpine opens as the first Inbox conversation. The white paper comes from the email's CSS. Fell's generated placeholders sit inside it.
- `i` exercises the unavailable-image state in [Cabin weekend](after/dark-cabin-after-i.png) and [Northpine](after/dark-northpine-after-i.png). The demo's remote URLs have no offline raster data. Native and WebKit tests separately exercise the loaded image with local pixels.
