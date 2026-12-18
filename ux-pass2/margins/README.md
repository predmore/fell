# Wide reader margins (part of #920)

Before: `origin/main` at `1e0c6ab5`. After: `fix/wide-reader-margins` rebased on `99bf262e` (so after shots show #949's calendar dates; before shots show "Yesterday"/relative dates). Fixture clocks differ between runs, so dates and unread counts are not comparable.

Tokyo Night at 1440 × 900, 1920 × 1080 and 760 × 900, plus one Catppuccin Latte frame at 1440. Each size starts from a fresh demo profile; rows are opened by position in that fresh Inbox (12 Q1 offsite, 14 A letter from Alder Reach, 15 The Silt & Spindle bulletin) and every image was checked by eye against its name. [`capture.sh`](capture.sh) has the exact keys; [`record.sh`](record.sh) made the motion recordings.

| State | Keys | Before | After | Side by side |
| --- | --- | --- | --- | --- |
| Offsite thread, top | open, `11gg zo gg 9 Ctrl-u` | [1440](before/1440-thread12-top.png) · [1920](before/1920-thread12-top.png) · [760](before/760-thread12-top.png) | [1440](after/1440-thread12-top.png) · [1920](after/1920-thread12-top.png) · [760](after/760-thread12-top.png) | [1440](compare/1440-thread12-top.png) · [1920](compare/1920-thread12-top.png) · [760](compare/760-thread12-top.png) |
| Offsite, Nerin Pell expanded | from top, `6gg zo` | [1440](before/1440-thread12-middle.png) · [1920](before/1920-thread12-middle.png) · [760](before/760-thread12-middle.png) | [1440](after/1440-thread12-middle.png) · [1920](after/1920-thread12-middle.png) · [760](after/760-thread12-middle.png) | [1440](compare/1440-thread12-middle.png) · [1920](compare/1920-thread12-middle.png) · [760](compare/760-thread12-middle.png) |
| A letter from Alder Reach | open | [1440](before/1440-personal-letter.png) · [1920](before/1920-personal-letter.png) · [760](before/760-personal-letter.png) | [1440](after/1440-personal-letter.png) · [1920](after/1920-personal-letter.png) · [760](after/760-personal-letter.png) | [1440](compare/1440-personal-letter.png) · [1920](compare/1920-personal-letter.png) · [760](compare/760-personal-letter.png) |
| Silt & Spindle bulletin (web view) | open, wait | [1440](before/1440-newsletter.png) · [1920](before/1920-newsletter.png) · [760](before/760-newsletter.png) | [1440](after/1440-newsletter.png) · [1920](after/1920-newsletter.png) · [760](after/760-newsletter.png) | [1440](compare/1440-newsletter.png) · [1920](compare/1920-newsletter.png) · [760](compare/760-newsletter.png) |
| Offsite beside the agent panel, 1920 | thread top, `Space a p` | [before](before/1920-thread12-agent-panel.png) | [after](after/1920-thread12-agent-panel.png) | [compare](compare/1920-thread12-agent-panel.png) |
| Offsite in full-width reading, 1920 | thread top, `Space t z` | [before](before/1920-thread12-reading.png) | [after](after/1920-thread12-reading.png) | [compare](compare/1920-thread12-reading.png) |
| Offsite top, Catppuccin Latte, 1440 | as top | [before](before/1440-latte-thread12-top.png) | [after](after/1440-latte-thread12-top.png) | [compare](compare/1440-latte-thread12-top.png) |

## Motion (1920, clock slowed to 1/10 by a throwaway uncommitted patch)

`Space t z` in, `Space t z` out, `Space a p` open, `Space a p` close. Frame strips are the top 300 px, left to right then down.

| Transition | Before | After |
| --- | --- | --- |
| Enter reading mode | [frames](before/1920-motion-enter-frames.png) | [frames](after/1920-motion-enter-frames.png) |
| Leave reading mode | [frames](before/1920-motion-exit-frames.png) | [frames](after/1920-motion-exit-frames.png) |
| Open the agent panel | [frames](before/1920-motion-panel-open-frames.png) | [frames](after/1920-motion-panel-open-frames.png) |
| Close the agent panel | [frames](before/1920-motion-panel-close-frames.png) | [frames](after/1920-motion-panel-close-frames.png) |
| Recording | [MP4](before/1920-motion.mp4) | [MP4](after/1920-motion.mp4) |
| Open the agent panel, saved 30 % split | | [frames](after/1920-split-panel-open-frames.png) |
| Close the agent panel, saved 30 % split | | [frames](after/1920-split-panel-close-frames.png) |
| Recording, saved 30 % split | | [MP4](after/1920-split-motion.mp4) |

The saved-split strips answer the review finding on #954: the list keeps its width, and the frame glides from its centred place to beside the panel and back instead of jumping by half the panel's width. [`record.sh`](record.sh) `after 0.3` reproduces them.

The VM renders on the CPU; an occasional repeated frame is the VM, not the app. [SHA-256 manifest](SHA256SUMS).
