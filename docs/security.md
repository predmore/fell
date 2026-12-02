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
| Mail returned to an agent | Put mail-derived strings in untrusted-content envelopes. Bound total output as well as individual fields. Return attachment metadata only. Text transformations and envelopes communicate provenance. The permission and send boundaries still apply if an agent follows instructions from mail. | The [hostile-mail corpus](../crates/fell-mcp/src/corpus.rs) covers search, threads, subjects, snippets, bodies, display names, and attachment names. Coverage gaps are tracked below. |
| Local transport | MCP uses inherited stdio. Live Compose uses a Unix socket with mode `0600` in a private directory with mode `0700`. Neither path has an HTTP listener or a transport token. | [Draft hub tests](../crates/fell-core/src/compose/hub.rs), [workspace mode tests](../crates/fell-core/src/compose/workspace.rs), and [MCP stdio tests](../crates/fell-mcp/tests/serve.rs). |
| Writes | Read, triage, draft, and annotation permissions are separate per account and agent. Access defaults to off. New MCP enrollment grants read access by default and requires explicit write scopes. Tools check the current grant. The MCP mutation budget currently allows 30 calls per minute per session. | [Enrollment tests](../crates/fell-mcp/src/cli/tests.rs), [scope and mutation tests](../crates/fell-mcp/src/protocol.rs), and [live grant changes](../crates/fell-mcp/tests/serve.rs). |
| Permission UI | An actionable card comes from a typed permission request for the active ACP session and turn. The typed event also drives the fixed-text background notice. Fell recognizes its own tool calls by verified adapter fields and an exact session-specific server name. The mode picker requires a separate confirmation for recognized permission-skipping modes. | [ACP fixture tests](../crates/fell-agent/tests/host.rs), [panel permission tests](../crates/fell/src/agent_panel/session.rs), and [mode confirmation tests](../crates/fell/src/view/agent_panel/mode_picker.rs). |
| Diagnostics | Fell's diagnostic logs and crash reports exclude mail text, tokens, credentials, and raw dependency errors. The panel can show a bounded harness stderr tail locally on request. The harness controls its own logging. | [Diagnostic log and crash tests](../crates/fell-core/src/diagnostics.rs) use synthetic sensitive strings. |

The send tests use in-process backends or synthetic loopback SMTP. The ACP
tests use a scripted harness. Run them with `cargo test --workspace --all-features`
on Linux or prefix that command with `fell-dev` on macOS.

## Audit follow-ups

- Give live and offline draft responses the same provenance treatment.
  [#706](https://github.com/predmore/fell/issues/706)
- Bound aggregate success and error results across the tool registry.
  [#707](https://github.com/predmore/fell/issues/707)
- Envelope mailbox metadata and action text while preserving identifiers
  agents need for follow-up calls. [#708](https://github.com/predmore/fell/issues/708)
- Decide how to charge writes across MCP processes and draft review requests.
  [#709](https://github.com/predmore/fell/issues/709)
- Strip control characters from harness text and extend permission and
  notification coverage. [#710](https://github.com/predmore/fell/issues/710)
- Decide how the mode picker handles modes with unknown permission semantics.
  [#711](https://github.com/predmore/fell/issues/711)
- Validate the compose socket directory and lock at creation.
  [#712](https://github.com/predmore/fell/issues/712)
- Expose collapsed destinations and off-screen agent edits before send
  confirmation. [#731](https://github.com/predmore/fell/issues/731)
