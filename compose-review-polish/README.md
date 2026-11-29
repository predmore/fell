# Compose review polish

The baseline is main at 171b869. The app is running in headless Sway with a synthetic loopback IMAP account. The dark theme is Tokyo Night and the light theme is Catppuccin Latte.

- The stock-theme before and after shots show the edit bar and two pending edits, one in a Markdown list and one in a quote.
- The narrow editor and preview show the status bar and the panel's 12 px inset. The preview-close capture shows the editor mode without an extra label.
- The follow-up QA screenshots show edit 2 before closing and after reopening with `Space a r`. The caret is back on the same line.
- The keep status at 460 px shows the action and undo as complete parts of the status.
- The font screenshot uses a 15 pt GTK setting, which resolves to 20 logical px in Fell.
- The MP4 and frame sheet show moving between edits, closing and reopening review, toggling the preview, and keeping the edits.

## Final captures

Opus scored the rounds 8/10, 8.5/10, and 9/10.

- `round3-compose-dark.png` and `round3-compose-light.png` show the same two edits in both stock themes. The status acknowledges the arriving edits and clears after the first key.
- The 430 px captures show the intact help popup, an even preview inset, and help painted above the preview.
- `round3-compose-reopen.mp4` records the second edit, `:q`, the inbox, and `Space a r` reopening edit 2. The adjacent inbox and reopened screenshots capture the two windows in sequence.
