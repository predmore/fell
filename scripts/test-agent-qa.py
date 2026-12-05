"""Replay the automated demo runner with synthetic ACP traffic."""

import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


def load(filename):
    spec = importlib.util.spec_from_file_location(filename, Path(__file__).with_name(filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


qa = load("agent-qa.py")
acp = load("agent-qa-acp.py")
ANSWER = '{"street": "Mill Lane", "capacity": 80, "projector": "yes"}'


class SmokeTest(unittest.TestCase):
    def test_grok_rejects_manual_mode_before_vm_launch(self):
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / "evidence"
            args = ["agent-qa.py", "grok", "--manual", "--output", str(output)]
            with (patch.object(sys, "argv", args), patch.object(qa.os, "execvpe") as launch,
                  self.assertRaisesRegex(SystemExit, "Grok QA is limited to ACP startup")):
                qa.main()
            launch.assert_not_called()
            self.assertFalse(output.exists())

    def test_grok_startup_exit_status_without_a_mail_grant_or_prompt(self):
        for ready in (True, False):
            with self.subTest(ready=ready), tempfile.TemporaryDirectory() as temporary:
                profile = Path(temporary)
                log = profile / "acp.jsonl"
                log.write_text(json.dumps({
                    "event": "session/new/result", "ok": ready, "code": -32000,
                }) + "\n", encoding="utf-8")
                evidence = profile / "evidence"
                args = ["agent-qa.py", "grok", "--output", str(evidence),
                        "--adapter", sys.executable, "--binary", "/demo/fell"]

                def run_scenario(args, evidence, _adapter, binary):
                    return qa.scenario(args, evidence, binary, profile,
                                       SimpleNamespace(pid=1), log, {})

                with (patch.object(sys, "argv", args),
                      patch.object(qa.os, "uname", return_value=SimpleNamespace(sysname="Linux")),
                      patch.object(qa.os, "umask"),
                      patch.object(qa, "fell_binary", return_value=Path("/demo/fell")),
                      patch.object(qa, "live", side_effect=run_scenario),
                      patch.object(qa, "wait_for_window"), patch.object(qa, "wait_for_demo_store"),
                      patch.object(qa, "called") as called, patch.object(qa, "key_input"),
                      patch.object(qa, "sway", return_value="[]"),
                      patch.object(qa, "submit_smoke") as submit, patch("builtins.print")):
                    self.assertEqual(qa.main(), 0 if ready else 1)
                status = "Grok mail prompt skipped" if ready else "session/new/result failed"
                self.assertIn(status, (evidence / "result.txt").read_text(encoding="utf-8"))
                called.assert_not_called()
                submit.assert_not_called()

    def test_venue_facts_with_and_without_trailing_text(self):
        self.assertTrue(qa.correct_venue_answer(ANSWER))
        self.assertTrue(qa.correct_venue_answer(
            "I found the booking.\n```json\n" + ANSWER + "\n```\n[m:venue-3@fell.test] Hope this helps!"
        ))
        for wrong in (
            ANSWER.replace("80", "180"),
            ANSWER.replace("80", "800"),
            ANSWER.replace('"yes"', '"no"'),
            ANSWER.replace('"yes"', '"no", "projector": "yes"'),
            ANSWER + "\nActually it seats 180.",
            ANSWER + "\nThere is no projector.",
            ANSWER + "\nThere is not a projector.",
            ANSWER + "\nThey booked it without any projector.",
            ANSWER + "\nIt does not have a projector.",
            ANSWER + "\nSorry, not Mill Lane — we booked Oak Road.",
            ANSWER + "\nThe limit is roughly a hundred.",
            ANSWER + "\nStreet: Main Street.",
            "Does the Mill Lane hall hold 80 and have a projector?",
        ):
            with self.subTest(reply=wrong):
                self.assertFalse(qa.correct_venue_answer(wrong))

    def test_submit_and_collect_the_matching_turn(self):
        with tempfile.TemporaryDirectory() as temporary:
            log = Path(temporary) / "acp.jsonl"
            with log.open("w", encoding="utf-8") as output:
                recorder = acp.Transcript(output, log.with_suffix(".jsonl.txt"), qa.SMOKE)
                server = "fell_0123456789abcdef"

                def request(number, method, **params):
                    recorder.receive(json.dumps({"id": number, "method": method, "params": params}), True)

                def prompt(number, text):
                    request(number, "session/prompt", prompt=[{"type": "text", "text": text}])

                def reply(number, text):
                    recorder.update({"sessionUpdate": "tool_call", "toolCallId": str(number),
                                     "name": f"mcp__{server}__search", "status": "completed"})
                    recorder.update({"sessionUpdate": "agent_message_chunk",
                                     "content": {"type": "text", "text": text}})
                    recorder.receive(json.dumps({
                        "id": number, "result": {"stopReason": "end_turn"}
                    }), False)

                request(1, "session/new", mcpServers=[{"name": server}])
                recorder.receive('{"id":1,"result":{}}', False)
                self.assertEqual(qa.collect(log, 1), "ready")
                prompt(2, "An unrelated question")
                reply(2, "Earlier reply with non-ASCII text: ☕")

                def key_input(_pid, *keys):
                    if "Return" in keys:
                        prompt(3, qa.SMOKE)

                with patch.object(qa, "key_input", side_effect=key_input) as keys:
                    turn = qa.submit_smoke(1, log)
                self.assertEqual(turn, (os.getpid(), 2))
                self.assertEqual(keys.call_count, 2)  # Type once, then submit once.

                reply(3, ANSWER + "\nHope this helps!")
                prompt(4, "A later question")
                reply(4, "An unrelated reply")
                recorder.record(event="agent_exit", status=0)
                self.assertEqual(qa.collect(log, 1, turn=turn), "complete")
                self.assertEqual(qa.collect(log, 1, turn=(os.getpid(), 3)),
                                 "completed without expected mail evidence")
                self.assertNotIn(qa.SMOKE, log.read_text(encoding="utf-8"))

    def test_partial_prompt_does_not_stop_submit_retry(self):
        events = []
        now = 0.0

        def key_input(_pid, *keys):
            if "Return" in keys:
                turn = len(events) + 1
                events.append({"event": "session/prompt", "connection": 1,
                               "turn": turn, "smoke": turn == 2})

        def sleep(seconds):
            nonlocal now
            now += seconds

        with (patch.object(qa, "transcript_events", return_value=events),
              patch.object(qa, "key_input", side_effect=key_input) as keys,
              patch.object(qa.time, "monotonic", side_effect=lambda: now),
              patch.object(qa.time, "sleep", side_effect=sleep)):
            self.assertEqual(qa.submit_smoke(1, None), (1, 2))
        self.assertEqual(keys.call_count, 3)  # Type, submit, then retry after the partial turn.


if __name__ == "__main__":
    unittest.main()
