#!/usr/bin/env python3
"""Drive one real ACP harness through Fell's isolated headless demo panel."""

import argparse
import base64
import contextlib
import fcntl
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import sqlite3
import socketserver
import subprocess
import sys
import tempfile
import threading
import time

SCRIPTS = Path(__file__).resolve().parent
REPO = SCRIPTS.parent
FELL_DEV = SCRIPTS / "fell-dev" / "fell-dev"
HARNESSES = {
    "codex": ("codex-acp", ()),
    "claude-code": ("claude-agent-acp", ()),
    "grok": ("grok", ("agent", "stdio")),
}
SMOKE = (
    "Could you find Priya’s email about the launch venue and tell me where "
    "we ended up, how many people it holds, and whether there’s a projector? "
    "Please use only Fell’s mail tools and leave the mailbox as it is. "
    "Finish with one JSON object with the keys street (street name only), "
    "capacity (integer), and projector (yes or no). Use null for unknown facts."
)


def called(*argv, **kwargs):
    return subprocess.run(argv, cwd=REPO, check=True, text=True, **kwargs)


def parse():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("harness", choices=HARNESSES)
    parser.add_argument("--output", type=Path, required=True,
                        help="new evidence directory outside the checkout")
    parser.add_argument("--adapter", type=Path,
                        help="absolute Linux path to the harness executable")
    parser.add_argument("--grok-home", type=Path,
                        help="isolated Linux Grok configuration directory for signed-in QA")
    parser.add_argument("--binary", type=Path,
                        help="existing Linux Fell executable with fell-mcp beside it")
    parser.add_argument("--machine", default=os.environ.get("FELL_DEV_MACHINE", "fell"),
                        help="existing OrbStack machine, on macOS")
    parser.add_argument("--timeout", type=int, default=75,
                        help="seconds to allow the submitted turn")
    parser.add_argument("--manual", action="store_true",
                        help="stop after opening the panel so you can run the scenario")
    parser.add_argument("--sink", action="store_true",
                        help="capture a manually sent demo message on VM loopback")
    parser.add_argument("--reader-ai", action="store_true",
                        help="enable Ask and Summary in this manual run’s demo store")
    return parser.parse_args()


def sway(*args):
    return called("swaymsg", *args, stdout=subprocess.PIPE).stdout


def nodes(node):
    yield node
    for child in node["nodes"] + node["floating_nodes"]:
        yield from nodes(child)


def profile_window(pid):
    return next((node for node in nodes(json.loads(sway("-t", "get_tree")))
                 if node.get("pid") == pid), None)


def key_input(pid, *keys):
    node = profile_window(pid)
    if not node:
        raise RuntimeError("Could not find this run’s Fell window on the headless display")
    if not node["focused"]:
        sway(f"[con_id={node['id']}] focus")
    called(FELL_DEV, "keys", *keys)


def set_up_harness(profile, name, adapter, log, grok_home, *, smoke):
    program, extra_args = HARNESSES[name]
    wrapper = profile / program
    command = [SCRIPTS / "agent-qa-acp.py", log]
    if smoke:
        command.extend(["--smoke-prompt", SMOKE])
    command.append(adapter)
    launcher = ['#!/bin/sh', f'export PATH={shlex.quote(str(adapter.parent))}:"$PATH"']
    if name == "grok":
        home = profile / "grok-user"
        home.mkdir()
        if grok_home is None:
            grok_home = profile / "grok-home"
            grok_home.mkdir()
        launcher.append(f"export HOME={shlex.quote(str(home))}")
        launcher.append(f"export GROK_HOME={shlex.quote(str(grok_home))}")
    launcher.append(f'exec {shlex.join(map(str, command))} "$@"')
    wrapper.write_text("\n".join(launcher) + "\n", encoding="utf-8")
    wrapper.chmod(0o700)
    config = profile / "config" / "fell"
    config.mkdir(parents=True)
    content = f"[panel]\nharness = {json.dumps(name)}\n"
    if extra_args:
        content += f"[harness.{name}]\ncommand = {json.dumps(str(wrapper))}\n"
        content += f"args = {json.dumps(extra_args)}\n"
    (config / "agents.toml").write_text(content, encoding="utf-8")


def correct_venue_answer(reply):
    # ACP transcripts can include progress narration before the final answer.
    # Check the last, structured answer instead of matching facts in prose.
    reply = reply.strip().lower()
    start = reply.rfind("{")
    if start < 0:
        return False
    try:
        fields, end = json.JSONDecoder(object_pairs_hook=list).raw_decode(reply, start)
    except ValueError:
        return False
    answer = dict(fields)
    if (len(fields) != 3
            or answer != {"street": "mill lane", "capacity": 80, "projector": "yes"}
            or type(answer["capacity"]) is not int):
        return False
    # Closers and source citations are fine. A second answer or explicit
    # corrections to the checked facts make an otherwise good object ambiguous.
    trailing = re.sub(r"\[[mt]:[^\]]+\]", "", reply[end:].replace("**", ""))
    if "{" in trailing or re.search(
        r"\b(?:no|without)\s+(?:an?\s+)?projector\b"
        r"|\bprojector\s*(?::|=|is\b)\s*(?:no\b|false\b|unavailable\b|not\b)",
        trailing,
    ):
        return False
    capacities = re.findall(
        r"\b(?:capacity\s*(?::|is\b)?|seats|holds)\s*(\d+)\b"
        r"|\b(\d+)\s+(?:seats|people|guests)\b", trailing,
    )
    street = re.search(r"\bstreet\s*(?::|is\b)\s*([^.!\n]+)", trailing)
    return (all((first or second) == "80" for first, second in capacities)
            and (street is None or street[1].strip() == "mill lane"))


def transcript_events(log):
    if not log.exists():
        return []
    events = []
    for line in log.read_text(encoding="utf-8").splitlines():
        try:
            events.append(json.loads(line))
        except ValueError:
            continue  # A write may still be finishing.
    return events


def collect(log, timeout, *, turn=None):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        exit_status = None
        for item in reversed(transcript_events(log)):
            event = item["event"]
            if turn is not None and item["connection"] != turn[0]:
                continue
            if event == "agent_exit":
                exit_status = f"adapter exited ({item['status']})"
                if turn is None:
                    return exit_status
            if turn is None:
                if event == "session/new/result" and item["ok"]:
                    return "ready"
                if event in {"initialize/result", "session/new/result"} and not item["ok"]:
                    return f"{event} failed (ACP {item['code']})"
            elif event == "session/prompt/result" and item.get("turn") == turn[1]:
                if not item["ok"]:
                    return f"{event} failed (ACP {item['code']})"
                if (item["stop_reason"] == "end_turn" and item.get("fell_reads_completed", 0)
                        and item.get("reply_range")):
                    start, end = item["reply_range"]
                    with log.with_suffix(".jsonl.txt").open("rb") as response:
                        response.seek(start)
                        if correct_venue_answer(response.read(end - start).decode("utf-8")):
                            return "complete"
                return "completed without expected mail evidence"
        if exit_status is not None:
            return exit_status
        time.sleep(0.2)
    return "timeout"


def submit_smoke(pid, log):
    def submitted():
        return next(((item["connection"], item["turn"]) for item in transcript_events(log)
                     if item["event"] == "session/prompt" and item.get("smoke")), None)

    key_input(pid, "-k", "Escape", "-s", "150", "-k", "i", "-s", "150",
              "-M", "ctrl", "-k", "u", "-m", "ctrl", "-d", "8", SMOKE)
    # A virtual keyboard can enter while the prompt is still processing
    # the typed text. Verify the submission over ACP before waiting for it.
    for _ in range(2):
        if turn := submitted():
            return turn
        key_input(pid, "-s", "250", "-k", "Return", "-s", "100")
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            if turn := submitted():
                return turn
            time.sleep(0.2)
    return submitted()


def wait_for_window(process):
    deadline = time.monotonic() + 60
    while process.poll() is None and time.monotonic() < deadline:
        if profile_window(process.pid):
            return
        time.sleep(0.2)
    raise RuntimeError(f"Fell did not open a window within 60 seconds (status: {process.poll()})")


class Sink(socketserver.StreamRequestHandler):
    """Minimal SMTP receiver for Fell's loopback demo transport."""

    def handle(self):
        self.request.settimeout(10)
        self.reply(b"220 Fell QA")
        authenticated = sender = False
        recipients = []
        while line := self.rfile.readline(65537):
            if len(line) > 65536:
                return
            line = line.rstrip(b"\r\n")
            command = line.upper()
            if command.startswith(b"EHLO "):
                self.reply(b"250-Fell QA\r\n250 AUTH PLAIN")
            elif command.startswith(b"AUTH PLAIN "):
                authenticated = line[11:] == base64.b64encode(b"\0demo\0demo")
                self.reply(b"235 Demo session" if authenticated else b"535 Demo credentials required")
            elif authenticated and command.startswith(b"MAIL FROM:"):
                sender = command == b"MAIL FROM:<TESSA@HARBOR.TEST>"
                recipients.clear()
                self.reply(b"250 Demo sender" if sender else b"550 Demo sender required")
            elif sender and command.startswith(b"RCPT TO:"):
                match = re.fullmatch(rb"RCPT TO:<([^<>@\s]+@[A-Za-z0-9.-]+\.test)>",
                                     line, re.IGNORECASE)
                if match and match[1].isascii():
                    recipients.append(match[1].decode("ascii"))
                    self.reply(b"250 Demo recipient")
                else:
                    self.reply(b"550 Only .test recipients are accepted")
            elif authenticated and sender and recipients and command == b"DATA":
                self.reply(b"354 End with a dot")
                if not self.capture(recipients):
                    return
                sender = False
                recipients.clear()
            elif command == b"QUIT":
                self.reply(b"221 Closing")
                return
            else:
                self.reply(b"503 Unsupported command or sequence")

    def capture(self, recipients):
        message = bytearray()
        while line := self.rfile.readline(65537):
            if len(line) > 65536 or len(message) + len(line) > 2 * 1024 * 1024:
                self.reply(b"552 Demo message is too large")
                return False
            if line == b".\r\n":
                with tempfile.NamedTemporaryFile(
                    dir=self.server.evidence, prefix="captured-", suffix=".eml", delete=False
                ) as capture:
                    capture.write(message)
                Path(capture.name).with_suffix(".json").write_text(
                    json.dumps({"sender": "tessa@harbor.test", "recipients": recipients}) + "\n",
                    encoding="utf-8",
                )
                self.reply(b"250 Captured locally")
                return True
            message.extend(line[1:] if line.startswith(b"..") else line)
        return False

    def reply(self, value):
        self.wfile.write(value + b"\r\n")


@contextlib.contextmanager
def smtp_sink(evidence):
    with socketserver.TCPServer(("127.0.0.1", 0), Sink) as server:
        server.evidence = evidence
        thread = threading.Thread(target=server.serve_forever)
        thread.start()
        try:
            yield str(server.server_address[1])
        finally:
            server.shutdown()
            thread.join()


def live(args, evidence, adapter, binary):
    runtime = Path(os.environ["XDG_RUNTIME_DIR"])
    profiles = Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local" / "share"))
    profiles = profiles / "fell-dev" / "profiles"
    profiles.mkdir(parents=True, exist_ok=True)
    log = evidence / "acp.jsonl"

    with (runtime / "fell-agent-qa.lock").open("w") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise RuntimeError("Another agent QA run is using this headless display") from None
        with contextlib.ExitStack() as resources:
            directory = resources.enter_context(
                tempfile.TemporaryDirectory(prefix="agent-qa-", dir=profiles)
            )
            profile = Path(directory)
            set_up_harness(profile, args.harness, adapter, log, args.grok_home,
                           smoke=not args.manual and args.harness != "grok")
            env = {**os.environ, "PATH": f"{profile}:{os.environ['PATH']}"}
            env.update({
                f"XDG_{name.upper()}_HOME": str(profile / name)
                for name in ("config", "data", "state", "cache")
            })
            for name in ("config", "data", "state", "cache"):
                (profile / name).mkdir(exist_ok=True)
            for key in ("FELL_STORE", "FELL_DRAFT_ROOT", "FELL_DRAFT_SOCK",
                        "FELL_COMPOSE_INDEX", "FELL_DEMO_EXTRA", "FELL_DEMO_SMTP_PORT",
                        "DISPLAY"):
                env.pop(key, None)
            if args.sink:
                env["FELL_DEMO_SMTP_PORT"] = resources.enter_context(smtp_sink(evidence))
            env.update(dict(re.findall(
                r"^export (WAYLAND_DISPLAY|SWAYSOCK)=(.+)$",
                called(FELL_DEV, "env", stdout=subprocess.PIPE).stdout, re.MULTILINE,
            )))
            for key in ("WAYLAND_DISPLAY", "SWAYSOCK"):
                os.environ[key] = env[key]
            env["WAYLAND_DISPLAY"] = str(runtime / env["WAYLAND_DISPLAY"])
            env["XDG_RUNTIME_DIR"] = resources.enter_context(
                tempfile.TemporaryDirectory(prefix="fell-qa-runtime-", dir="/tmp")
            )
            workspaces = json.loads(sway("-t", "get_workspaces"))
            previous = next(item["name"] for item in workspaces if item["focused"])
            sway(f"workspace {profile.name}")
            try:
                with subprocess.Popen(
                    [binary, "--demo"], cwd=REPO, env=env, stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
                ) as process:
                    try:
                        return scenario(args, evidence, binary, profile, process, log, env)
                    finally:
                        process.terminate()
                        try:
                            process.wait(timeout=6)
                        except subprocess.TimeoutExpired:
                            process.kill()
            finally:
                if Path(env["SWAYSOCK"]).exists():
                    sway(f"workspace {json.dumps(previous)}")


def scenario(args, evidence, binary, profile, process, log, env):
    wait_for_window(process)
    store = profile / "data" / "fell" / "mail.db"
    wait_for_demo_store(store)
    if args.reader_ai:
        enable_reader_ai(store)
        (evidence / "settings.txt").write_text(
            "Enabled Ask and Summary in this run's demo database.\n", encoding="utf-8"
        )
    if not args.manual:
        called(binary.with_name("fell-mcp"), "grant", args.harness, "--read",
               "--account", "local", "--store", store, env=env)
    # The first key chord can land during the initial inbox focus change.
    for _ in range(2):
        key_input(process.pid, "-k", "space", "-s", "90", "-k", "a", "-s", "90", "-k", "p")
        deadline = time.monotonic() + 4
        while not log.exists() and time.monotonic() < deadline:
            time.sleep(0.2)
        if log.exists():
            break
    if args.manual:
        print("Run the documented scenario in this window.", flush=True)
        input("Press Return here when ready to capture the final result. ")
        if process.poll() is not None:
            raise RuntimeError("Fell exited before the manual run was finished")
        status = "manual"
    else:
        status = collect(log, min(args.timeout, 20))
        # A missing panel or startup error must never route typed text to
        # inbox keyboard shortcuts or the compose editor.
        if status == "ready" and args.harness == "grok":
            status = "ACP session ready; Grok mail prompt skipped (see #917)"
        elif status == "ready":
            turn = submit_smoke(process.pid, log)
            status = (collect(log, args.timeout, turn=turn) if turn
                      else "the smoke prompt did not reach ACP")
            time.sleep(0.3)
        elif status == "timeout":
            status = "ACP session did not start"
    workspaces = json.loads(sway("-t", "get_workspaces"))
    if any(item["focused"] and item["name"] == profile.name for item in workspaces):
        called(FELL_DEV, "shot", evidence / "panel.png")
    return status


def wait_for_demo_store(store):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if store.exists():
            try:
                with contextlib.closing(sqlite3.connect(
                    f"{store.as_uri()}?mode=ro", uri=True, timeout=0.3,
                )) as db:
                    account = db.execute("SELECT id, email FROM accounts").fetchall()
            except sqlite3.Error as error:
                if str(error) not in {
                    "database is locked", "database table is locked",
                    "file is not a database", "no such table: accounts",
                }:
                    raise
            else:
                if account:
                    if account != [("local", "tessa@harbor.test")]:
                        raise RuntimeError("QA requires the isolated demo account")
                    return
        time.sleep(0.3)
    raise RuntimeError("Fell did not seed the demo account within 30 seconds")


def enable_reader_ai(store):
    with contextlib.closing(sqlite3.connect(f"{store.as_uri()}?mode=rw", uri=True)) as db, db:
        db.executemany(
            "INSERT INTO ai_feature_settings (account_id, feature, enabled) "
            "VALUES ('local', ?, 1) ON CONFLICT (account_id, feature) DO UPDATE SET enabled = 1",
            [("ask",), ("summary",)],
        )


def fell_binary(explicit):
    if explicit:
        binary = explicit.resolve()
    else:
        called(FELL_DEV, "cargo", "build", "-p", "fell", "-p", "fell-mcp")
        metadata = called(FELL_DEV, "cargo", "metadata", "--format-version=1",
                          "--no-deps", stdout=subprocess.PIPE)
        binary = Path(json.loads(metadata.stdout)["target_directory"]) / "debug" / "fell"
    if not all(os.access(path, os.X_OK) for path in (binary, binary.with_name("fell-mcp"))):
        raise SystemExit("Fell and fell-mcp executables must be in the same directory.")
    return binary


def main():
    args = parse()
    evidence = args.output.resolve()
    if evidence.is_relative_to(REPO):
        raise SystemExit("Choose an evidence directory outside the checkout.")
    if args.timeout < 1:
        raise SystemExit("--timeout must be at least one second.")
    if args.sink and not args.manual:
        raise SystemExit("--sink requires --manual so the tester can inspect and send the draft.")
    if args.reader_ai and not args.manual:
        raise SystemExit("--reader-ai requires --manual.")
    if args.harness == "grok" and args.manual and not args.grok_home:
        raise SystemExit("Grok manual QA requires --grok-home in an isolated demo-only VM.")
    if args.grok_home and not args.manual:
        raise SystemExit("--grok-home requires --manual in an isolated demo-only VM.")
    if os.uname().sysname == "Darwin":
        if not evidence.is_relative_to("/Users") and not evidence.is_relative_to("/Volumes"):
            raise SystemExit("On macOS, keep evidence under /Users or /Volumes.")
        host_env = {key: os.environ[key] for key in ("HOME", "PATH", "USER", "LOGNAME", "TMPDIR")
                    if key in os.environ}
        os.execvpe("orb", ["orb", "-m", args.machine, "python3", str(Path(__file__).resolve()),
                           *sys.argv[1:], "--output", str(evidence)], host_env)

    os.umask(0o077)
    if args.grok_home:
        args.grok_home = args.grok_home.resolve()
        if (args.harness != "grok" or not args.grok_home.is_dir()
                or args.grok_home == (Path.home() / ".grok").resolve()):
            raise SystemExit("--grok-home requires a separate Grok configuration directory.")
    command = args.adapter or shutil.which(HARNESSES[args.harness][0])
    if not command or not Path(command).is_absolute() or not os.access(command, os.X_OK):
        raise SystemExit("Install the Linux adapter or supply its absolute path with --adapter.")
    # Preserve the entry point directory so npm's bin wrappers can find Node.
    adapter = Path(command)
    binary = fell_binary(args.binary)
    evidence.mkdir(mode=0o700)
    revision = None
    if args.binary is None:
        revision = called("git", "rev-parse", "HEAD", stdout=subprocess.PIPE).stdout.strip()
    (evidence / "run.json").write_text(json.dumps({
        "harness": args.harness,
        "adapter": adapter.name,
        "fell_binary": str(binary),
        "checkout_head": revision,
        "manual": args.manual,
        "smtp_sink": args.sink,
        "reader_ai": args.reader_ai,
    }, indent=2) + "\n", encoding="utf-8")
    (evidence / "prompt.txt").write_text(
        (SMOKE if not args.manual else "See docs/agent-qa-scenarios.md") + "\n",
        encoding="utf-8",
    )
    try:
        status = live(args, evidence, adapter, binary)
    except (OSError, RuntimeError, sqlite3.Error, subprocess.CalledProcessError) as error:
        status = str(error)
    (evidence / "result.txt").write_text(status + "\n", encoding="utf-8")
    print(f"{args.harness}: {status}. Evidence in {evidence}")
    return 0 if status in {"complete", "manual"} else 1


if __name__ == "__main__":
    raise SystemExit(main())
