# Thread structure in Fell

The demo fixture is **Q1 offsite: venue, budget and agenda**. The before images come from the original UX round 2 baseline with the realistic fixtures. For each after capture, I opened the Inbox row by its subject and checked the reader title. The after captures include the reader layout from #932 and the filtered history from #936. When the earlier-messages row has focus, the reply field fades with its label and shortcuts, and the viewport keeps its height. The top shows the oldest visible rows. The bottom shows Priya’s reply and both attachments.

| Layout | Before | After |
| --- | --- | --- |
| Tokyo Night, 1440 × 900 | [Top](before/1440-thread12-top.png) · [Bottom](before/1440-thread12-bottom.png) | [Top](after/1440-thread12-top.png) · [Bottom](after/1440-thread12-bottom.png) |
| Tokyo Night, 1920 × 1080 | [Top](before/1920-thread12-top.png) · [Bottom](before/1920-thread12-bottom.png) | [Top](after/1920-thread12-top.png) · [Bottom](after/1920-thread12-bottom.png) |
| Tokyo Night, 760 × 900 | [Top](before/760-thread12-top.png) · [Bottom](before/760-thread12-bottom.png) | [Top](after/760-thread12-top.png) · [Bottom](after/760-thread12-bottom.png) |
| Catppuccin Latte, 1440 × 900 | [Top](before/1440-latte-thread12-top.png) · [Bottom](before/1440-latte-thread12-bottom.png) | [Top](after/1440-latte-thread12-top.png) · [Bottom](after/1440-latte-thread12-bottom.png) |

- [Earlier messages selected](after/1440-fold-selected.png) and [opened with Enter](after/1440-fold-enter.png).
- [One message expanded with za](after/1440-one-expanded.png), [all expanded with zR](after/1440-zR.png), and [only the newest expanded with zM](after/1440-zM.png).
- The [`z` which-key menu](after/1440-which-key.png) and [`Space z` which-key menu](after/1440-leader-which-key.png).
- [Paperclip on a collapsed message](after/1440-attachment-collapsed.png) and [participant count at 480 px](after/480-thread12-participants.png).
- [Keyboard recording](after/1440-fold-keys.mp4) with `j`, `k`, `Enter`, `za`, `zR`, and `zM` at normal speed.
- [Full-width keyboard recording](after/1440-window-keys.mp4) shows `Ctrl-w |` and `Ctrl-w =` with Control held or released. See the [window which-key menu](after/1440-window-which-key.png) and the full-width reader at [1440 px](after/1440-full-width.png) and [1920 px](after/1920-full-width.png).
- [Frame strip](after/1440-expand-frames.png) of `Enter` revealing earlier rows. This capture extends the fold duration tenfold using a temporary local change. The selected row stays at the same viewport height as Ruben’s header replaces the earlier-messages label.

- [1440 px verification after rebasing](after/1440-thread12-post-rebase.png) on `cdc3112b`. The reader shows both the earlier-messages row and the quoted-history fold.

[SHA-256 manifest](SHA256SUMS)
