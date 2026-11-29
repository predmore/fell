# Two-column rounding slack

The captures show the stock “Row height for the inbox” demo before and after the allocation fix. The table crops compare pixel-for-pixel in both 1280×900 themes and at 490×900. The keyboard clips open the conversation after searching for its subject, with a 5× slowed motion clock. The separate two-column regression asserts the edge case directly: at 235 px, the second column receives 123.33 px, up from 122.63 px, against a measured one-line threshold of 123 px.

| Theme and width | Before | After |
| --- | --- | --- |
| Tokyo Night, 1280 px | [Screenshot](dark/before.png) · [Frames](dark/before-frames.png) · [Recording](dark/before.mp4) | [Screenshot](dark/after.png) · [Frames](dark/after-frames.png) · [Recording](dark/after.mp4) |
| Catppuccin Latte, 1280 px | [Screenshot](light/before.png) · [Frames](light/before-frames.png) · [Recording](light/before.mp4) | [Screenshot](light/after.png) · [Frames](light/after-frames.png) · [Recording](light/after.mp4) |
| Tokyo Night, 490 px | [Screenshot](narrow/before.png) · [Frames](narrow/before-frames.png) · [Recording](narrow/before.mp4) | [Screenshot](narrow/after.png) · [Frames](narrow/after-frames.png) · [Recording](narrow/after.mp4) |
