# HTML keyword matching in a cached mailbox

Fell opens two copies of the same offline demo mailbox. The message has a heading reading “Quasar” and a following paragraph reading “Junction report”. Both profiles have the original HTML and canonical body text.

The before profiles retain the old keyword index, where the heading and paragraph start formed the token `quasarjunction`. The after profiles let the background migration run. Searching for `quasar` then finds “Night survey” and highlights the heading word in the excerpt.

These captures use review revision `e5acca7`. The final decoder also preserves hidden preheader terms and produces the same search result for this fixture, as verified by its focused tests.

| Layout | Before | After |
| --- | --- | --- |
| Tokyo Night, 1200 px | [Screenshot](dark-before.png) | [Screenshot](dark-after.png) |
| Catppuccin Latte, 1200 px | [Screenshot](light-before.png) | [Screenshot](light-after.png) |
| Tokyo Night, 520 px | [Screenshot](narrow-before.png) | [Screenshot](narrow-after.png) |

[Search keyboard recording](search.mp4)
