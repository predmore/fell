# HTML reader acceptance recheck on main

Captured at `d5310babb14ec7fb8b940c7957454101a90c257b` after #508, #511, #514 and #515 merged. [Prior 9.0 acceptance capture](https://github.com/predmore/fell/tree/496afdc6e76362fb613673a4dfe18d57b6bbe6c0/111/final-acceptance/final)

- `matrix` shows a personal HTML reply, a Web newsletter, blocked images, and folded Outlook history. Tokyo Night and Catppuccin Latte use 1280×900. Narrow Tokyo Night uses 490×900. Its newsletter is scaled Web with a Simple view action. `tall` shows an oversized message in Simple view reaching its footer.
- `keyboard` covers link focus in both directions, the mismatch warning, quote and signature folding, renderer switching, one-time and sender image consent, revoke, and saved preferences after restart. `mouse` has the link hover, placeholder description and exact URL sent to the mock opener.
- `focus` and `focus-light` include the first visible typed-search preview, both Enter presses and the shortcut reveal. The first content frame already includes the banner and formatted text. Frame indices in the detail strips start at zero.
- `motion` includes slowed `w` in both directions and a delayed `i` image arrival. `handoff-dark`, `handoff-light`, and `handoff-narrow` capture `w` after granting consent with `I`. The map remains visible through the fetch and the renderer swap, and the settled top edge moves 1 px.
- `cold-dark`, `cold-light`, and `cold-narrow` each start with a saved Web and image preference. The settled screenshots are extracted from the ends of the clips. The sender ink reaches y=130 from y=176 without reversing in all three clips. The narrow clip covers the move in fewer frames. See each `header-landing-detail.png` and `header-track.txt`.
- `table`, `table-light`, and `table-narrow` show the first paint of the table and its settled size. The right edge is x1123 inside the outline at x1131 in both wide captures, and x459 inside x467 at 490 px.
- `web-anchor` shows a delayed image loading above the viewport followed by paging back to the same text. The settled reading line stays at its original y position, and the best pixel alignment moves at most 1 px in the replay.

The designated five before-consent logs show zero remote map requests. The capture uses fixture-only hooks for the isolated local sender and 5× UI motion in the transition recordings. Real-hardware performance verification stays in #83.

The inbox-path render corpus test passed at the same main commit. See corpus.log.
