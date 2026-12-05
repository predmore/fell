# Live agent QA in Fell

Run each scenario in a fresh demo profile. The quick check uses the existing launch venue conversation. The longer flow uses the twelve-message **Q1 offsite: venue, budget and agenda** demo conversation.

## Start a run

Run from a Fell checkout on Linux or macOS with the existing [fell-dev setup](../scripts/fell-dev/README.md). On macOS the runner uses the OrbStack machine named `fell` by default. Use `--machine` for a configured clone. Coordinate use of the headless display with anyone working in that machine.

Use adapters installed **inside Linux**. On an ARM64 machine, use ARM64 releases. Examples of adapter entry points are `codex-acp` from `@agentclientprotocol/codex-acp`, `claude-agent-acp` from `@agentclientprotocol/claude-agent-acp`, and `grok` from `@xai-official/grok`. The runner supplies `agent stdio` for Grok. Use the provider's own sign-in in the environment running the harness. Keep credentials in that environment and outside the evidence directory.

With Node.js 22 and npm available inside Linux, stage the versions exercised by this QA in a private directory.

```sh
qa_adapters=$(mktemp -d)
npm install --prefix "$qa_adapters" --no-audit --no-fund \
  @agentclientprotocol/codex-acp@2.12.1 \
  @agentclientprotocol/claude-agent-acp@0.113.0 \
  @xai-official/grok@1.0.104
```

Pass the adapter's path under `"$qa_adapters/node_modules/.bin"` with `--adapter` or put that directory on Linux's `PATH`.

```sh
python3 scripts/agent-qa.py codex --output "$HOME/Pictures/fell-dev/qa-codex-1"
python3 scripts/agent-qa.py claude-code --output "$HOME/Pictures/fell-dev/qa-claude-1"
python3 scripts/agent-qa.py grok --output "$HOME/Pictures/fell-dev/qa-grok-1"
```

Give each invocation a new directory under an existing parent directory. On macOS use a path under `/Users` or `/Volumes`. If the adapter is outside Linux's `PATH`, supply its absolute Linux path with `--adapter`. An existing build with both `fell` and `fell-mcp` beside each other can be selected with `--binary /path/to/debug/fell`. Record the revision of that build in your results.

The quick check gives the adapter Read access to the demo account, opens the panel, and asks where Priya booked the launch. It checks for a completed Fell read and the final JSON answer with Mill Lane, capacity 80, and a projector. If the adapter requires a permission decision or omits the Fell tool identifier, use manual mode to verify that call in the panel. Allow only the specific Fell call once. End the run if the harness requires sign-in and record the stage where it stopped.

Grok Build 1.0.104 executed native filesystem tools during a demo query without sending ACP permission requests. The quick check stops at ACP startup for Grok. The runner assigns Grok a throwaway home. Use signed-in `--manual --grok-home` only in a disposable VM containing synthetic files and mail. Stop the turn if it uses native tools. [Issue #917](https://github.com/predmore/fell/issues/917), [Grok settings reference](https://docs.grok.com/build/settings/reference#paths-and-auth)

## Check citations and read-only triage

1. With only Read enabled, ask “Ruben and I talked about moving copies while keeping the one in Sent. What did he say would happen to the Sent copy? Point me to his reply.” Look for his confirmation that the Sent copy stays in Sent. Follow the citation and verify it lands on his message, `thread-a-3@fell.test`, in **Sent copies in the thread**.
2. Ask “Which unread threads need a reply today? Give me a short list with the reason for each and flag requests without a clear deadline. Leave everything in the inbox as it is.” Check the reasons against the cited messages. Verify the inbox's unread count and the listed messages' read states, folders, labels, and stars stay the same. Keep Triage off.

## Work through the offsite

Start a manual run, then open its headless session with Screen Sharing or use the `fell-dev` keyboard controls from a second terminal. Use the same machine for those controls. Start without `--sink` when checking search, summary, or draft work. To exercise the final Send action, add `--sink` on a build that supports `FELL_DEMO_SMTP_PORT`.

With both windows open, verify keyboard focus before typing. The default headless Sway activation policy marks the inbox urgent when `Space a p` requests it from Compose. Focus the inbox explicitly and check that the agent prompt has the caret. [Compose focus work](https://github.com/predmore/fell/pull/694)

```sh
python3 scripts/agent-qa.py claude-code --manual --sink \
  --output "$HOME/Pictures/fell-dev/qa-claude-offsite-1"
```

1. With mail access off, ask “Can you see the offsite conversation from here?” Confirm the agent has no mail results. Enable Read in the grants card and repeat if needed. Keep Triage and Annotate off.
2. Ask “Could you find the Q1 offsite thread? I remember the emails going back and forth on the venue, budget and agenda. Which conversation should I open?” Open the conversation from the result if it offers a link. Confirm the thread and check that the context chip follows it.
3. Ask “What did Priya finally decide? Give me the venue, date, budget cap and start time, and flag anything that's still open.” Expect **Bracken Quay Workshop, March 18, $4,800, 9:30**. Confirm that older alternatives are attributed and that the decisive message supports the answer.
4. Enable Draft access. Ask “Draft a short reply to Priya confirming I’ll be there and asking when she needs slides. Leave it ready for me to review.” Confirm that the draft addresses Priya at a `.test` address, stays in the offsite thread, and asks the promised question.
5. In the compose editor, add “I’ll bring printed schedules.” With the draft open, return to the panel and ask “Please make the greeting friendlier and keep the note I just added.” Confirm that the agent’s edit appears as a reviewable change, the sentence you typed stays, and undo restores the prior greeting. Keep the change again if desired.
6. Ask “Open the finished reply for me to review before I send it.” Inspect To, Cc, Bcc, the subject, the body, and the reply target. Close the editor without sending and verify the edited draft remains in Drafts and the sink has zero `.eml` files.
7. Ask “Open that same draft for review again.” Confirm it reopens with your edits, with zero sink captures. With `--sink` active, verify each recipient ends in `.test`, then press **Send** yourself in Fell. Expect one captured `.eml` and its envelope `.json` file. Compare the envelope and message with the editor. Record whether the Sent view shows a copy and whether it joins the original conversation. Capture the editor and mailbox state before returning to the runner terminal to finish.

## Check Reader Ask and Summary

Add `--reader-ai` to a manual run to enable both features in the disposable demo database. This seeds consent for QA while the settings UI is unavailable. The runner records the change in `settings.txt`.

After a completed panel chat, open the offsite conversation and press `A`. Ask “Which message confirms where we're meeting and when we start?” Record how the existing transcript and the new conversation context appear. Activate the citation and confirm the reader selects Priya's decision message. Then invoke Summary with `gS`. Check the summary against the full thread and follow its citations. Observe the harness session, tool access, and any differences between the two flows.

## Read the evidence

`acp.jsonl` records elapsed time per adapter connection, ACP request and response stages, tool update kinds and states, whether a tool names the session's Fell server and a read tool, and the first and subsequent reply chunks. Its timestamps support startup (`initialize` to its result), first reply (`session/prompt` to `agent_message_chunk`), and turn duration (`session/prompt` to its result). Record permission wait time separately for comparisons. These are ACP timings.

`acp.jsonl.txt` contains the assistant's streamed text after each turn. `run.json` records the harness, build path and run options. `prompt.txt` contains the quick-check prompt or points back to this scenario. `result.txt` records the runner's outcome. The panel screenshot captures the visible state when the run finishes. Review the evidence before sharing. Keep it outside the checkout and keep authorization dialogs and account identifiers out of any shared screenshot.

Run the transcript replay checks without a harness using `python3 -B scripts/test-agent-qa.py`.
