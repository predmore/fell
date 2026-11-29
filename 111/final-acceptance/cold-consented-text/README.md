# Readable text during a cold Web image load

Candidate at `8b3324c3`. The 1280 px clips use Tokyo Night and Catppuccin Latte with 5× UI motion and a delayed fixture image. [Before on merged main](https://github.com/predmore/fell/tree/40338f3f2517af57fd4fd839cc232804511d217d/111/final-acceptance/recheck)

The earlier run held an excerpt over an otherwise empty placeholder. In the candidate, the stored message is readable through the wait. “Loading remote images…” describes the pending work and Revoke remains available. The formatted Web body and map arrive in a single renderer switch. The header finishes at its original resting position without reversing.

The fixture still sees two allowed requests. The diagnostic trace shows the first 600 px request is cancelled on a frame without an active preview cursor, then restarted with the same 600 px key. These captures isolate the visible fallback change. Test logs include the initial failing assertion and the passing Web reader tests.
