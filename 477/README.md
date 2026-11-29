# #477: a reply quotes only the selected text

Demo mailbox ("Re: Rota for the open day") in headless Sway, 1440 × 900. Keys were sent with `fell-dev keys` and the mouse with a virtual pointer.

- `dark-selected.png`: `v j j $` selects the first three lines.
- `dark-reply.png`: then `r`. The composer opens beside the reader, which keeps the selection. Its folded quote reads "Quoted selection · Space m q show". This label is saved with the draft.
- `dark-reply-quote.png`: the composer's quote, shown with `Space m q`, is "On Sun, 29 Nov 2026 at 05:05, Teo Marsh wrote:" and just the three selected lines.
- `dark-menu.png`, `light-menu.png`: right-click over a mouse selection offers Copy (`ctrl-c`) and Reply with quote (`r`).
- `dark-menu-hover.png`, `light-menu-hover.png`: the pointer is over "Reply with quote".
- `dark-menu-reply.png`, `light-menu-reply.png`: clicking it opens a reply quoting just the selected two lines.
- `dark-menu-list-focus.png`: with the list focused (`h`), the menu leaves out the `r` hint, because `r` would then answer the list's message.

Before (main): the menu had only Copy ([`404/dark-menu.png`](../404/dark-menu.png)), and `r` always quoted the whole message.
