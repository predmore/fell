# Settings values cross-fade in place, issue 412

Fell's demo ran in a private headless Sway display in the OrbStack VM at 1440 × 900 with Tokyo Night. Both captures come from a throwaway build that maps real elapsed time to one tenth in `Clock::now` and `Clock::frame`. Every recorded frame is shown in order, with red gutters between frames.

- Before, on #434: Pane split 36 → 34 %. The value pill goes blank mid-change. [Strip](x412-before-split.png) · [MP4](before-slow-split.mp4)
- After: Density Comfortable → Spacious. The new value arrives from 40 % over the old one, and no frame is empty. [Strip](x412-after-density.png)
- After, more changes: Spacious → Compact → Spacious, with the Density row at the top of each tile. The CPU recorder caught fewer frames here. [Strip](x412-after-all.png) · [MP4](x412-after.mp4)

An independent Opus 5.5 UX judge scored it **9/10**.
