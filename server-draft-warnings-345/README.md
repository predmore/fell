# Server draft warnings

The baseline is main at 171b869. The app is running in headless Sway with a synthetic loopback IMAP server that accepts or refuses APPEND. Tokyo Night and Catppuccin Latte are the stock themes.

- The selected-row shots compare a red draft after retries end. The updated status adds “edit to retry”.
- The dark status screenshot shows the diagnostic log chord in monospace. The narrow and light screenshots show the warning at the other measure and palette.
- The QA shots follow the same draft from red on an unchanged reopen to amber after an edit, then through confirmation.
- The recording shows the left draft row during a retry. The four detail frames show the red dot, two intermediate colours, and the amber dot. All four keep the same time and dot positions.

The server in these captures was a loopback fixture. The captures verify UI state and frame order.

## Final captures

Opus scored the rounds 8/10, 8.5/10, and 9/10.

- The dark, light, and 490 px failure shots show the red dot, the complete warning, and the log chord.
- The reopened and retrying shots have the same Attachments and status-bar positions. Light and dark shots show the matching red and amber language.
- The clean confirmation shot uses the final app build with a separate fixture account database and an accepted APPEND. The earlier recording and four color frames show the transition; timestamps are illustrative.
