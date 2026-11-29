# Compose caret and which-key

The updated captures are from the running verification build 6c8919d2ef4e on a loopback account. Tokyo Night is shown at 960×780 and Catppuccin Latte at 430×760.

## Caret

[The pixel comparison](390-caret-comparison.png) shows the baseline on the left and the updated app on the right. The first four rows show an indented list and the last four show a quote. Each set moves the caret off the line, over `i`, over `W` and farther along. In the updated app the pixels in the same text suffix match within each four-row set. The baseline predates #373's quote prefix alignment, which accounts for part of the earlier difference when the quote gains focus.

See the [caret recording](after-390-caret.mp4) and [narrow light capture](after-390-quote-light-narrow.png).

## Which-key

The [old panel after Space m](before-391-mail-light-narrow.png) lists all groups. In the [updated recording](after-391-which-key.mp4), Space opens the root, m shows Mail, Backspace returns to the root, a shows Agent and Escape dismisses the popup. The [frame strip](391-which-key-frames.png) covers that sequence. The [dark preview capture](after-391-preview-dark-narrow.png) shows the Compose group inside the HTML preview.

Opus scored #390 and #391 9/10 in round 1.
