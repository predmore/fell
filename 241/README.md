# Highlighted excerpts from cached HTML

The two builds open the same offline demo mailbox. Its HTML-only message has a heading ending in “field” followed by a paragraph beginning “The latest survey”. SQLite contains the older flattened body with `fieldThe` and the original HTML part in the body cache.

Searching for `survey` shows the excerpt in the result row and the reader's match line. The after captures show a space at the block boundary while the same word remains highlighted.

| Layout | Before | After |
| --- | --- | --- |
| Tokyo Night, 1200 px | [Screenshot](dark-before.png) | [Screenshot](dark-after.png) |
| Catppuccin Latte, 1200 px | [Screenshot](light-before.png) | [Screenshot](light-after.png) |
| Tokyo Night, 520 px | [Screenshot](narrow-before.png) | [Screenshot](narrow-after.png) |

[Search keyboard flow](search.mp4)
