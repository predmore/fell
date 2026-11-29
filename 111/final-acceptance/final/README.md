# HTML reader acceptance on main

Captured at `296f2c00fd03b550f52ab8bb61ebc3a3a9d1e90e`, with #489, #490, #493 and #485 on main.

- `matrix` has the personal HTML reply, newsletter, blocked images and folded Outlook conversation. Tokyo Night and Catppuccin Latte use 1280×900. The narrow Tokyo Night window uses 490×900 and shows the scaled Web newsletter with a Simple view action. The tall sample shows Simple view itself.
- `keyboard` records `w`, `i`, `I`, `q`, Tab and Shift-Tab, including the mismatch warning, revoke, and the sender preferences checked after restart. The cold Web recording follows the placeholder to the painted message.
- `focus` and `focus-light` record typing the search and pressing Enter twice, from before the first result through reader focus. `motion` records the `w` swap and the `i` image arrival. These recordings and the cold Web replay use a 5× slowed animation clock.
- `table` shows the personal reply opening at the slowed clock, with dark and light crops of the table edge from the settled matrix.
- `mouse` shows the link target, image-description tooltip, and click-to-load result. The click log records the exact URL passed to the opener.
- `tall` shows the oversized Simple-view newsletter reaching its footer. `web-anchor` follows a delayed image growing above the viewport and then pages back to the same text.

The five before-consent logs record no map request. The inbox-path render corpus test passed in the workspace run at #493's reviewed head, whose source tree is identical to this squash merge. GPU timing is tracked in #83.
