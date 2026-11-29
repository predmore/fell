# One Web map request through cold search-to-reader handoff

Candidate at `9b55a263` includes #520 and #521. The 5× motion clips use Tokyo Night and Catppuccin Latte at 1280×900, plus Tokyo Night at 490×900.

[With the old request lifetime](https://github.com/predmore/fell/tree/c01177b6cea11c0e51bee8ae17c5bfd25fe6f210/111/final-acceptance/cold-consented-text), search refresh cancelled the current thread's consented 600 px render and restarted the same key. Each wide clip logged two map requests.

The candidate logs one successful map request in every profile. The wide traces show a single allowed start. The text remains readable through both Enter presses and the final raster shows the map. The test fails before the fix when the request is cancelled on the same-thread refresh. It passes with the fix and confirms that leaving the thread still cancels the request.

The narrow clip still briefly shows the initial native fallback before the loading body arrives. `cold-narrow/initial-preview-detail.png` records that separate transition.
