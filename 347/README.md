# All inboxes polish

Captured in a private headless Sway session with two seeded mailboxes. Club has Receipts and Studio has Clients. Both have Archive. The two-pane window is 1200 × 780. The narrow window is 490 × 780. Tokyo Night and Catppuccin Latte are stock Omarchy themes. The fixture is deliberately offline.

## Before

The baseline is `171b8693993d`. Club’s Inbox opens on Rehearsal schedule. From there `Space I` selects Studio’s Board notes for Friday at row 1. On `j`, Club’s name and the reader body disappear together in frame 14 of the dark recording. Enter on the filtered Clients destination gives no feedback. Dismissing account-scoped views leaves the user in the account.

[Cross-account frames](before/dark-cross-account-strip.png) · [Tokyo Night frame text](before/dark-frame-text.csv) · [Catppuccin Latte frame text](before/light-frame-text.csv)

## Entry and reader changes

In the updated view, first entry keeps Club’s Rehearsal schedule at merged row 2. The list and header crossfade while the existing conversation remains in place. Entry from Receipts starts with Booth rental receipt, then shows Board notes for Friday at its arrival opacity. Every recorded frame of that change contains just one reader subject. The slowed views first switch subjects between frames 10 and 11. At ordinary speed the reader changes on the first frame of the blend, and the incoming header is recognizable in the next frame. [Normal-speed Receipts entry](round-2/receipts-normal.mp4) · [Normal-speed frame text](round-2/receipts-normal-frame-text.csv)

[Tokyo Night entry](round-2/dark-entry-strip.png) · [Catppuccin Latte entry](round-2/light-entry-strip.png) · [490 px entry](round-2/narrow-entry-strip.png) · [Entry from Receipts](round-2/dark-folder-entry-strip.png)

With Rehearsal schedule selected, `j` moves to Studio’s Lighting plot. The Studio owner appears on the frame that selects its row. Frames 50–61 in Tokyo Night and 46–61 in Catppuccin Latte hold the previous conversation while it dims. Both show Lighting plot at frame 62. Entry samples at 60 Hz kept list ink in all four intervals (202 dark, 190 light, 178 narrow and 310 starting from Receipts). The wide samples also retained reader ink during those intervals.

[Tokyo Night row change](round-2/dark-cross-account-strip.png) · [Catppuccin Latte row change](round-2/light-cross-account-strip.png) · [Dimmed reader](round-2/dark-pending-reader.png) · [Dark frame text](round-2/dark-frame-text.csv) · [Light frame text](round-2/light-frame-text.csv)

A click on the first row during the blend selects Studio’s Board notes for Friday, with the outgoing Club conversation dimming until the new one arrives. Rehearsal schedule occupied that row in Club before the blend. [Pointer flow](round-2/pointer-entry.mp4)

## Temporary views and notices

Settings and the folder picker show Studio and keep Lighting plot selected when it is in Studio’s visible list. Search opens in Studio. Escape restores the exact merged selection. Confirming Clients opens that folder in Studio. At 490 px the unavailable Move notice fits with its guidance, and the picker’s availability note measures 5.24:1 in Tokyo Night, up from 4.50:1.

[Temporary views and return states](round-2/overlays-strip.png) · [Keyboard recording](round-2/overlays-keyboard.mp4) · [Clients folder](round-2/committed-folder.png) · [490 px Move notice](round-2/narrow-move-enter.png)

The attachment test holds the fixture’s executable confirmation for 2.2 seconds. Selecting a Club row before it arrives gives the neutral notice “Open ‘cue-sheet.sh’ again to confirm.” The label test injects a failed Club label lookup. Marks from Studio remain in the picker and the status bar says “Labels unavailable · Club.”

[Attachment confirmation after switching accounts](round-2/attachment-reselect.png) · [Attachment recording](round-2/attachment-flow.mp4) · [Partial label result](round-2/labels-partial.png)

## Capture method

The round-two captures used `36853b5`, before the final adjustment that drops the optional Move guidance when font size or window width would clip the account name. The slowed recordings use a temporary one-tenth motion clock and a 1.4-second hold when retaining an existing reader across an account change. The regular keyboard recordings use the ordinary clock and reply path. Attachment and label instrumentation was enabled only for those two captures.

The frame-text CSVs list every encoded frame with OCR for the header and subject. The edge CSVs sample at 60 Hz, so adjacent samples may repeat a compositor frame. The software compositor affects capture pacing. The measured contrast uses solid text and background pixels in the two cropped screenshots.

## Relative frame cost

A normal-speed A/B alternated the baseline and round-two builds at 1200 × 780 in Tokyo Night. The shared semaphore reported zero active builds and the quiet lock held queued builds until both runs finished. Each build supplied six warmed account-to-merged entries. The measurement used `FELL_FRAME_LOG` UI-thread CPU time over 350 ms beginning with the frame that reported the toggle. Against the baseline, the updated median frame cost was 1.15×, the median peak-frame cost was 0.77×, and the median total per entry was 1.06×. These ratios come from the software-rendered fixture.
