# Two-column rounding slack

The captures show the stock “Row height for the inbox” demo before and after the allocation fix. The table crops compare pixel-for-pixel in both 1280×900 themes and at 490×900. The keyboard clips open the conversation after searching for its subject, with a 5× slowed motion clock. The separate two-column regression asserts the edge case directly: at 235 px, the second column receives 123.33 px, up from 122.63 px, against a measured one-line threshold of 123 px.

| Theme and width | Before | After |
| --- | --- | --- |
| Tokyo Night, 1280 px | [Screenshot](dark/before.png) · [Frames](dark/before-frames.png) · [Recording](dark/before.mp4) | [Screenshot](dark/after.png) · [Frames](dark/after-frames.png) · [Recording](dark/after.mp4) |
| Catppuccin Latte, 1280 px | [Screenshot](light/before.png) · [Frames](light/before-frames.png) · [Recording](light/before.mp4) | [Screenshot](light/after.png) · [Frames](light/after-frames.png) · [Recording](light/after.mp4) |
| Tokyo Night, 490 px | [Screenshot](narrow/before.png) · [Frames](narrow/before-frames.png) · [Recording](narrow/before.mp4) | [Screenshot](narrow/after.png) · [Frames](narrow/after-frames.png) · [Recording](narrow/after.mp4) |

## Near-fit quoted fixture

Two similar columns share a 588 px table inside a 600 px card. The patched grid keeps “Reader line spacing after opening” on one line in both wide themes, while the leading column absorbs the squeeze. Table and card edges and header-row height match before and after. At 490 px both headings keep their existing line breaks. The 5× slowed strips show the settled column widths from the first painted reader frame.

| Theme and width | Before | After |
| --- | --- | --- |
| Tokyo Night, 1280 px | [Screenshot](dark/fixture-before.png) · [Frames](dark/fixture-before-frames.png) · [Recording](dark/fixture-before.mp4) | [Screenshot](dark/fixture-after.png) · [Frames](dark/fixture-after-frames.png) · [Recording](dark/fixture-after.mp4) |
| Catppuccin Latte, 1280 px | [Screenshot](light/fixture-before.png) · [Frames](light/fixture-before-frames.png) · [Recording](light/fixture-before.mp4) | [Screenshot](light/fixture-after.png) · [Frames](light/fixture-after-frames.png) · [Recording](light/fixture-after.mp4) |
| Tokyo Night, 490 px | [Screenshot](narrow/fixture-before.png) · [Frames](narrow/fixture-before-frames.png) · [Recording](narrow/fixture-before.mp4) | [Screenshot](narrow/fixture-after.png) · [Frames](narrow/fixture-after-frames.png) · [Recording](narrow/fixture-after.mp4) |
