# #477: a reply quotes only the selected text

Demo mailbox ("Re: Rota for the open day") in headless Sway, 1440 × 900. Keys were sent with `fell-dev keys` and the mouse with a virtual pointer.

- `dark-selected.png`: `v j j $` selects the first three lines.
- `dark-reply.png`: then `r`. The composer opens beside the reader, which keeps the selection. Its folded quote reads "Quoted selection · Space m q show". This label is saved with the draft.
- `dark-reply-quote.png`: after `Esc` and `Space m q`, the composer shows its quote: the "On …, Teo Marsh wrote:" line and just the three selected lines. The time is the demo message's, relative to when the shot was taken.
- `dark-menu.png`, `light-menu.png`: right-click over a mouse selection offers Copy (`ctrl-c`) and Reply with quote (`r`). `r` shows because `r` here answers this message with the same quote. When `r` would answer another message, or an agent note's suggestion owns the key, the row shows no key (not captured: the demo has no such thread).
- `dark-menu-hover.png`, `light-menu-hover.png`: the pointer is over "Reply with quote".
- `dark-menu-reply.png`, `light-menu-reply.png`: clicking it opens a reply quoting just the selected two lines. As with the keyboard path, the composer opens in insert mode with the quote folded; `Esc` and `Space m q` were pressed to show it.

Before (main): the menu had only Copy ([`404/dark-menu.png`](../404/dark-menu.png)), and `r` always quoted the whole message.
