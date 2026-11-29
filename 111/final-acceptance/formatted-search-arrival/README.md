# Formatted search preview arrival

Part of #111. Before is the merged-main acceptance capture at `296f2c00`.
After is the candidate at `ee5d30014edae5d54656070959484f2e0d95fbd6`.
The clips use the same fixture and 5× slowed UI motion. Frame numbers are
local to each clip. Align the clips at the first visible frame of the new
message.

| Profile | Before | After |
| --- | --- | --- |
| Tokyo Night, 1280 px | Frames 42–44 paint stored plain text. Frame 45 adds the banner and moves the greeting down 38 px. | Frame 29 already paints the banner, formatted list, and emphasis. The greeting stays in place as the preview fades in. |
| Catppuccin Latte, 1280 px | Frames 43–44 paint stored plain text. Frame 45 adds the banner and moves the greeting down. | Frame 44 includes the banner and formatted body. |
| Tokyo Night table, 1280 px | Frames 57–59 paint a pipe-delimited table and a raw quote attribution. Frame 60 paints the formatted grid and folded quote. | Frame 69 paints the formatted grid and folded quote from first appearance. |
| Tokyo Night table, 490 px | | Frame 104 first opens the reader with the table already wrapped into its columns. |

Each profile includes the recording and a frame strip around the first visible body.
The image fixture logs contain only the server startup line.
