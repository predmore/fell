# Final #111 acceptance on main

Captured at `94652061` with #520, #521, #522 and #525 merged. [Previous 9.3/10 full run](https://github.com/predmore/fell/tree/40338f3f2517af57fd4fd839cc232804511d217d/111/final-acceptance/recheck)

- `matrix` has personal native HTML, the Web newsletter, blocked images, and folded Outlook history with Tokyo Night and Catppuccin Latte at 1280×900, plus Tokyo Night at 490×900. The narrow newsletter is scaled Web with a Simple view action. `tall` shows the oversized Simple-view newsletter reaching its footer.
- `keyboard` covers link focus and mismatch warnings, history folding, `w`, `i`, `I`, revoke, and saved renderer and consent preferences after restart. `mouse` shows the hover destination, full image description and exact URL passed to the fixture opener.
- `focus` and `focus-light` show the first search preview, its image banner, both Enter presses, and the shortcut fade. `motion` records the blocked renderer swap and a delayed image arrival.
- `cold-dark`, `cold-light`, and `cold-narrow` open a saved Web message with image consent. The first body frame includes readable stored text and Loading/Revoke. Each fixture logs one map request. The 490 px greeting sits at y=301 px through the pane entrance. The sender header reaches y=130 from y=176 without reversing in all three recordings. The settled screenshots come from the end of the clips.
- `handoff-dark`, `handoff-light`, and `handoff-narrow` test `w` with the native map already loaded. The map never disappears, and its top edge moves 1 px. See `map-alignment.txt`.
- `table`, `table-light`, and `table-narrow` show the grid as it opens. Its edge is 8 px inside the card outline at each width.
- `web-anchor` records a delayed offscreen image and paging back to the same reading line. See `web-anchor/alignment.txt`.

Transition recordings use a 5× UI motion clock. The fixture uses an isolated image host and a demo-only verified-sender hook. The exact main tree passes the inbox-path render corpus test in `corpus.log`. GPU timing stays in #83.
