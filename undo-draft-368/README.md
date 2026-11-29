# Undo for a draft with an unavailable attachment

Undo restores the draft locally after its previous server copy is expunged. Drafts names the unavailable attachment and the reader marks its place in the body. Compose checks its workspace and offers a repair when it can identify the cause.

- [Before the undo fix](undo-368-before.png)
- [Before the feedback refinements](undo-368-open.png) · [Restored in Drafts](undo-368-round2-restored.png) · [Reopened in compose](undo-368-round2-open.png)
- [Tokyo Night](undo-368-round2-dark.png) · [490 px Drafts](undo-368-round2-narrow-drafts.png) · [490 px compose](undo-368-round2-narrow-compose.png)
- [Inbox to Drafts, discard, undo and reopen](undo-368-round2-flow.mp4) · [Frames](undo-368-round2-frames.png)

The loopback fixture logged one initial `APPEND` to Drafts and one `EXPUNGE`, followed by no replacement `APPEND` through undo and reopen.

Independent Opus UX scores were 7/10 in the first round and 9/10 on the final implementation.
