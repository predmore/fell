# Vim compose registers

The private Wayland session uses synthetic text in the demo mailbox. The selection is shown before and after in Tokyo Night, in Catppuccin Latte and in a narrow tile. The keyboard recording shows a characterwise selection, linewise yank and delete, puts in both directions, dot-repeat and the explicit clipboard and primary selections. The second recording shows visual line mode, the unsupported-register message and Escape canceling a register prefix.

The independent Vim 9.1 probes ran with `vim -u NONE`. They include multi-line characterwise puts, linewise cursor placement, visual replacement and its dot-repeat, counts, blank lines and the black-hole register.

For the stalled-owner fixture, a foreground `wl-copy` process was paused in the isolated Wayland session. The internal `x` and `p` sequence changes `abc` to `bac` while the owner is still paused. For the large-selection fixture, a 5 MiB text selection was set before a yank. After switching focus away from and back to Compose, the default put uses the yanked line. The clipboard newline fixture shows that a characterwise yank ending in a newline retains its type through `"+`.
