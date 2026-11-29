# Narrow link notice recheck

Fell at `831e5f50`, in a 490 px Tokyo Night window. Tab focuses the observation-sheet link and Enter attempts to open it through an opener that returns failure. The status cell shows [the destination before opening](preview-490.png) and [the failure notice after opening](notice-490.png). The link keeps its focus outline. [Recording](notice.mp4)

The regression test also renders the 490 px status bar at the point where a notice raised in a wider window has already begun fading in. The notice then has the shared cell.
