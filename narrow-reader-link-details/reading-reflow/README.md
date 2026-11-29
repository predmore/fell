# Reading-mode header fit recheck

Captured from `c6abfc89` in Fell's private Linux Sway session using the stock Tokyo Night theme. The fixture has a long sender name and address, a snooze time and a pinned message date.

- [490 px reader](narrow-490.png)
- [1000 px split](split-1000.png) and [reading mode](reading-1000.png)
- [Both directions in one recording](reflow.mp4) and [distinct transition frames](reflow-frames.png), read left to right and top to bottom

The original reflow assertion failed on 47613625 because it counted the email gap after fitting had dropped the address. The corrected test checks the fitted widths and their gaps at each step in both directions, including a case where the address gains space as the card widens. The date stays at the card's right edge in the recording.
