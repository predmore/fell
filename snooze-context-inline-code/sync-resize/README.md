# Sync text when a notice crosses into the narrow layout

The keyboard capture starts in a 980 px inbox with Tokyo Night and a message that has no attachments. Pressing `a` raises “No attachments on this message”. The capture resizes to 490 px while the notice is entering. The recorder crops the status bar at a fixed width so it can keep recording across the resize.

- [Before frame strip](before/status-frames.png) and [recording](before/status.mp4)
- [After frame strip](after/status-frames.png), [recording](after/status.mp4), and [settled narrow window](after/notice-490.png)

The deterministic rendering test samples the moving notice at 30 ms and checks the narrow sync and link layers both have zero opacity. It also checks both resting states, with and without link focus.

After dismissing the notice with Escape, [the narrow sync label is visible again](after/resting-490.png).
