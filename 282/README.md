# Density and pane split controls for issue 282

Fell's demo ran in a private headless Sway display in the OrbStack VM, at 1440 × 900 unless noted. The dark set uses Tokyo Night and the light set Catppuccin Latte. The VM renders on the CPU, so the real-speed recording has a low frame rate. Judge the motion from the slowed strips, which come from a throwaway build that maps real elapsed time to one tenth in `Clock::now` and `Clock::frame`. Keys were sent with `fell-dev keys`. The divider drag and the chevron clicks used a small wlr virtual-pointer client, [tools/vptr.py](tools/vptr.py), driven by [tools/flow.sh](tools/flow.sh).

## Stills

| | Tokyo Night | Catppuccin Latte | Narrow (760 px) |
| --- | --- | --- | --- |
| Main, list | [Dark](before-list-dark.png) | [Light](before-list-light.png) | [Narrow](before-list-narrow.png) |
| Main, Appearance | [Dark](before-appearance-dark.png) | | |
| Compact | [Dark](after-list-compact-dark.png) | [Light](after-list-compact-light.png) | [Narrow](after-list-narrow-compact-dark.png) |
| Comfortable (default) | [Dark](after-list-comfortable-dark.png) | | [Narrow](after-list-narrow-dark.png) |
| Spacious | [Dark](after-list-spacious-dark.png) | [Light](after-list-spacious-light.png) | |
| Appearance, Density row | [Dark](after-appearance-density-dark.png) | [Light](after-appearance-density-light.png) | |
| Appearance, Pane split row | [Dark](after-appearance-split-dark.png) | [Light](after-appearance-split-light.png) | [Narrow note](r2-appearance-narrow-split-note-dark.png) |

Discovery: [`Space t` which-key](r2-whichkey-toggles-dark.png) · [palette "density"](r2-palette-density-dark.png) · [palette "pane split"](r2-palette-pane-split-dark.png) · [the entry opens its row](r2-palette-opens-pane-split-row-dark.png).

## Recording

[r3-flow.mp4](r3-flow.mp4), as 2 fps contact sheets: [1](r3-sheet-1.png) · [2](r3-sheet-2.png) · [3](r3-sheet-3.png). It shows `Space t d` three times (Spacious, Compact, Comfortable, with the status toast). Then Settings › Appearance: Density `h h l l`, Pane split `h h l l`, clicks on ‹ ‹ › ›. Finally, close, drag the divider 120 px right, and reopen Settings, which reads 47 %.

## Slowed transitions (1/10)

Every recorded frame in order, with red gutters between frames.

- Density from the top of the list (the list stays at the top): [to Spacious](slow-density-spacious-strip.png) · [to Compact](slow-density-compact-strip.png) · [to Comfortable](slow-density-comfortable-strip.png) · [MP4](slow-transitions.mp4)
- Density with the selection mid-viewport (the selected row keeps its place): [to Spacious](slow-anchor-mid-spacious.png) · [to Compact](slow-anchor-mid-compact.png) · [to Comfortable](slow-anchor-mid-comfortable.png) · [MP4](slow-anchor.mp4)
- Density at the end of the list (the last row stays at the bottom): [to Compact](slow-anchor-end-compact.png) · [to Comfortable](slow-anchor-end-comfortable.png) · [to Spacious](slow-anchor-end-spacious.png) · [MP4](slow-anchor-end.mp4)
- Pane split 38 → 36 %: [full window](slow-split-strip.png) · [divider crop](slow-split-divider-strip.png) · [MP4](slow-split.mp4)

## Reviews

Independent Opus 5.5 UX judges scored round 1 **9/10** and round 2 **9/10**. Round 1 asked for the docs wording of the top-of-list rule and for which-key and palette evidence. Round 2 asked for the mid-list and end-of-list strips above. The Settings value swap fading through an empty frame predates this change and is tracked in [#412](https://github.com/predmore/fell/issues/412).
