# Proton Bridge write-back rerun

Use an isolated Fell profile on Omarchy with the candidate build and the
same Bridge test account open in Proton web and on a phone. The timed run
starts after Fell finishes its initial sync. Measure fresh-sync WAL growth
separately. Record the Fell commit, Bridge version, and both Proton client
versions. Keep `save_sent = "auto"` and enable write-back only for the test
account.

## Fixture preflight

Create fixtures in Proton web so their starting state exists on the server.
Give each single-message conversation a unique subject such as
`Fell QA R2 Flags`, using a new run identifier on each attempt. Keep the
messages separate from real mail and previous test runs.

| Fixture | Placement and starting state |
| --- | --- |
| Flags | Inbox in web, phone, and Fell. Start unread, unstarred, and without the test label. Check its Inbox placement again before pressing a flag key. |
| Label | Create a new label in Proton web. Leave one disposable message in Inbox for adding and removing the label. |
| Custom folder | Create a new folder and put one disposable marker in it. Sync Fell and check that the folder appears in the Move picker. |
| Confirmed delete | Put two disposable messages in Trash, with distinct subjects such as `Fell QA R2 Purge` and `Fell QA R2 Keep`. Verify both in web, phone, and Fell. |
| Send | Use a fresh subject and a test recipient that can independently confirm delivery. Have a small, non-sensitive attachment ready. |
| Conflict | Save a separate draft in web with a unique subject. Confirm the same starting revision appears in Fell and on the phone. |

If a fixture is missing, correct its placement in Proton web and sync Fell
with `Space s` before continuing. Record whether the remaining discrepancy
is in Fell or on the server. For purge, press `#`, verify the exact subject
and the stated server effect, and cancel once with Escape. Reopen the prompt
and press `y` only for the disposable Purge message. Check both Trash
messages in web and on the phone. Record **local only** if the confirmation
keeps the server copy.

## Isolate Send and Drafts cleanup

1. Save a draft from Fell. Verify its subject, one body revision, and the
   attachment in Proton Drafts. Keep the Bridge connection stable for this
   step, with the relay and any edit or send automation out of the path.
2. If exercising a pre-send edit, make it in Fell and verify the saved
   revision before Send. Send once from Fell and record the time and the
   compose outcome. Leave the draft alone after that.
3. Verify one delivery with the recipient, one Sent copy in Proton, and the
   old draft cleared. Check Sent and Drafts again after a refresh and after
   60 seconds. Use the sent Message-ID to identify the same delivery if
   several conversations have similar subjects. Record counts and times
   without posting raw headers or message contents.
4. If Fell reports Sent and a copy disappears or the draft stays, stop
   this test. Record the redacted diagnostic dispatch commands and whether
   Bridge or Fell was restarted. A confirmed delivery should never be
   retried to repair Sent filing.

Use a different draft for the offline conflict check. Stop or disconnect
Fell from Bridge, save one revision in Fell, and save visibly different
text on the phone. Reconnect and check that both versions survive and
that Fell marks and reports the conflict. Check readability in the
phone's light and dark composer views before sending any fixture.

## Measure fresh-sync WAL growth

Use a fresh isolated profile with the mailbox database path noted before
starting Fell. For the original account this is normally
`${XDG_DATA_HOME:-$HOME/.local/share}/fell/mail.db`, unless `FELL_STORE`
redirects it. On Linux, run this read-only sampler in a second terminal
with `MAIL_DB` set to that database's actual path.

```sh
while :; do
    bytes=$(stat -c %s -- "${MAIL_DB}-wal" 2>/dev/null) || bytes=0
    printf '%s %s\n' "$(date -Iseconds)" "$bytes"
    sleep 1
done
```

Stop it after initial sync finishes. Record the highest sample, where in
sync it occurred, and any relay disconnects or restarts. Compare with
67,108,864 bytes (64 MiB). Leave checkpointing to Fell while sampling.

Leave write-back Off after the run. Post pass, fail, or blocked for each
rerun item on [#83](https://github.com/predmore/fell/issues/83). Link the
relevant blocker from [#665](https://github.com/predmore/fell/issues/665).
