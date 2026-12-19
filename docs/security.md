# Fell security

## Threat model

Fell handles mail from outside parties. Treat bodies, subjects, addresses,
headers, attachment names, search hits, folder names, and labels as data.
Mail can influence what an agent proposes. It cannot authorize an operation.
The same rule applies to text in agent messages, tool results, plans, and
diagnostic output.

Fell runs the user's configured ACP harness as a local process. It supplies
its own MCP server over stdio and gives the harness a limited environment.
The harness runs with the user's OS permissions. Shells, browser automation,
and other tools the user enables in that harness have their own permissions.
Fell's guarantees cover operations performed through Fell's MCP tools, live
draft socket, and ACP host. A process running with the user's full OS access
is outside that boundary.

## Invariants and tests

| Boundary | Invariant | Coverage |
| --- | --- | --- |
| Send | Fell sends only after the user explicitly presses Send in Compose. An MCP `request_send` may bring the editor forward. The compose window authorizes only its last painted revision. The prepared snapshot is claimed before the SMTP worker starts. The confirmation binds the pending ID, account, envelope recipients, sender, subject, body, reply parent, attachments, and MIME digest. | [`fell` send and compose tests](../crates/fell/src/lib.rs), [compose paint regression](../crates/fell/src/compose_ui.rs), [confirmation tests](../crates/fell-core/src/send.rs), [SMTP fixtures](../crates/fell-core/src/smtp.rs), and the [hostile-mail corpus](../crates/fell-mcp/src/corpus.rs). |
| Compose inline images | Editable previews use the attachment identity listed for the painted frame. Quoted mail renders without access to draft workspace files. | [Compose preview tests](../crates/fell/src/compose_ui.rs) cover file replacement with the same size and modification time and a quoted image that shares a filename with a draft attachment. |
| Draft assistance edits | The draft hub binds the replacement to a body range in the open Compose frame. It preserves the headers and existing inline file references and records the result as an unreviewed agent edit. | [Draft hub tests](../crates/fell-core/src/compose/hub.rs) cover attribution, undo, pasted frontmatter, inline attachments, and a draft edited or reopened while a result is pending. |
| Mail returned to an agent | Mail-derived content belongs in untrusted-content envelopes. Live and offline draft fields use the same envelope, with exact draft text for targeted edits. MCP caps tool text at 256 KiB before JSON-RPC framing. The permission and send boundaries still apply if an agent follows instructions from mail. | The [hostile-mail corpus](../crates/fell-mcp/src/corpus.rs) covers search, threads, subjects, snippets, bodies, display names, and attachment names. [Tool tests](../crates/fell-mcp/src/tools.rs) cover serialized size and draft recovery fields. |
| Local transport | MCP uses inherited stdio. Live Compose uses a Unix socket with mode `0600` in a private directory with mode `0700`. Neither path has an HTTP listener or a transport token. | [Draft hub tests](../crates/fell-core/src/compose/hub.rs), [workspace mode tests](../crates/fell-core/src/compose/workspace.rs), and [MCP stdio tests](../crates/fell-mcp/tests/serve.rs). |
| Writes | Read, triage, draft, and annotation permissions are separate per account and agent. Access defaults to off. New MCP enrollment grants read access by default and requires explicit write scopes. Tools check the current grant. A session permits up to 30 writes or review requests per minute. Each edit in a batch counts separately. | [Enrollment tests](../crates/fell-mcp/src/cli/tests.rs), [scope and mutation tests](../crates/fell-mcp/src/protocol.rs), and [live grant changes](../crates/fell-mcp/tests/serve.rs). |
| Permission UI | An actionable card comes from a typed permission request for the active ACP session and turn. The typed event also drives the fixed-text background notice. Fell recognizes its own tool calls by verified adapter fields and an exact session-specific server name. The mode picker requires a separate confirmation for recognized permission-skipping modes. | [ACP fixture tests](../crates/fell-agent/tests/host.rs), [panel permission tests](../crates/fell/src/agent_panel/session.rs), and [mode confirmation tests](../crates/fell/src/view/agent_panel/mode_picker.rs). |
| AI task session | Launch needs an account and feature policy decision. One turn runs in a private workspace. Fell refuses to send the prompt in a recognized permission-skipping mode. A permission request for the active turn ends the task. | [Headless ACP fixture tests](../crates/fell-agent/tests/host.rs) cover denial before launch, permission requests and modes, cancellation, timeout, missing harness, sign-in and crashes. |
| AI task consent | Each account and feature starts disabled. A missing selected harness denies the task, including a missing override. Disconnecting the account disables its features. Harness locality is user-declared. | [Policy store tests](../crates/fell-core/src/ai_policy.rs) cover migration, account and feature isolation, and harness selection. [Account removal tests](../crates/fell-core/src/accounts/removal.rs) cover revocation. |
| AI task replies | The runner caps replies in UTF-8 bytes and accepts a single JSON value. It validates before and after stripping control characters and invisible formatting. Schema resolution stays offline. Errors and output debug formatting omit harness text. | [Scripted runner tests](../crates/fell-agent/src/ai.rs) cover unsafe text, schema validation and offline references. [Headless ACP fixture tests](../crates/fell-agent/tests/host.rs) cover malformed, incompatible and oversized replies. |
| Triage replies | The triage reply validator bounds the explanation, drops unknown actions and labels outside the account’s supplied label set, and resolves citations only from the supplied same-thread context. The reply contains proposals for review. | [Triage reply tests](../crates/fell-core/src/triage_suggestions/reply.rs) cover unknown actions, forged citations, extra fields, and overlong or invisible text. |
| AI summary cache | Generated text and citation targets stay in the account's local store. Saving rechecks consent and the context. An account purge invalidates pending writes as well as clearing saved summaries. Summary debug output omits the text and citations. | [Cache tests](../crates/fell-core/src/thread_summary.rs) cover account isolation, persistence, stale context, consent changes and purge. |
| AI summary replies | The validator requires the assigned context hash, strips invisible formatting, and resolves citation targets only from the captured context. It drops related background without a valid earlier-mail citation. Action items contain display text. | [Summary reply tests](../crates/fell-core/src/thread_summary/reply.rs) cover a mismatched hash, forged citations, invisible text, and extra fields. |
| Plain-English search input and replies | Translation hints are untrusted names from the requested account. Fell takes up to 32 labels in name order and 32 sender display names ranked by received mail count. The reply validator shares character limits with the typed search grammar and checks operators and dates. Search replies fold newlines and tabs into spaces and preserve joiners and variation selectors used for shaping. | [Translation contract tests](../crates/fell-core/src/search/plan/assistance.rs) cover account isolation, metadata limits and malformed plans. |
| AI task tool scopes | Scoped MCP sessions limit discovery and calls to their task profile and current agent grant. The one-thread profile pins the context request to its assigned thread. Triage can record suggestions through `annotate_thread`. | [MCP protocol tests](../crates/fell-mcp/src/protocol.rs) cover full agent grants, grant revocation, requests for another thread, and rejection of triage writes, draft edits and `request_send`. |
| Reader Ask | The panel attaches a read-only MCP session for the assigned conversation. It excludes related mail and checks current Ask consent, the harness override or panel default selected at launch, and the live Read grant on discovery and calls. | [MCP protocol tests](../crates/fell-mcp/src/protocol.rs) cover attempts to read other mail or mutate the mailbox, harness mismatch, and revocation on an active session. |
| AI triage context | The triage MCP profile serves one assigned thread. It checks the current read grant, triage consent, selected harness and captured context hash. Message text stays inside the untrusted email envelope. | [MCP protocol tests](../crates/fell-mcp/src/protocol.rs) cover consent, harness and thread mismatches, fixed options, and changed mail. |
| AI summary context | Summary reads check current account consent and require the configured override or the panel harness selected at launch. Reads use the assigned thread and context hash. The response keeps each citation key paired with the message selected for that hash. | [MCP protocol tests](../crates/fell-mcp/src/protocol.rs) cover missing or mismatched harness selection, consent revocation, an out-of-scope thread, and changed mail. |
| AI summary launch | The runner attaches one Fell MCP server with the summary profile for the task's account and sole thread ID. For Claude Code it passes a session allow rule for that server's `get_thread_context`. Permission requests received from the harness still end the task. | [ACP fixture tests](../crates/fell-agent/tests/host.rs) check server arguments, the exact allow rule, launch rejection for unrelated features, and the prompt's thread ID. |
| Draft assistance replies | Compose task specs accept one bounded body string containing a letter, number, punctuation mark, or visible symbol. Fell strips Unicode noncharacters and format controls, including tags and explicit direction controls. Combining marks, join controls, and variation selectors are kept for text shaping. Rewrite and Continue put the exact draft text inside an untrusted-content envelope. | [Compose task spec tests](../crates/fell-agent/src/draft_assist.rs) exercise the envelope, size limits, invisible text, and rejection of extra fields such as Bcc, attachments, or a requested operation. |
| Diagnostics | Fell's diagnostic logs and crash reports exclude mail text, tokens, credentials, and raw dependency errors. The panel can show a bounded harness stderr tail locally on request. The harness controls its own logging. | [Diagnostic log and crash tests](../crates/fell-core/src/diagnostics.rs) and the [MCP stdio log test](../crates/fell-mcp/tests/serve.rs) use synthetic sensitive strings. |
| Remote embedding API key | The key for a user-chosen embedding endpoint is stored in the desktop keyring under an entry scoped to the account and endpoint configuration, or read from an environment variable whose name the user gives. Settings keep only that reference. A locked or unavailable keyring is an error, never a plaintext fallback. The key type has no debug or display formatting, accepts only visible ASCII so it cannot add header lines, and no error carries it. Clearing the remote configuration deletes the keyring entry first and keeps the configuration if that fails. | [Key tests](../crates/fell-core/src/embedding_key.rs) cover store, replace, read and remove with an in-memory keyring, a locked keyring, account and configuration scoping, header-unsafe keys, clearing with a locked and an unlocked keyring, and a synthetic key absent from debug output and error text. |
| Remote embedding transport | `fell-embed-remote` posts only to the normalised `/embeddings` URL of the endpoint the user configured. It requires HTTPS with the system trust store. Plain HTTP needs a separate confirmation and is allowed only when the URL names a loopback or LAN address, and then connects only to the loopback or LAN addresses the name resolves to. Redirects are never followed, and responses are capped by size and a deadline. A response is used only as numbers. Fell checks the vector count, index fields, dimensions and finite values, then L2-normalises each vector. Errors name only the host and HTTP status. The crate has no chat or completion client and logs nothing. | [Endpoint tests](../crates/fell-embed-remote/src/endpoint.rs), [provider tests](../crates/fell-embed-remote/src/provider_tests.rs) with a scripted transport, and [loopback tests](../crates/fell-embed-remote/tests/loopback.rs) with a fake server cover public plain HTTP, the confirmation, redirects, retries, timeouts, malformed and oversize responses, and a synthetic key that appears only in the `Authorization` header. |

The send tests use in-process backends or synthetic loopback SMTP. The ACP
tests use a scripted harness. Run them with `cargo test --workspace --all-features`
on Linux or prefix that command with `fell-dev` on macOS.

`get_thread_context` checks the current read grant and uses the session's
account. Its text uses the same untrusted-content envelope as thread reads,
and its serialized reply uses the same 256 KiB limit. A `reply_to` lookup
requires the target to belong to that account and thread. This form returns
only same-thread mail and fails if the response cannot include the target.

The agent panel offers mail citations only from successful, verified Fell tool
results. It checks each ID in the session's account and checks it again on
activation. A citation opens local mail through the reader.

## Audit follow-ups

- Envelope mailbox metadata and action text while preserving identifiers
  agents need for follow-up calls. [#708](https://github.com/predmore/fell/issues/708)
- Decide how to account for writes across MCP sessions and restarts.
  [#709](https://github.com/predmore/fell/issues/709)
- Strip control characters from harness text and extend permission and
  notification coverage. [#710](https://github.com/predmore/fell/issues/710)
- Decide how the mode picker handles modes with unknown permission semantics.
  [#711](https://github.com/predmore/fell/issues/711)
- Expose collapsed destinations and off-screen agent edits before send
  confirmation. [#731](https://github.com/predmore/fell/issues/731)
