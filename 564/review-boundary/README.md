# Revoke fade review for #620

These are running-app captures of 52dd1848 and b696a205 with the animation clock running at one-tenth speed. The test mail has a 180 px HTML spacer so the difference between the native and Web paragraph positions is easy to see. The same wheel input crosses the body edge while the blocked Web raster arrives.

| Wheel direction | Frame strip | Before | After |
| --- | --- | --- | --- |
| Above the body | [Paired strip](leaving-body.png) | [Recording](exit-before.mp4) | [Recording](exit-after.mp4) |
| Into the body | [Paired strip](entering-body.png) | [Recording](enter-before.mp4) | [Recording](enter-after.mp4) |

When the viewport leaves the body, it moves from y=391 to y=148 in both captures, crossing the body top at y=182. The old layer offset changes from 181 px to 61.5 px on the crossing frame and eases back. The revised layer offset stays at 181 px, so the text stays in place after the wheel input.

When the viewport enters the body, the old layer offset changes from 46.3 px to 181 px on the crossing frame. The revised layer offset moves from 53.2 px to 60.1 px and completes its easing with the scroll adjustment.

The candidate also has settled captures in [Tokyo Night](dark-settled.png) and [Catppuccin Latte](light-settled.png). In the [deep revoke](deep-after.mp4), the opening and settled snapshots are identical. Each capture made one request to the isolated image server after consent, with zero before consent.

## With current main

A local merge of b696a205 and main at 66cf3e39 also held the anchor in both directions. This includes the already merged blocked-list marker fix in #615. See the [exit](integrated-exit-overview.png), [entry](integrated-enter-overview.png), and [standard mail with the map in view](integrated-top-overview.png) strips. The animation clock was again slowed to one-tenth speed.
