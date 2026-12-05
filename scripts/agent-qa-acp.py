#!/usr/bin/env python3
"""Record a narrow ACP transcript while relaying Fell's stdio unchanged."""

import json
import os
import re
import subprocess
import sys
import threading
import time

METHODS = {"initialize", "session/new", "session/prompt", "session/request_permission"}
UPDATES = {"agent_message_chunk", "tool_call", "tool_call_update"}
CODE = re.compile(
    r"https?://\S+|(?=[\w-]{24,}\b)(?=[\w-]*[0-9])[\w-]+"
    r"|[\w.+%-]+@(?:[\w-]+\.)+(?!test\b)[a-zA-Z]{2,}",
    re.IGNORECASE,
)


class Transcript:
    def __init__(self, output, reply_path):
        self.output = output
        self.reply_path = reply_path
        self.chunks = []
        self.remaining = 64 * 1024
        self.start = time.monotonic()
        self.requests = {}
        self.fell_reads = {}
        self.fell_read_names = set()
        self.lock = threading.Lock()

    def record(self, **fields):
        print(json.dumps({"connection": os.getpid(),
                          "seconds": round(time.monotonic() - self.start, 3), **fields}),
              file=self.output, flush=True)

    def write_reply(self):
        if self.chunks:
            with open(self.reply_path, "a", encoding="utf-8") as response:
                print(CODE.sub("[redacted]", "".join(self.chunks)), file=response)
            self.chunks.clear()
        self.remaining = 64 * 1024

    def receive(self, line, from_fell):
        try:
            message = json.loads(line)
        except (ValueError, UnicodeError):
            return  # Provider stderr and non-ACP stdout are never saved.
        if not isinstance(message, dict):
            return
        with self.lock:
            try:
                self.event(message, from_fell)
            except (AttributeError, KeyError, TypeError):
                pass  # Preserve transport if an unexpected ACP shape arrives.

    def event(self, message, from_fell):
        method = message.get("method")
        if isinstance(method, str):
            if method in METHODS:
                if from_fell:
                    self.requests[message["id"]] = method
                    if method == "session/new":
                        self.fell_read_names = {
                            f"mcp__{server['name']}__{tool}"
                            for server in message["params"]["mcpServers"]
                            if re.fullmatch(r"fell_[0-9a-f]{16}", server["name"])
                            for tool in ("search", "read_thread", "get_thread_context")
                        }
                    elif method == "session/prompt":
                        self.fell_reads.clear()
                self.record(event=method, direction="fell" if from_fell else "agent")
            if method == "session/update" and not from_fell:
                self.update(message.get("params", {}).get("update", {}))
            return
        if from_fell:
            return
        method = self.requests.pop(message.get("id"), None)
        if method:
            error = message.get("error", {})
            result = message.get("result", {})
            evidence = {}
            if method == "session/prompt":
                self.write_reply()
                evidence["fell_reads_completed"] = sum(
                    status == "completed" for status in self.fell_reads.values()
                )
            self.record(event=method + "/result", ok="error" not in message,
                        code=error.get("code"), stop_reason=result.get("stopReason"), **evidence)

    def update(self, update):
        kind = update.get("sessionUpdate")
        if kind not in UPDATES:
            return
        if kind == "agent_message_chunk":
            content = update.get("content", {})
            if content.get("type") == "text":
                chunk = content.get("text", "")[:self.remaining]
                if chunk:
                    self.chunks.append(chunk)
                    self.remaining -= len(chunk)
                self.record(event=kind)
        else:
            tool_id = update["toolCallId"]
            name = update.get("name")
            status = update.get("status")
            if name in self.fell_read_names:
                self.fell_reads.setdefault(tool_id, None)
            elif name is not None:
                self.fell_reads.pop(tool_id, None)
            if tool_id in self.fell_reads and status is not None:
                self.fell_reads[tool_id] = status
            self.record(event=kind, kind=update.get("kind"), status=status,
                        fell_read=tool_id in self.fell_reads)


def pump(source, target, transcript, from_fell):
    try:
        for line in source:
            transcript.receive(line, from_fell)
            target.write(line)
            target.flush()
    except (BrokenPipeError, OSError):
        pass
    finally:
        target.close()


def main():
    log, *command = sys.argv[1:]
    # Keep raw chunks in memory until turn end so redaction can see tokens
    # and URLs that arrive in more than one chunk.
    with open(log, "a", encoding="utf-8") as output:
        transcript = Transcript(output, log + ".txt")
        with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.DEVNULL) as agent:
            threading.Thread(target=pump,
                             args=(sys.stdin.buffer, agent.stdin, transcript, True),
                             daemon=True).start()
            pump(agent.stdout, sys.stdout.buffer, transcript, False)
            transcript.write_reply()
            transcript.record(event="agent_exit", status=agent.wait())


if __name__ == "__main__":
    main()
