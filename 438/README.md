# Move picker exit

The final captures use `bd554c3693d7` and Fell’s offline fixtures in headless Sway. The wide replays use one-twentieth motion speed. The narrow and keyboard handoff replays use one-tenth speed.

The prompt and folder choices fade over the solid picker. The surface then fades to reveal the held reader or list. The two phases share the existing 80 ms confirmed-exit duration. The remaining rows close the gaps and Undo restores both moved threads.

| Scenario | Exit frames | Settled views | Keyboard replay |
| --- | --- | --- | --- |
| All Inboxes, Tokyo Night, 1000 × 700 | [Strip](round-2/all-inboxes-dark/picker-strip.png) | [Picker](round-2/all-inboxes-dark/picker.png) · [Moved](round-2/all-inboxes-dark/moved.png) · [Undone](round-2/all-inboxes-dark/restored.png) | [Move and Undo](round-2/all-inboxes-dark/move-undo.mp4) |
| Single account, Catppuccin Latte, 1000 × 700 | [Strip](round-2/single-account-light/picker-strip.png) | [Picker](round-2/single-account-light/picker.png) · [Moved](round-2/single-account-light/moved.png) · [Undone](round-2/single-account-light/restored.png) | [Move and Undo](round-2/single-account-light/move-undo.mp4) |
| All Inboxes, Tokyo Night, 490 × 700 | [Strip](round-2/all-inboxes-narrow/picker-strip.png) | [Picker](round-2/all-inboxes-narrow/picker.png) · [Moved](round-2/all-inboxes-narrow/moved.png) · [Undone](round-2/all-inboxes-narrow/restored.png) | [Move and Undo](round-2/all-inboxes-narrow/move-undo.mp4) |

During the keyboard handoff replay, `j` lands during the exit. The Offsite reader stays through the fade, then the list selects Teo and opens his conversation. Undo restores the moved rows. [Frames](round-2/input-handoff/frames.png) · [Replay](round-2/input-handoff/move-next-undo.mp4) · [Input trace](round-2/input-handoff/trace.jsonl)

The original issue frames show the picker text crossing the reader title and sender as its surface becomes translucent. [Original All Inboxes baseline](../354/round-1/baseline-dark/picker-strip.png) · [Original retained-reader handoff](../354/round-1/after-dark/handoff-strip.png)

Round 1 scored 8/10. The picker passed, but the held row’s account name joined its date. Round 2 keeps space for departing dates. In the comparison, the left column is before confirmation, the right is during the hold, and the bottom row is the fix. [Date-column comparison](round-2/account-date-comparison.png)

Opus scored round 2 **9/10**. The outgoing picker, reader and row text stay clear through the exit. The remaining account-label shift after the rows settle is tracked separately. [Follow-up #457](https://github.com/predmore/fell/issues/457)
