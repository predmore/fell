# Resize during the agent-panel slide (#957)

Clock slowed to 1/10 by a throwaway uncommitted patch. 1720 × 1080, saved 30 % split, Tokyo Night. `Space a p` opens the agent panel, and half a second later (about 50 ms of motion time) the display grows to 1920 × 1080. The recorder kept its first size, so the strip shows the left 1720 px.

[Frame strip](resize-mid-slide-frames.png), top 300 px, left to right then down. Frames 1–7: the list keeps its width and the frame glides left as the panel comes in. Frame 8: the resize. The list takes its new 30 % width (576 px), and the frame shows at its new place at once, without being thrown back. [MP4](resize-mid-slide.mp4) · [script](record-resize.sh)
