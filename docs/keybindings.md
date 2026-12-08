# Default keybindings

<!-- Generated with `cargo run --quiet -p fell --example key_reference > docs/keybindings.md`. -->

Press `?` in the inbox for the keys available in the current view, or `:` for the
command palette. The default leader is `space`. Uppercase letters use Shift.

Vim chords such as `gi` and `gE` are written together. Press their keys in order.
A middle dot or a slash between bindings separates alternatives. Text such as
“in the reader” tells you where a binding works.

See [Compose](ux.md#compose-styled-markdown-you-edit-as-plain-text) for editor controls.

## Navigation

| Action | Keys |
| --- | --- |
| Next | `j` |
| Previous | `k` |
| First | `gg` |
| Last | `G` |
| Open conversation | `enter · o` |
| Back to list | `esc · h` |
| Focus pane left | `alt-h · ctrl-w h` |
| Focus pane down | `alt-j · ctrl-w j` |
| Focus pane up | `alt-k · ctrl-w k` |
| Focus pane right | `alt-l · ctrl-w l` |
| Focus the other pane | `ctrl-w w` |
| Focus the previous pane | `ctrl-w p` |
| Go to Inbox | `gi · space f i` |
| Go to Sent | `gs · space f s` |
| Go to Drafts | `gd · space f d` |
| Choose folder | `gf · space f f` |
| Switch account | `gA · space A` |
| Toggle All inboxes | `space I` |
| Go to label | `gl · space f l` |
| Go to Snoozed | `gz · space f z` |
| Go to Muted | `gm · space f M` |

## Search

| Action | Keys |
| --- | --- |
| Search mail | `/` |
| Next search hit | `n` |
| Previous search hit | `N` |

## Reading

| Action | Keys |
| --- | --- |
| Page down | `ctrl-f · pagedown` |
| Page up | `ctrl-b · pageup` |
| Half page down | `ctrl-d` |
| Half page up | `ctrl-u` |
| Full-width conversation | `z in the list · ctrl-w \| · space t z` |
| Restore split view | `ctrl-w =` |
| Change list density | `space t d` |
| Toggle message fold | `za in the reader · space z a in the reader` |
| Open message fold | `zo in the reader · space z o in the reader` |
| Close message fold | `zc in the reader · space z c in the reader` |
| Expand all messages | `zR in the reader · space z R in the reader` |
| Collapse all but newest message | `zM in the reader · space z M in the reader` |
| Next message | `]] in the reader` |
| Previous message | `[[ in the reader` |
| Quoted text and recipients | `q · space t q` |
| Toggle web view | `w · space t w` |
| Pan wide view left | `← / h in wide view` |
| Pan wide view right | `→ / l in wide view` |
| Load images | `i · space t i` |
| Always allow images from this sender | `I · space t I` |
| Revoke image permission for this sender | `space t B` |
| Focus message links | `tab` |

## Copy and select

| Action | Keys |
| --- | --- |
| Copy selection | `ctrl-c · space y y` |
| Copy sender's address | `space y a` |
| Copy recipients | `space y r` |
| Copy an address… | `space y p` |
| Copy subject | `space y s` |
| Copy link | `space y l` |
| Select text | `v · space y v` |
| Select text by line | `V in the reader · space y V` |
| Select text by block | `ctrl-v · space y b` |
| Reselect text | `gv` |
| In visual mode | `o · O · v · V · ctrl-v · gv · y · Y` |
| Motions, with counts | `hjkl · ( · ) · { · } · % · gg · G` |
| Words | `w · b · e · ge · W · B · E · gE` |
| Source lines | `0 · ^ · $ · g_` |
| Screen lines | `gj · gk · g0 · g$` |
| Find on the line | `f · F · t · T · ; · ,` |
| On screen | `H · M · L` |
| Pages | `ctrl-d · ctrl-u · ctrl-f · ctrl-b` |
| Words after i or a | `w · W · s · p` |
| Pairs after i or a | `` " · ' · ` · ( · [ · { · < `` |

## Attachments

| Action | Keys |
| --- | --- |
| Focus attachments | `a` |
| Previous attachment | `h` |
| Next attachment | `l` |
| Open attachment | `enter · o` |
| Save attachment | `S` |
| Save all attachments | `space a s` |
| Retry attachment action | `space a R` |

## Compose

| Action | Keys |
| --- | --- |
| Compose | `c` |
| Reply | `r` |
| Reply all | `R` |
| Forward | `f` |

## Organize

| Action | Keys |
| --- | --- |
| Select conversation | `x` |
| Select a range of conversations | `V` |
| Move | `m · space f m` |
| Archive | `e` |
| Apply or remove label | `l · space f L` |
| Snooze | `b · space b s` |
| Unsnooze | `B · space b u` |
| Mute or unmute | `M · space b m` |
| Mark unread or read | `U` |
| Star or unstar | `s` |
| Delete | `# · space f #` |
| Spam / not spam | `! · space f !` |
| Split at message | `space c s` |
| Merge conversations | `space c m` |
| Undo | `u` |

## Agents

| Action | Keys |
| --- | --- |
| Agent panel | `space a p` |
| Ask about conversation | `A` |
| Stop agent | `space a c` |
| New agent session | `space a +` |
| Agent mail access | `space a g` |
| Agent mode | `space a m` |
| Summarize conversation | `gS` |
| Agents | `space a a` |
| Reopen agent review | `space a r` |
| Agent activity | `space a l` |
| Expand or collapse agent note | `space a n` |
| Dismiss agent note | `space a x` |
| Next agent note | `space a j` |
| Scroll agent note down | `space a d` |
| Scroll agent note up | `space a u` |
| Accept first agent suggestion | `space a y` |
| Threads with suggestions | `space a t` |

## General

| Action | Keys |
| --- | --- |
| Command palette | `: · ctrl-shift-p` |
| Help | `? · space ? ?` |
| Settings | `space ,` |
| Sync now | `space s` |
| Notifications: Show sender and subject | `space t n o` |
| Notifications: Hide sender and subject | `space t n p` |
| Notifications: Off | `space t n f` |
| Settings: Remove account | `d in Accounts` |
| Settings: Edit connection | `e in Accounts` |
| Settings: Resend unsynced changes | `r in Accounts` |
| Settings: Discard unsynced changes | `x in Accounts` |
| Open diagnostic log | `space ? l` |
| Open crash report | `space ? c` |
| Toggle frame times | `space ? p` |

## Compose editor leader chords

Press the leader in normal mode to see these chords.

| Action | Keys |
| --- | --- |
| discard | `space m d` |
| send | `space m s` |
| preview | `space m p` |
| raw | `space m r` |
| quote | `space m q` |
| theme | `space m t` |
| from | `space c f` |
| paste | `space c p` |
| paste plain | `space c P` |
| agent panel | `space a p` |
| keep | `space a k` |
| reject | `space a x` |
| diagnostic log | `space ? l` |

## Search completion

While editing a search, type `is:`, `priority:`, or `category:` to see matching
values. Use Up and Down to cycle through them and `Tab` to complete the
selected value.

## Agent panel citations

In a reply, `Tab` and `Shift-Tab` move through links and mail citation
chips. Press `Enter` or `o` on a citation to open its conversation and
select the cited message.
