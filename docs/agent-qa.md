# Agent QA on Omarchy

Use your existing Proton Bridge account on Omarchy/Hyprland. Choose an installed harness in Fell and check its [mail access](agents.md#inside-the-panel) with `Space a g`. Start with Read only. Pick conversations you are comfortable sharing with that harness.

Use a harness you've already tried with the [demo scenario](agent-qa-scenarios.md). Keep Grok on synthetic mail while its [native tool permission issue (#917)](https://github.com/predmore/fell/issues/917) is open.

Keep **Settings → Accounts → Send changes to server** off while [the Bridge smoke test (#83)](https://github.com/predmore/fell/issues/83) is open. This keeps mailbox changes local. SMTP Send is a separate action. With write-back off, Fell saves its local Sent copy and any server copy depends on the account's Sent configuration.

1. **Ask about mail.** Open a known conversation and use `Space a p` to ask a question with a clear answer. Follow a citation chip and check that it selects the message that supports the answer. Ask a read-only question about two other threads you know and check the results. Read access for panel chat covers this account.
2. **Summarize and triage.** Ask the panel to summarize a long thread. Check its decisions, open questions and action items against the cited messages. Ask which unread threads need a reply today and verify the suggestions against the actual requests and deadlines. Keep Triage and background triage off for this pass. Once the [AI Settings UI (#775)](https://github.com/predmore/fell/issues/775) is available, repeat using Reader Ask (`A`) and Summarize conversation (`gS`) with their account opt-ins enabled.
3. **Draft and decline.** Grant Draft in addition to Read. Ask the panel to create a short QA draft addressed only to your own Proton address. Ask it to revise one sentence and open its draft for review. Check the body and recipient in Compose, then close it without sending. The edited draft should remain in Drafts and Sent should have no copy.
4. **Confirm one send to yourself.** Reopen that draft. Review To, Cc and Bcc, the subject and the final body. Click **Send** or press `Space m s` once in Compose. Check that one message arrives and one local Sent copy appears. The earlier declined request should produce no delivery.
5. **Check opt-out.** Turn off any AI features you enabled for the test and revoke the agent's Read and Draft scopes with `Space a g`. Check that the reader stops offering those AI actions. Ask for a different conversation and a new draft edit. Both operations should be unavailable.

Record your Fell version, harness and version, the first step that failed, and the elapsed time for each answer and send. Use demo mail for any screenshots or transcripts you share with a bug report.
