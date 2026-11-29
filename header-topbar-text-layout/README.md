# Fell header and conversation layout

The captures use a synthetic mailbox in isolated Sway. Every size is in logical pixels. The baseline build is `171b869`. Both builds use the same synthetic account and message data. The final folder transition runs for 120 ms. The final MP4s and final frame strips use the standard clock. The supplemental updated frame strips use the round-two build at 1/10 speed with the same 540 px folder transition. The contact sheets show paint order and read left to right, then top to bottom.

## Tokyo Night layout matrix

| Window width | Inbox before | Inbox after | Reader before | Reader after |
| ---: | --- | --- | --- | --- |
| 360 | [Before](before/inbox-360.png) | [After](after/inbox-360.png) | [Before](before/reader-360.png) | [After](after/reader-360.png) |
| 420 | [Before](before/inbox-420.png) | [After](after/inbox-420.png) | [Before](before/reader-420.png) | [After](after/reader-420.png) |
| 460 | [Before](before/inbox-460.png) | [After](after/inbox-460.png) | [Before](before/reader-460.png) | [After](after/reader-460.png) |
| 500 | [Before](before/inbox-500.png) | [After](after/inbox-500.png) | [Before](before/reader-500.png) | [After](after/reader-500.png) |
| 560 | [Before](before/inbox-560.png) | [After](after/inbox-560.png) | [Before](before/reader-560.png) | [After](after/reader-560.png) |
| 760 | [Before](before/inbox-760.png) | [After](after/inbox-760.png) | [Before](before/reader-760.png) | [After](after/reader-760.png) |
| 1000 | [Before](before/inbox-1000.png) | [After](after/inbox-1000.png) | [Before](before/reader-1000.png) | [After](after/reader-1000.png) |
| 1500 | [Before](before/inbox-1500.png) | [After](after/inbox-1500.png) | [Before](before/reader-1500.png) | [After](after/reader-1500.png) |

At 420 px, the Bridge folder title shows the whole `Observatory` leaf. The URL in the reader breaks after the slash before `section-four`. At 1000 px, the Ada row in the narrow list shows `Ops` before `+2`. At 1500 px, the border and date share the right edge of the 616 px message card at 15 px. At 18 px, the same card measures 736 px. The compact-date sample at 560 px leaves room for the full sender name and the address domain. Folder names stay visible beside the recipient line.

[560 px address before](before/reader-560-address.png) · [560 px address after](after/reader-560-address.png) · [18 px reader before](before/reader-1500-font-18.png) · [18 px reader after](after/reader-1500-font-18.png)

[Bridge before](before/bridge-420.png) · [Bridge after](after/bridge-420.png) · [Catppuccin Latte inbox before](before/inbox-light-500.png) · [Catppuccin Latte inbox after](after/inbox-light-500.png) · [Catppuccin Latte reader before](before/reader-light-1500.png) · [Catppuccin Latte reader after](after/reader-light-1500.png)

[Expanded recipients with a folder caption](after/recipient-folders-open-540.png)

The five-column table uses the wider pane while the card and prose keep the 40 em measure. [Wide table at 1500 px](after/wide-table-1500.png)

The preformatted block spans the wider pane. In this VM, both builds wrap its text early when the code font falls back. [Baseline](before/wide-code-1500.png) · [Updated](after/wide-code-1500.png) · [Follow-up #378](https://github.com/predmore/fell/issues/378)

## Keyboard folder switch at 540 px

The recordings use `gs` for Sent and `gi` for Inbox. The account name stays visible while the fitted email appears in Sent and fades out on return. The folder title, unread count, and rows hand off together.

| Theme | Before | After |
| --- | --- | --- |
| Tokyo Night | [MP4](before/folder-switch-dark.mp4) · [Sent frames](before/folder-switch-dark-frames-1.png) | [MP4](after/folder-switch-dark.mp4) · [Sent frames](slow/folder-switch-dark-frames-1.png) · [Inbox frames](slow/folder-switch-dark-frames-2.png) |
| Catppuccin Latte | [MP4](before/folder-switch-light.mp4) · [Frames](before/folder-switch-light-frames-1.png) | [MP4](after/folder-switch-light.mp4) · [Sent frames](slow/folder-switch-light-frames-1.png) · [Inbox frames](slow/folder-switch-light-frames-2.png) |

Frames extracted from the final build show the same handoff with the standard clock. [Dark Sent](final-frames/dark-sent.png) · [Dark Inbox](final-frames/dark-inbox.png) · [Light Sent](final-frames/light-sent.png) · [Light Inbox](final-frames/light-inbox.png)

## UI-thread CPU comparison

Five repetitions per build at 540 px replayed `gg`, `o`, `Esc`, `gs`, and `gi` against the same seeded mailbox. These are development builds in the software-rendered VM, with the build queues paused and active slots drained. `FELL_FRAME_LOG` records UI-thread CPU time through paint. These measurements exclude display presentation.

| Sample | Median baseline CPU (ms) | Median updated CPU (ms) |
| --- | ---: | ---: |
| First keyed frame on `o` | 32.78 | 31.26 |
| First keyed frame on `Esc` | 18.19 | 17.11 |
| First keyed frame on `gs` | 6.60 | 6.38 |
| First keyed frame on `gi` | 3.50 | 4.54 |
| All animated frames in the replay (167 before, 159 after) | 5.21 | 5.15 |

The keyed samples include UI-thread work on the first logged frame after the key. The animated-frame comparison includes opening and closing the reader as well as folder switches. [Baseline CPU log](frame-cpu-before.jsonl) · [Updated CPU log](frame-cpu-after.jsonl)
