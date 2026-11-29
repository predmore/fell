# Image shortcut reveal in search

Open the result for “headlamp”, commit the search with Enter, then focus the reader with Enter. The recording slows the animation clock 5× so the shortcut reveal is visible frame by frame.

The “Load images” and “Always allow” label crops are pixel-identical in uncompressed stills while typing and after reader focus. Across the dark and light recordings, the best pixel match for each label stayed at the same screen location in every frame. The shortcut chips appear gradually after the first Enter and stay visible through the second.

- `focus` uses Tokyo Night at 1280×900.
- `focus-light` uses Catppuccin Latte at 1280×900.
- `focus-reduced` uses the reduced-motion setting. Both chips appear together in one frame and both labels hold.
- `focus-compact` uses a 900×900 window with the list set to 52%. The compact “Load” and “Allow” labels are visible before and after commit. Pressing Escape returns to the inbox conversation in this fixture.

All four runs kept the image blocked and recorded zero map requests.
