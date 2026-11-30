# Fell UX spec (v1)

Decided with Jon on 2026-11-16. This is the bar the UX judges score against (every score 9+), together with docs/scope.md.

## Principles
- Instant: no spinner between a key press and the next frame; the UI only reads the local store.
- Keyboard first, vim grammar; the mouse works but is never required.
- Calm and dense enough to scan: one folder, one list, one conversation.
- Threads are the unit for every list, action and search hit.
- Mail and agents together: an agent's drafts, notes and suggestions sit in the same lists and conversations as mail, reached with the same keys.

## Motion: quick, never jumpy
- Nothing jumps. Content that appears, leaves, grows or moves transitions instead of popping: rows slide or fade, panes and overlays fade and scale slightly, scrolls glide, counts and toasts cross-fade.
- Transitions are quick: 80–160 ms with an ease-out curve. Input never waits for one; a key press during a transition jumps straight to the new state.
- No layout shift: reserve space for text that is still loading, keep row heights stable, and keep the selection where the eye is.
- Animation is off when `reduce_motion` is set or the desktop asks for reduced motion. It never pushes a frame past the key-to-frame budget.
- In the code: `crates/fell/src/motion.rs` holds the curve, the named durations and the helpers every view uses. The `reduce_motion` preference in Settings applies as soon as it changes. Without an explicit preference, `FELL_REDUCE_MOTION=1` reduces motion and `=0` forces motion on. With neither override, `gtk-enable-animations=false` in the GTK settings turns it off. A key ends fades in and overlay openings at once; what is leaving (a notice, a closed overlay) keeps fading out and takes no input. A scroll or a row that is still moving starts its next move from where it is drawn instead of snapping first; what the key acts on is already the final state. Everything that leaves fades out over `FADE` (120 ms), never faster than it came in, so an exit never reads as a cut. Content that replaces other content in place (another thread, another folder) arrives from 40 % opacity, never through an empty frame.

## Quiet: no noise
- Do not print key hints for obvious actions (`Esc` to close, `Enter` to open, `j`/`k`, `q` to quit). An empty state says what is true ("No mail matches"), not how to leave it.
- Show a key only where it is the answer to a question the user has right now and they could not guess it: a fix for an error, a pending agent suggestion, a destructive confirm. Discovery lives in which-key and the `:` palette.
- One message at a time in the status bar. A replacement notice starts fading in after the old notice fades out. Notices also fade out on their own.

## Layout: two panes
- Left: the thread list for the current folder (or search results).
- Right: the open conversation.
- No folder sidebar. Switch folders with `gi` / `gs` / `gd` and a fuzzy folder picker (`gf`, also in the `:` palette).
- A one-line header above the list shows the account, the current folder, and the unread count; a one-line status bar at the bottom shows mode, sync state and, after the leader, which-key hints. It shows no key hints at rest; a count or a chord's prefix shows while it is typed.
- Pane split is resizable and remembered. Drag the divider, or set Pane split in Settings › Appearance; each follows the other. `Enter`/`o` focuses the conversation, `Esc`/`h` returns to the list. `Alt-h`/`Alt-l` move focus to the left or right pane as Vim moves between windows, and so do Vim's own `Ctrl-w h`/`Ctrl-w l`, Control held or not (`Ctrl-w w` for the other pane, `Ctrl-w p` for the previous one). They work in visual mode too and keep marks, a range and any text selection; `Esc` in the list lets go of the selection. `Alt-j` moves from a message into its files and `Alt-k` back out. From the search field, `Alt-h`/`Alt-l` leave it with the query kept. In search, the `:` palette and the pickers, `Ctrl-w` deletes the word before the caret and `Ctrl-u` clears the field. A key toggles a full-width conversation for long mail.
- Narrow windows (Hyprland tiles): below a width threshold show one pane at a time with the same keys, never a cramped split.
- The agent panel (`Space a p`) is a third pane to the right of the conversation, in the same pane keys; with less room the window shows two panes or one by focus. See docs/agents.md, "The agent panel".

## Folders and threads
- One inbox, no automatic splits or tabs.
- The list shows every thread with at least one message in the current folder, newest activity first.
- Opening a thread shows the whole conversation, including messages that live in other folders (for example your replies in Sent), with each message's folder marked subtly.
- `m` opens a fuzzy folder picker for the current conversation or the `x` or `V` selection. Only messages in the source folder move, so copies in other folders stay. The picker and toast show the count for a batch, and one `u` undoes the whole move. `e` archives to the account's Archive, or All Mail where there is none, and shows a short toast with undo. Folders show by role: a server's `\Sent` folder reads as Sent whatever its name, and `gs` opens it.
- `#` moves the thread's messages in the current folder to Trash, and `!` to Spam. In Spam, `!` moves them back to the Inbox. Both act on the `x` or `V` selection, slide the remaining rows into place, and support undo with `u`. In Trash, `#` shows a warning for the subject or marked count. `y` confirms and any other key dismisses it. With write-back enabled, Fell can also delete the copies from confirmed server Trash using UIDPLUS. The confirmation says when the server copy stays. Undo can still restore unrelated changes.
- `b` opens Snooze for the current thread or the `x` or `V` selection. Choose later today, tomorrow morning, or next week, or type a local time such as `mon 9am`. `gz` lists snoozed threads with their wake times. `B` clears a snooze. The thread returns to the top of Inbox unread at its wake time if it still belongs there. A new Inbox reply wakes it early unless the thread is muted.
- `M` mutes or unmutes the selection. Muted threads and their new messages are hidden from Fell’s Inbox and desktop alerts. `gm` lists muted threads, and `M` brings them back. Snooze, unsnooze, and mute are undoable with `u`.
- Labels stay separate from folders and show as small chips on the row. `l` opens a fuzzy picker for the current thread or the `x` or `V` selection. Picking a checked label removes it. A partially applied label is added to the rest of the selection. Typing a new name offers to create and apply it. `u` undoes the whole edit. `gl` or `Space f l` opens a label’s thread list.

## Thread list rows: comfortable, two lines
- Line 1: participants (you shown as "me", latest sender emphasized), message count when > 1, attachment and star markers, relative date right-aligned.
- Line 2: subject, then a dimmed snippet of the latest message, truncated on one line.
- Unread threads use bold weight and an accent marker; read threads are regular weight.
- Selection is a full-row highlight; visual-range selection highlights every selected row.
- Stable height rows, no layout shift while syncing; new mail slides in without moving the selection.
- Density (Settings › Appearance, `Space t d`) is Compact, Comfortable (the default) or Spacious. It changes only row height and the space around the two lines, never the text. Rows resize over a short slide while the selected row stays where it is on screen; a list scrolled to the top stays at the top while the selection still fits, so cycling never leaves it scrolled.

## Conversation view
- Prose wraps at 40 em of the current Omarchy UI font size, about 75 characters per line. The message card and header use that measure with 8 px padding on each side. Code blocks, wide images and tables with fitting columns can use the wider reader space when they need it.
- A dimmed “joined by subject” marker appears on replies whose subject and participants supplied the link. Help explains the marker. `Space c s` splits at the focused message and takes its replies along. `Space c m` opens a conversation picker for the current thread or the `x` or `V` selection. `u` undoes either edit.
- Messages stacked oldest to newest; read messages collapsed to one line (sender, snippet, date), unread and the latest expanded.
- Quoted history and signatures collapsed by default with a key to expand.
- Native styled text by default. A bulk message with a complex layout opens in the web view. In the conversation, `w` switches the focused message between native and web and remembers the choice for its sender. At a clipped web view’s continuation row, `w` resumes in the simple view for that message until the thread closes.
- Oversized HTML mail starts in Simple view. In the conversation, `w` opens Wide view with pan focus when the card can pan. `h` and `l` pan while focused, and `Esc` releases focus so `h` goes back. Click the paper to focus it again. While it has pan focus, `j` and `k` scroll vertically. Left and Right arrows pan the selected wide card. Shift+wheel or a horizontal gesture pans the card under the pointer. `w` also returns to Simple view.
- Remote images start blocked. `i` loads them for the focused message. `I` grants permission for a verified sender, and `Space t B` revokes it. The actions are also in the palette and under `Space t`.
- `Tab` opens the reader on the selected conversation and focuses a link. `Tab` and `Shift-Tab` move through links in order and scroll to them. A link with a different label shows its destination in the status bar on hover or focus. Click, press `Enter`, or press `o` to open a focused link. `y` copies its destination.
- Drag to select the subject, sender, recipients or body, including body text in Web and Wide view. On the subject, sender and body, double-click selects a word and triple-click selects a header field or a body paragraph. Each click on the recipient row expands or folds it immediately on release, including each click in a double- or triple-click. `Ctrl-c` and right-click › Copy copy plain text, which is also available to middle-click paste.
- Hover over an image placeholder with a clipped description to read the full text. Click it to keep the description open while it has focus. `Tab` and `Shift-Tab` also reach these placeholders when they are visible in the reader. Use `j` and `k` to scroll a focused description that extends past its popup.
- `j`/`k` move between messages when the conversation has focus; `Ctrl-d`/`Ctrl-u` page (Space is the leader).
- Select headers and native body text from the keyboard in Vim's grammar. Use `w` to switch Web mail to the native reader to select the body with keys.
  - Start: `v` (or `Space c v`) starts visual mode at the reader's cursor while it is in view, as Vim's does: where `Esc` left the selection's end, where `y` put it (the selection's start), or where a click landed. Otherwise it starts on the focused message's first body line in view, or in the header if only the header is in view. When the cursor is below the view, it starts on the last line in view. A cursor line the view cuts into counts as in view and glides in whole. Keys typed while `v` from the list waits for the message's text act in visual mode once it starts, as Vim reads them, and the status bar reads `visual` from the key on; `Esc` or a pane move cancels the wait. `V` in the reader (or `Space c V`) starts it on whole lines, and `gv` brings back the last selection; in visual mode, `gv` swaps with it. Shift-click extends a selection.
  - Lines: `j`/`k` and `0`/`^`/`$`/`g_` work on source lines, between hard breaks however the window wraps, and `gj`/`gk` and `g0`/`g$` on screen lines. `j`/`k` keep their column until the reader rewraps (then they take it again from the head), and after `$` they keep to line ends. `V` selects whole source lines (#506), and the status reads `visual line`.
  - `Ctrl-v` (or `Space c b`) starts visual block mode from the reader or list. `Alt`+drag starts a block with the mouse. The corners mark a pixel rectangle across screen lines, and `$` runs each row to its line end. `o` swaps diagonal corners and `O` moves the head to the other corner on its row. Copy takes one line per screen row in prose and code. A table row copies as one line, with spaces between wraps in a cell, tabs between cells in the block, and trailing blanks trimmed. `Y` copies the block too, as Vim's does. The status reads `visual block`.
  - Motions take counts. `h`/`l`, `w`/`b`/`e`/`ge`, `W`/`B`/`E`/`gE` (runs of anything but blanks), `(`/`)` and `{`/`}` move by character, word, WORD, sentence and paragraph; words follow Vim's classes, and each Chinese or Japanese character is a word. `f`/`F`/`t`/`T` find a character on the line, and `;`/`,` repeat the find either way. `%` goes to the matching bracket, and `{count}%` that far through the message. `H`/`M`/`L` go to a line on screen. `gg`/`G` go to the first and last character. `{count}G` counts source lines, including the subject and each header field.
  - Pages: `Ctrl-d`/`Ctrl-u` move half a page as the reader scrolls with it, keeping the head's row. `Ctrl-f`/`Ctrl-b` scroll a page less two lines, as Vim does, within the head's message; a head that scrolls out of view goes to the first (or last) line shown. A page with no text, such as a tall image, still scrolls, and the head waits for a page that shows text.
  - Text objects follow `i` (inside) or `a` (around): `w`, `W`, `s` and `p` take a word, a WORD, a sentence or a paragraph (`ip` and `ap` as whole lines), and `"`, `'`, `` ` ``, `(`, `[`, `{` and `<` take what a pair of quotes or brackets holds (straight or curly quotes, on the line; brackets across the message). On one character the object replaces the selection; on more, words, sentences and paragraphs extend it, and pairs grow to the next pair out.
  - The selection: a bar marks the end that moves, and `o` swaps the ends. A drag replaces the selection and stays in visual mode, and a click leaves it. `y` copies and leaves visual mode, `Y` copies its whole lines, and `Esc` or `Ctrl-[` leaves it. Right-click over a selection also offers Reply with quote; with nothing selected, right-click selects the word under the pointer first. `Space c a` copies the sender's address. With text selected in a message, `r` and `R` quote just that text under the usual "On …, … wrote:" line; a selection in another message is left out and the whole message is quoted.
- Attachments wrap beneath each expanded message. `a` focuses its files, `h`/`l` move between them, and `Esc` returns to the message. `Enter` or `o` opens the focused file in the desktop's default app. `S` saves it to Downloads, and `Space a s` saves all files on the current message. `Space a R` retries a failed attachment action.
- The reader shows stored text immediately. After 100 ms it names any parts still loading in the recipient row. A visible label stays for 300 ms or until 150 ms after the body arrives, whichever comes first. “Loading formatted version…” means the stored text is already visible. If the read fails or the server is offline, the row names what is missing and shows the sync retry key. Files appear with the body, or ahead of it when the part list is known and the body is still loading after 400 ms. Active downloads and failed files use the size slot for their status. Focusing a failed file shows its retry key in the status bar.

- Agent notes sit above the messages. Open the conversation to see a note's suggestion keys, use `Space a n` to expand or collapse it, and `Space a x` to dismiss it. `Space a t` opens Threads with suggestions. An outlined marker in the list shows a note you haven't seen.

## Theme: follow Omarchy
- Read the active Omarchy theme and map its palette (background, foreground, accent, selection, dimmed, error) to Fell's tokens.
- Live-reload when the Omarchy theme changes, with no restart and no flicker.
- Use the system UI and monospace fonts Omarchy configures; respect its font size.
- Fallback when not on Omarchy: a built-in dark and light theme that follow the desktop dark-mode preference.
- All text and markers meet WCAG AA contrast against every shipped Omarchy theme; CI checks the mapping against the stock themes.

## Feedback and states
- Every action gives immediate visual feedback in the same frame; network work happens after.
- Empty folder, first sync, offline and auth-failed states each have a clear one-line message; offline and auth-failed also name the fix.
- Errors appear in the status bar without blocking input. If Fell crashed, the next inbox launch shows “Fell crashed last time · Space ? c to view” once. The crash report stays available from the command palette and the `Space ?` group after the notice fades.
- If a sync or mailbox worker panics, the status bar shows which worker is restarting. An interrupted request returns an error. The worker resumes queued work after a short delay. `Space ? l` opens the diagnostic log.

## Evidence for UX judges
- Screenshots of the running app on Hyprland-sized windows, on at least two stock Omarchy themes (one dark, one light), plus a narrow-window shot.
- A short recording for any keyboard flow (navigate, open, move, undo).

## Leader key, chords, which-key and command palette
- Leader key defaults to `Space` and is configurable in the keymap file.
- Chords live under the leader, grouped by mnemonic, for example `Space f` folders (`Space f i` inbox, `Space f m` move), `Space s` search, `Space t` toggles (web view, theme, density), `Space a` agents (`Space a p` the agent panel, `Space a c` stop the agent, `Space a +` new session, `Space a g` the agent's mail access).
- Which-key: after the leader or any chord prefix, a popup lists the next keys and their actions within one frame of a short delay (default 300 ms, configurable; 0 shows it immediately). `Esc` cancels; `Backspace` steps back a level.
- Direct vim keys (`j`, `e`, `gi`...) stay as they are; the leader is for less frequent actions and discovery, not a replacement.
- Command palette (`:` and `Ctrl-Shift-p`): fuzzy search over every action, showing each action's key binding; recent actions first; runs on Enter with the current selection as the target.
- Every action is reachable from the palette, and every chord shows in which-key, so nothing is hidden behind a memorized key.
- `Space ,` or the Settings palette entry opens preferences. Use `j` and `k` to select a section or row, Enter or Space to open or change it, and `h` and `l` to cycle values. Each preference has a palette entry that opens its row.

## Compose: styled markdown you edit as plain text
- `c` in the inbox (and Compose in the palette) opens the compose window on a new draft for the account, starting on the To line. There is one compose window: opening another draft moves it there. `gd` lists your drafts, newest first, above the synced Drafts folder; `Enter` opens the selected one in the editor. Closing the window keeps the draft and the inbox says so ("draft saved · gd drafts"). With write-back enabled, Fell saves an open draft to the account’s Drafts folder after about five seconds of inactivity and on close. Open a draft from another mail client with `gd` and `Enter`. A confirmed send clears its server draft when write-back is enabled.
- After a successful send, the compose window closes, the inbox shows "Sent" with the subject, and the draft leaves the drafts list. A sent reply fades into the open conversation and keeps the reader anchored. A server copy that needs retrying gets a short status notice. After a rejection the draft stays open for editing, with `:details` for the server's reply. An uncertain send keeps the draft locked and points to Sent. A matching copy confirms the send, and a missing copy leaves delivery unknown. `:unlock` asks the person to accept the duplicate risk before restoring editing and Send.
- With write-back enabled, a warning-coloured ring beside the time marks a late or retrying server draft save. It fills in red when retries end and disappears when the server confirms that revision. Selecting a marked row shows “Draft not on server” and adds “edit to retry” after a failure.
- The composer is a markdown editor that styles as you type. The text you edit is always plain markdown (no hidden rich-text model, no toolbar needed), but headings, bold, italics, code, lists, quotes and links render styled in place, so the draft looks like the email the recipient will get.
- Markdown markers (`**`, `#`, `>`, link URLs) stay editable: they show dimmed on the line the cursor is on and fold away elsewhere. Cursor movement, selection, undo and vim motions behave exactly as in plain text.
- Use `v` for a character selection and `V` for whole lines. Yank or delete with `y`, `d` and `x`. In normal mode, `yy` and `dd` take a whole line. Put with `p` or `P` and repeat the put with `.`. The newer of the unnamed register and the system clipboard takes precedence. Use `"+p` for the clipboard and `"*p` for the primary selection.
- Inline images render in place, at a sensible max width. Paste or drag an image (or attach with a key) and it inserts a markdown image reference that displays as the image; deleting the reference removes the image. Images go out as inline CID parts, not links to anywhere.
- If a required attachment is missing, undo restores the discarded draft locally. Drafts names the unavailable attachment, and compose shows how to repair it.
- Replies and forwards show the quoted original styled and collapsed below the draft, expandable, and keep its inline images.
- `r` replies, `R` replies all, and `f` forwards. In the conversation they answer the message under the cursor; from the list, the latest message. A reply goes to the sender, or to Reply-To when the message has one; reply all adds the other To and Cc recipients. Your own address is never added. The subject gets one `Re:` or `Fwd:`, never a second. A reply starts in the body; a forward starts on the empty To line. The quoted original is sent after what you write. A forward carries the original's attachments within the compose limits and names any omitted files in the editor and quoted header.
- A key toggles raw source view (no styling) for anyone who wants it; styled is the default.
- Sending produces multipart/alternative: an HTML part rendered from the markdown with a small, conservative stylesheet that looks right in Gmail, Outlook and Proton, plus a text/plain part that is the markdown itself. Inline images go in multipart/related. A preview key shows the rendered HTML before send.
- The rendering path is shared with the conversation view's native renderer so composed and received mail look consistent.
- Judges need screenshots of a draft with headings, lists, a link, a quote and an inline image in dark and light themes, plus a recording of pasting an image and editing around it.
