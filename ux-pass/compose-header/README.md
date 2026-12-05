# Compose header

Fell’s fixture-offline demo in the private Sway session. Desktop views tile Compose beside the inbox. Narrow views fullscreen Compose at 760 × 900.

| Theme and size | New draft, To | New draft, Subject | Pier lanterns reply, To | Pier lanterns reply, Subject |
| --- | --- | --- | --- | --- |
| Tokyo Night, 1440 × 900 | [To](dark-new-to.png) | [Subject](dark-new-subject.png) | [To](dark-reply-to.png) | [Subject](dark-reply-subject.png) |
| Catppuccin Latte, 1440 × 900 | [To](light-new-to.png) | [Subject](light-new-subject.png) | [To](light-reply-to.png) | [Subject](light-reply-subject.png) |
| Tokyo Night, 760 × 900 | [To](narrow-new-to.png) | [Subject](narrow-new-subject.png) | [To](narrow-reply-to.png) | [Subject](narrow-reply-subject.png) |

- The [keyboard recording](keyboard.mp4) and [settled frames](keyboard-frames.png) show Tab moving the outline from To through Cc and Bcc to Subject.
- The [normal-speed transition frames](keyboard-fade-frames.png) and [slowed recording](slow-tab.mp4) with [frame strip](slow-tab-fade-frames.png) show the To outline fading out as Cc fades in. The diagnostic build runs the motion clock at one tenth speed.
- The [completion menu](to-completion.png) opens at the To value. Pressing Tab [accepts Mira](to-completion-accepted.png) and keeps the input in To.
- Before, new draft on To: [dark](../before/dark-05a-compose-new.png), [light](../before/light-05a-compose-new.png), [narrow](../before/narrow-05a-compose-new.png).
- Before, Pier lanterns reply on the body: [dark](../before/dark-05b-compose-reply.png), [light](../before/light-05b-compose-reply.png), [narrow](../before/narrow-05b-compose-reply.png).

New drafts start on To with `c`. Replies start in the body with `r` on “Re: Pier lanterns”. In the reply, `Esc Tab` reaches To. Three more presses of `Tab` reach Subject. Every composer closes with `Esc :q Enter`. Zero messages were sent.
