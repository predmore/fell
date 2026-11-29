# PR 381 review fixes

The baseline is `f48732bc`. The updated captures use the rebased PR head `d7f1cd5a`.

The snooze captures use a synthetic message with the same sender and wake time in both builds. The compact wake time appears when the full wording would crowd the sender. If neither form fits, the sender gets the room.

| Width and theme | Before | After |
| --- | --- | --- |
| 360 px, Tokyo Night | [Before](before/snooze-360.png) | [After](after/snooze-360.png) |
| 420 px, Tokyo Night | [Before](before/snooze-420.png) | [After](after/snooze-420.png) |
| 420 px, Catppuccin Latte | [Before](before/snooze-light-420.png) | [After](after/snooze-light-420.png) |
| 460 px, Tokyo Night | [Before](before/snooze-460.png) | [After](after/snooze-460.png) |
| 500 px, Tokyo Night | [Before](before/snooze-500.png) | [After](after/snooze-500.png) |
| 560 px, Tokyo Night | [Before](before/snooze-560.png) | [After](after/snooze-560.png) |
| Same weekday next week, 500 px | [Before](before/snooze-next-week-500.png) | [After](after/snooze-next-week-500.png) |

The 500 px next-week capture uses a wake time seven local calendar days out. The shorter wording keeps the calendar date when the weekday repeats.

## Scroll on folder arrival

The 540 px demo replay switches to Sent with `gs`, then returns to Inbox with `gi`. As the Inbox row reply lands, a Wayland virtual pointer sends decaying vertical finger-scroll deltas. The update settles the folder fade and passes the wheel event to the Inbox scroll handler. Both replays end at the same row. The updated frame strip shows Inbox while the gesture is still scrolling it.

[Baseline frame strip](before/fling-frames.png) · [Updated frame strip](after/fling-frames.png) · [Before replay](before/fling.mp4) · [After replay](after/fling.mp4) · [After replay settled](after/fling-final.png)
