# GUI service boundary inventory

This is the starting inventory for the pre-v1 migration in
[#812](https://github.com/predmore/fell/issues/812). The decisions in
[#810](https://github.com/predmore/fell/issues/810) define the boundary.
The GUI calls a blocking `MailService` on its existing worker lanes. Embedded
`LocalService` calls the Store in-process. Protobuf defines the wire contract
for the later transport. Rendering, focus, cancellation and desktop
notifications remain client concerns.

## Production closure calls

Paths are relative to `crates/fell/src`. A count of two with the same caller
can mean the same job is dispatched to two different lanes. The Store column
includes calls reached through the closure's helpers. Proposed signatures are
sketches. Account-specific reads and commands take an account ID.

| Area | File and caller | Calls | Store methods | Proposed `MailService` methods |
| --- | --- | ---: | --- | --- |
| List, threads and sidebar | `view.rs` · `request_threads`, `read_bottom_for_warm` | 3 | `folder_page`, `label_page`, `folder_key_of`, `folder_names`, `list_labels`, `folder_roles`, `synced_draft_previews`, `unsent_compose_drafts` | `folder_page(scope, window) → Page`, `label_page(label, window, follow) → Page`, `sidebar() → Sidebar`, `draft_previews(threads) → DraftPreviews` |
| List, threads and sidebar | `view/all_inboxes.rs` · `request_all_inboxes` | 2 | `read_snapshot`, `folder_roles`, `folder_page`, `folder_slice`, `folder_key_of`, `list_labels` | `inbox_window(window, follow, include_labels) → InboxWindow` |
| List, threads and sidebar | `view/search.rs` · `refresh_saved_search_folder` | 1 | `label_page`, `folder_key_of`, `folder_page`, `folder_roles`, `synced_draft_previews`, `unsent_compose_drafts` | `folder_page`, `label_page`, `draft_previews` |
| Search | `view/search.rs` · `request_search`, `request_search_previews`, `refresh_search_snippet`, `refresh_search_matches` | 4 | `search`, `search_previews`, `search_locations`, `message_snippet`, `search_thread_matches` | `search(query, options) → SearchResults`, `search_previews(query, messages) → Previews`, `search_thread_matches(query, thread) → Matches`, `message_snippet(message) → Snippet` |
| Search and address lookup | `view/search.rs` · `request_search_completion`; `compose_ui/recipients.rs` · `update_recipient_completion` | 3 | `correspondent_suggestions_excluding`, `search_suggestions` | `complete_search(field, prefix, limit) → Suggestions`, `complete_addresses(prefix, excluded) → Correspondents` |
| Message read | `view.rs` · `read_selected_messages` | 1 | `read_snapshot`, `thread_messages`, `thread_reader_states`, `thread_muted`, `thread_subject_joins`, `thread_manual_merges`, `editable_draft_body`, `message_attachments`, `stored_part_kinds`, `message_body_at_stamp`, `search_thread_matches`, `latest_thread_note_id`, `thread_notes` | `read_thread(thread, body_selection) → Thread`, `read_bodies(messages, stamps) → Bodies`, `thread_notes(thread) → Notes`, `search_thread_matches` |
| Message read | `view.rs` · `refresh_reply_checks`, `start_reply` | 2 | `message_summary`, `message`, `message_body`, `message_attachments` | `message_summaries(messages) → Summaries`, `reply_source(message, options) → ReplySource` |
| Parts and attachments | `view.rs` · `want_bodies`; `view/attachment_actions.rs` · `fetch` | 2 | `message_body_at_stamp`, `part_request` | `read_bodies`, `read_part(part, range) → PartChunk` |
| Parts maintenance | `view.rs` · `on_store_ready`, `repair_cached_cids` | 2 | `cid_repair_progress`, `repair_cid_batch` | `cid_repair_progress() → Progress`, `repair_cid_batch(progress) → RepairBatch` until the host owns scheduling |
| Actions and undo | `view.rs` · `change_mailbox` | 1 | Dispatches move, remove, flag, toggle flags, undo, label, draft discard, thread regrouping, suggestion resolution, notification editing, snooze/mute and activity undo; see below | Named commands that return the current action outcome and affected rows |
| Actions and undo | `view/all_inboxes.rs` · `edit_all`, `toggle_all_flags`, `undo_all` | 3 | `folder_roles`, `folder_names`, `archive_scoped_threads`, `delete_scoped_threads`, `spam_scoped_threads`, `move_scoped_threads`, `flag_threads`, `set_thread_snoozes_with_action`, `toggle_thread_mutes_with_action`, `thread_labels`, `label_threads`, `folder_selection_flags`, `undo_notification`, `folder_key_of` | `apply_action(scope, command) → ActionOutcome`, `selection_flags(scope, threads) → Flags`, `undo(action) → UndoOutcome` |
| Actions and undo | `view/threading.rs` · `search_merge_targets`; `view/activity.rs` · `request_agent_activity` (read) | 2 | `merge_candidates`, `agent_activity` | `merge_candidates(sources, query) → Candidates`, `agent_activity(window) → ActivityPage` |
| Notifications | `notifications.rs` · `unread_messages`; `view/notification_actions.rs` · `notification_action` (open) | 2 | `unread_inbox_messages`, `thread_for_message`, `folder_key_of` | `unread_inbox_messages(messages) → MessageIds`, `first_thread_in_folder(messages, folder) → ThreadLocation` |
| Labels, notes, annotations | `view.rs` · `read_label_targets`; `view/all_inboxes.rs` · `read_all_label_targets`; `view/agent_notes.rs` · `watch_notes` | 4 | `thread_labels`, `see_thread_note`, `unread_note_threads`, `pending_note_threads`, `thread_notes` | `thread_labels(threads) → ThreadLabels`, `mark_note_seen(note)`, `note_state(thread?) → NoteState` |
| Drafts and compose | `view.rs` · `watch_reviews`; `compose_ui.rs` · `watch_live` | 2 | `server_draft_save_status` directly or through `DraftCloseNotice::resolve` | `server_draft_save_status(draft, digest) → DraftStatus` |
| Sync and write-back status | `view.rs` · `dismiss_write_back_notices`, `dismiss_visible_server_move` | 2 | `acknowledge_write_back`, `write_back_status`, `dismiss_unconfirmed_server_move` | `acknowledge_write_back(notices) → WriteBackStatus`, `dismiss_server_move(move_id)` |
| Settings and account reads | `view.rs` · `on_store_ready` (sender preferences); `view/web_mail.rs` · `persist_html_choice`; `view/settings.rs` · `read_identity_candidates` | 3 | `sender_reading`, `set_sender_web_view`, `set_sender_remote_images`, `delivery_addresses` | `sender_reading() → Preferences`, `set_sender_reading(sender, preference)`, `delivery_addresses() → Addresses` |
| Agent grants | `view/agents.rs` · `request_agent_access`; `view/agent_panel.rs` · `toggle_agent_scope`, `plan_agent` | 3 | `list_accounts`, `list_agent_grants`, `update_agent_grant`, `agent_grant`, `set_agent_grant` | `agent_grants() → Grants`, `agent_grant(agent) → Grant`, `update_agent_grant(agent, change) → Grant` |

`change_mailbox` submits one interactive job. Its callers supply these
operations through that shared submission site:

| Caller | Store methods and helpers | Proposed method |
| --- | --- | --- |
| `view.rs` · `apply_move`, folder removal; `view/search.rs` · search removal | `move_scoped_threads`, `archive_scoped_threads`, `delete_scoped_threads`, `spam_scoped_threads`, `purge_confirmed_threads`, `purge_confirmed_scoped_threads` | `apply_action(scope, command)` |
| `view.rs` · flag writes and selected-row flag toggle; `view/snooze.rs` · triage | `flag_scoped_threads`, `flag_threads`, `toggle_selected_flags`, `set_thread_snoozes_with_action`, `toggle_thread_mutes_with_action` | `apply_action(scope, command)` |
| `view.rs` · undo; `view/activity.rs` · activity undo | `undo_notification`, `undo_with_note`, `thread_for_message`, `folder_key_of`, `undo_agent_activity` | `undo(action?)`, `undo_agent_activity(action, confirmation)` |
| `view/threading.rs` · `edit_threading` | `split_thread`, `merge_threads`, `threading_list_key`, destination lookup | `edit_threading(scope, edit) → ThreadEditOutcome` |
| `view/notification_actions.rs` · notification edit | `thread_for_message`, `folder_key_of`, `archive_scoped_threads`, `flag_scoped_threads` | `edit_notification(folder, messages, command) → ActionOutcome` |
| `view.rs` · label edit; `view/agent_notes.rs` · suggestion resolution | `label_threads`, `resolve_thread_note` | `set_thread_labels(threads, change)`, `resolve_thread_note(thread, note, decision)` |
| `view.rs` · `discard_drafts` | `DraftHub::discard` and its Store mutations | `discard_drafts(drafts) → DraftOutcome` |

## Worker forwarding and test calls

The 108-call baseline includes 42 production feature calls above, four
lane fallbacks in `store_actor.rs` and 62 test calls. Worker routing moves
with the actor. Tests should migrate to a typed fixture API or move with
the worker they exercise.

| File | Calls | Use |
| --- | ---: | --- |
| `store_actor.rs` | 28 | Four calls route search, completion and body jobs through `call` or `call_maintenance`. The 24 test calls exercise rollback after panic, queue ordering, lane readiness and fallback, `db_path`, search warmup, `search_suggestions` and `list_accounts`. |
| `view/accounts.rs` | 35 | Fixture seeding, queue barriers on both lanes, and mailbox switching, reload, merged-inbox and undo tests. Store reads and writes include `list_threads`, `thread_messages`, `unread_inbox_messages`, `folder_key_of`, `archive_scoped_threads`, `undo`, `label_threads` and `thread_labels`. |
| `view/agent_panel.rs` | 2 | Queue barrier and fixture setup through `upsert_account` and `set_agent_grant`. |
| `notifications/tests.rs` | 1 | `delete_message` to exercise removal of a stale notice. |

## Direct backend access

The [allowlist](../scripts/service-boundary-allowlist.json) tracks all files
with `fell_core`, `Store`, `StoreClient` or closure-call references, including
tests and the benchmark target. The major direct Store users are:

| Area | Files and responsibility | Planned boundary |
| --- | --- | --- |
| Accounts and settings | `mailbox.rs`, `settings.rs`, `setup.rs`, `onboarding.rs`, `credential_recovery.rs` open or configure account stores and use the account registry | `accounts() → Accounts`, `connection_status(account) → Status`, named account operations, host-side secret resolution |
| Sync and write-back | `sync_worker.rs` uses backend connections and Store cursors, status reads, held writes and checkpoints | UI-free scheduler, `sync_status() → Status`, `changes_since(state) → Changes`, held-write commands |
| Reader I/O | `mail_body.rs`, `reader_body_worker.rs`, `reply_check.rs`, `attachments.rs` handle stored parts, reply checks and fetch workers | `read_bodies`, `request_bodies(messages)`, `read_part`, `reply_check_status()` |
| Drafts and sending | `draft_host.rs`, `compose_ui.rs`, `lib.rs` use the draft hub, sessions, Store and send backend | `load_draft(id) → Draft`, `save_draft(id, revision, edit) → Revision`, `review_drafts() → Drafts`; separate UI-confirmed local send path |
| Model maintenance | `embeddings.rs` manages the local embedding model | `embedding_status() → Status` and host-side model maintenance |
| Actor and fixtures | `store_actor.rs`, `worker.rs`, `fixtures.rs`, `benches/fell-bench.rs` own worker and fixture setup or measure the Store | Host composition and fixture setup; benchmark the same operations through `LocalService` |

## CI ratchet

Run `python3 scripts/check-service-boundary.py` to compare Rust source counts
with their per-file ceilings. Comments and literals are skipped. The counts
are lexical, so an unrelated `Store` identifier can count, and the check
does not resolve imports, types or calls through aliases. GitHub PR CI compares
the proposed ceilings with the base commit as well. A new file with a tracked
reference or a higher ceiling fails the check. As a migration removes direct
references, use `--snapshot` to see the current counts and lower the affected
entries. The target is zero outside the composition root.
