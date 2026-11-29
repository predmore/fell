# #483: mouse Copy on Wayland before the first keypress

This was run in headless Sway with a virtual pointer and `wl-clipboard` as the other client. Before Fell started, another client owned both selections (`wl-copy old-clipboard`, `wl-copy -p old-primary`). Then, using the mouse only, I opened the Teo Marsh thread, double-clicked "Heron", right-clicked it and chose Copy.

- [`before.txt`](before.txt) (main, 996604d8): primary "old-primary", clipboard "old-clipboard". Fell showed "Copied", but both selections were ignored.
- [`after.txt`](after.txt) (patched): primary "Heron", clipboard "Heron".
- The keyboard path still works: after keys, `Ctrl-c` put "Heron" on the clipboard.
- [`gpui-patch.diff`](gpui-patch.diff) is the whole change against crates.io gpui 0.2.2.
