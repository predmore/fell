# Native reader position during grouped image growth

Search for `headlamp` and open the incoming Cabin weekend reply. Page down until the viewport starts inside the caption, table, list or open history. Press `i` to load an undimensioned map above the visible text. The isolated fixture server delays the response for 2.2 seconds. The recordings use a one-fifth motion clock.

| Group | Baseline marker before → after | Candidate marker before → after |
| --- | ---: | ---: |
| Caption | 173 → 471 px | 173 → 173 px |
| Two-column table | 560 → 730 px | 560 → 560 px |
| List | 239 → 537 px | 239 → 239 px |
| Fine print inside open history | 324 → 626 px | 324 → 324 px |

The marker is number 24 in each group. It also stayed at y=173 in the light-theme caption and the 490 px narrow caption. The reader crop in the candidate was pixel-identical before the key, during the hold, and after the map arrived in all six samples. Each directory includes the before-key request log and the response.

The baseline uses #450 anchors with the offscreen status notice suppressed. The caption places the image and text in one paragraph, so the text moves inside a single native block on the baseline. The candidate follows the measured text element in that paragraph and the measured descendants of tables, lists and history.

The four GPUI regressions failed by 38–42 px at the first growth step on main. On the candidate they pass a 1 px limit at all four steps. Captures were made at `88966c50`. The feature diff is identical after rebasing onto main at `e1429532`.

## Independent UX review

- Round 1, 8/10. The text stayed still in every capture, but the image was above the viewport, so its rendering was unverified.
- Round 2, 9/10. The four `*-dark-loaded` samples show the decoded map in each group and the reader after paging back down. The caption recording shows `Ctrl-u` and `Ctrl-d` after the image arrives, with continuous marker text and no jump. All four samples held the marker to 0 px during the load.
