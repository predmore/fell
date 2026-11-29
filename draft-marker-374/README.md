# Retry and failure markers in Drafts

- A retrying save has an amber outline. A failed save has a filled red dot. Both stay in the same slot beside the timestamp.
- [Retry selected on Latte](marker-374-latte-retrying-selected.png) · [Failure selected on Latte](marker-374-latte-failed-selected.png) · [490 px](marker-374-latte-narrow.png) · [Tokyo Night](marker-374-tokyo-failed-selected.png)
- [Previous amber and red on Latte](round3-server-amber-light.png) · [Previous failed state on Latte](round3-server-light.png)

The independent UX review scored the change 9/10. It measured 4.10:1 for the ring and 3.52:1 for the selected failed marker on Latte, and 8.55:1 and 5.08:1 on Tokyo Night.

The loopback fixture advanced the retry clock and counter to reach the final refusal during the recording. The marked draft shows a ring, a solid dot after refusal, and a ring again after editing. [Recording](retry-to-failure-and-edit.mp4) · [Frames](retry-frames.png)

The server accepted the revised draft on the first sync after an app restart. [Confirmed state](marker-374-latte-confirmed.png)
