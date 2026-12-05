# Automatic thread list width

These captures use the realistic Inbox fixtures from [#919](https://github.com/predmore/fell/pull/919). Both sets use fixture revision `ef3bb7df`. The before images come from the round-two baseline. The after images use a fresh demo profile until the Settings and drag checks save a split.

| Scenario | Before | After |
| --- | --- | --- |
| Offsite thread, 1440 × 900, Tokyo Night | [Before](before/1440-thread12-top.png) | [After](after/1440-thread12-top.png) |
| Offsite thread, 1920 × 1080, Tokyo Night | [Before](before/1920-thread12-top.png) | [After](after/1920-thread12-top.png) |
| Offsite thread, 760 × 900, Tokyo Night | [Before](before/760-thread12-top.png) | [After](after/760-thread12-top.png) |
| Offsite thread, 1440 × 900, Catppuccin Latte | [Before](before/1440-latte-thread12-top.png) | [After](after/1440-latte-thread12-top.png) |
| Alder Reach letter, 1920 × 1080 | [Before](before/1920-personal-letter.png) | [After](after/1920-personal-letter.png) |

Open the offsite thread with `12gg Enter`, then `1gg 9 Ctrl-u`. Open the letter with `14gg Enter`. The before and after readers can have different expanded messages because reading changes which messages open automatically.

## Settings and panel checks

- [Appearance with Automatic selected](after/1920-settings-automatic.png) and [after the first wider step saves 32%](after/1920-settings-32-percent.png). Open Settings with `Space ,`, enter Appearance, move to Pane split, then press `Right` or `l`. [Keyboard recording](after/1920-settings-keys.mp4).
- [Alder Reach with the agent panel open](after/1920-agent-letter.png). Open the agent panel with `Space a p` while reading the letter. The list uses the same automatic width as the two-pane view.
- [Inbox list at 760 × 900](after/760-inbox.png). Press `Esc` from the reader to return to the full-width list.
- [Inbox after saving 32%](after/1920-thread12-saved.png) and [after dragging to 42%](after/1920-thread12-dragged.png). The isolated demo settings file stored `0.32` and then `0.42`.

At 1920, the divider moved from screen pixel 807 to 602 in both automatic layouts. The compositor adds a 2 px border, so pixel 602 corresponds to a 600 px list. At 1440, the same divider moved from 605 to 602. The 760 px reader captures have the same image checksum.

The independent UX judge passed the list and header for rubric point 3. The standalone whole-window verdict was no because the centered reader leaves larger gutters as its pane gets wider. The judge confirmed that the separate reader reanchoring addresses that gap and found no list/header regression for the other rubric points.
