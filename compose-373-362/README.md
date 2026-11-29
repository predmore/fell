# Compose quote alignment and chord cancellation

- [Quote comparison](compose-373-quote-pair.png) shows the quote starting at the same column with the folded rail and the editable marker.
- The narrow popup aligns with the edit rail and clears the preview frame. [Editor before](round3-compose-leader.png) · [Editor after](compose-373-narrow-help.png) · [Preview before](round3-compose-preview-leader.png) · [Preview after](compose-373-preview-help.png)
- Escape and an unbound key restore the previous notice. A completed chord still shows its feedback. [Before Escape fix](compose-362-before-escape.png) · [After Escape](compose-362-escape.png) · [Recording](compose-362-cancel.mp4) · [Frames](compose-362-frames.png)
- [Tokyo Night](compose-373-dark.png) · [Catppuccin Latte](compose-373-light.png)

The independent UX review scored both changes 9/10. Cursor-cell width and the chord popup’s next-key behavior are tracked in #390 and #391.
