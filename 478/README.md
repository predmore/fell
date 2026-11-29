# Web selection and copy (#478)

The Northpine newsletter is open in the demo inbox on a private Sway display. The split reader is 960 × 760 and the narrow reader is 490 × 760. The before capture shows the same drag with Web selection disabled.

| Evidence | What it shows |
| --- | --- |
| [Before](dark-before.png) and [Tokyo Night](dark-drag.png) | Dragging from mid-heading through the wrapped paragraph and the link label |
| [Catppuccin Latte](light-drag.png) and [490 px](narrow-drag.png) | The tint on authored light paper and the same selection after the card reflows |
| [Text](hover-text.png), [link](hover-link.png) and [blank paper](hover-paper.png) | The actual compositor cursor over each region |
| [Wide view](wide-selection.png) and [copied text](wide-primary.txt) | Dragging in the second column after a horizontal pan |
| [Triple click](dark-paragraph.png) and [Copy menu](dark-menu.png) | Paragraph selection and the shared reader menu |
| [Ctrl-C recording](copy.mp4) and [menu click](menu-copied.png) | Both copy actions and their feedback |
| [Middle-click in Foot](middle-click.png) | Primary selection pasted into another Wayland client |
| [Word fade](word-fade.png) and [menu fade](menu-fade.png) | Running-app frame strips recorded at one tenth of the normal motion clock |

[Ctrl-C](copied.txt), [menu Copy](menu-copy.txt), [primary selection on release](primary.txt) and [middle-click paste](middle-click.txt) produced identical bytes. The visual wrap stays a space in the copied paragraph, and the authored layout table does not create tab-separated output.

The before build and motion recording use temporary QA flags. The stock themes and hover captures use normal motion. The recordings are from a CPU-rendered VM and do not measure GPU frame timing.
