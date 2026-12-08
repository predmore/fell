#!/usr/bin/env python3
"""Replay the inbox on a synthetic store under an isolated Xvfb and Weston."""

import argparse
from contextlib import closing, contextmanager
import json
import math
import os
from pathlib import Path
import re
import sqlite3
from statistics import median
import subprocess
import sys
import tempfile
import time


@contextmanager
def running(command, **kwargs):
    with subprocess.Popen(command, **kwargs) as child:
        try:
            yield child
        finally:
            if child.poll() is None:
                child.terminate()
                try:
                    child.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    child.kill()


def wait_for(child, description, condition, timeout=15):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline and child.poll() is None:
        result = condition()
        if result:
            return result
        time.sleep(0.03)
    raise RuntimeError(f"timed out waiting for {description} (exit status {child.poll()})")


def copy_fixture(source, path):
    # The fixture must be quiescent: closed by every writer and fully
    # checkpointed, as `fell-bench --seed` leaves it. An immutable connection
    # reads it without locking or creating SQLite sidecars, but it ignores
    # frames still in the WAL, so a live or crashed writer's database could
    # pass the row check with a stale snapshot. Refuse one with a non-empty WAL.
    wal = source.with_name(source.name + "-wal")
    if wal.exists() and wal.stat().st_size > 32:
        raise ValueError(f"{source} has uncheckpointed WAL frames; close every writer and checkpoint it first")
    with closing(sqlite3.connect(source.as_uri() + "?mode=ro&immutable=1", uri=True)) as db:
        count, examples = db.execute(
            "SELECT count(*), sum(from_email LIKE '%@bench.test') FROM messages"
        ).fetchone()
        if (count, examples) != (100_000, 100_000):
            raise ValueError("expected the synthetic 100,000-message fell-bench fixture")
        with closing(sqlite3.connect(path)) as copy:
            db.backup(copy)


def read_events(path):
    # The last line may be in progress while the app is still running.
    complete = path.read_text().rpartition("\n")[0]
    return [json.loads(line) for line in complete.splitlines()]


def same_action(expected, actual):
    # The replay baseline is the base commit. It still labels Ctrl-d
    # "Page down"; this branch labels the same key "Half page down".
    return actual == expected or (expected == "Half page down" and actual == "Page down")


def describe(name, samples):
    if not samples:
        print(f"{name}: no samples")
        return None, None
    samples = sorted(samples)
    p50 = samples[math.ceil(len(samples) * 0.50) - 1]
    p95 = samples[math.ceil(len(samples) * 0.95) - 1]
    print(f"{name}: {len(samples)} keys, p50 {p50:.3f} ms, p95 {p95:.3f} ms, "
          f"max {samples[-1]:.3f} ms")
    return p50, p95


def replay_batches(args):
    navigation_delay = 125 if args.software_ci else 45
    reader = [("Return", "Open conversation"), ("ctrl+d", "Half page down"),
              ("Escape", "Back to list")]
    archive = [("e", "Archive"), ("u", "Undo")]
    search = [("slash", "Search mail")] + [(key, "Edit search") for key in "boile"]
    batches = [(navigation_delay, [("j", "Next")] * 200)]
    if args.repeat_actions or args.baseline_trace is not None:
        # Sample different conversations. Escape, Undo and gi restore the
        # inbox, and Escape after a query clears search before the next one.
        folders = [("g", "Inbox input"), ("s", "Go to Sent"),
                   ("g", "Inbox input"), ("i", "Go to Inbox")]
        batches.extend([
            (250, (reader + [("j", "Next")]) * 7),
            (250, archive * 7),
            (250, folders * 7),
        ])
        if args.search:
            batches.append((125, (search + [("Escape", "Inbox input")]) * 7))
    else:
        batches.append((300, reader + archive))
        if args.search:
            batches.append((70, search))
    return batches


def report(events, replay_keys, *, require_presentation):
    received = {e["key_id"]: e["action"] for e in events if e["event"] == "key_received"}
    painted = {e["key_id"]: e["latency_ms"] for e in events if e["event"] == "key_painted"}
    presented = {e["key_id"]: e["latency_ms"] for e in events if e["event"] == "key_presented"}
    startup = {e["event"]: e["at_ms"] for e in events if "key_id" not in e}
    for name in (
        "window_created", "first_paint", "first_frame_presented",
        "usable_inbox_paint", "usable_inbox_presented",
    ):
        if name in startup:
            print(f"{name.replace('_', ' ')}: {startup[name]:.3f} ms")
    describe("CPU paint", painted.values())
    frame_p50, frame_p95 = describe("Compositor presentation", presented.values())
    discarded = sum(e["event"] == "presentation_commit_discarded" for e in events)
    if discarded:
        print(f"Discarded Wayland feedback requests: {discarded}")
    expected_actions = [action for _, action in replay_keys]
    actions = list(received.values())
    if painted.keys() != received.keys() or len(actions) != len(expected_actions) or any(
        not same_action(expected, actual)
        for expected, actual in zip(expected_actions, actions)
    ):
        mismatch = next((f"; key {index + 1}: expected {expected!r}, got {actual!r}"
                         for index, (expected, actual) in enumerate(zip(expected_actions, actions))
                         if not same_action(expected, actual)), "")
        raise RuntimeError(f"incomplete replay: expected {len(expected_actions)} inbox keys, "
                           f"received {len(received)}, painted {len(painted)}{mismatch}")
    missing = len(received.keys() - presented.keys())
    if missing:
        print(f"Compositor feedback missing for {missing} keys")
    usable = startup.get("usable_inbox_presented")
    if require_presentation and (
        usable is None or presented.keys() != received.keys() or frame_p95 is None
    ):
        raise RuntimeError("presentation coverage is incomplete")
    by_action = {}
    for key_id, (key, action) in zip(received, replay_keys):
        if key_id not in presented:
            continue
        if action == "Edit search":
            action = f"Edit search ({key})"
        elif action == "Inbox input" and key == "Escape":
            action = "End search"
        by_action.setdefault(action, []).append(presented[key_id])
    return usable, frame_p50, frame_p95, by_action


def enforce_budgets(args, events, replay_keys):
    baseline_p50 = None
    if args.baseline_trace is not None:
        print("Baseline (same runner)")
        _, baseline_p50, _, baseline_actions = report(
            read_events(args.baseline_trace), replay_keys, require_presentation=True,
        )
        print("Candidate")
    usable, frame_p50, frame_p95, candidate_actions = report(
        events, replay_keys,
        require_presentation=args.ci_factor is not None or args.baseline_trace is not None,
    )
    if args.ci_factor is not None:
        factor = args.ci_factor
        if usable > 300 * factor or frame_p95 > 8 * factor:
            raise RuntimeError(f"UI budget exceeded (startup ≤ {300 * factor:g} ms, "
                               f"presentation p95 ≤ {8 * factor:g} ms)")
    if baseline_p50 is not None:
        # Compare the sustained latency. Hosted workers can occasionally
        # push a few frames over a refresh interval without moving p50.
        delta = frame_p50 - baseline_p50
        print(f"Presentation p50 change: {delta:+.3f} ms (limit +12 ms)")
        limits = [
            ("startup", usable, 1800),
            ("presentation p50", frame_p50, 48),
            ("presentation p95", frame_p95, 96),
            ("presentation p50 change", delta, 12),
        ]
        # Compare corresponding repetitions before taking the median. In
        # particular, the opens include conversations of different sizes, so
        # the middle sample can belong to a different conversation on each side.
        for action, samples in candidate_actions.items():
            if action in ("Next", "Inbox input"):
                continue
            # A 30 ms open stall can lose part of its measured delay to the
            # frame schedule. Clean open medians leave room for a tighter cap.
            action_limit = 10 if action == "Open conversation" else 15
            paired = zip(baseline_actions[action], samples)
            # The trace stores milliseconds to three decimal places.
            change = round(median(after - before for before, after in paired), 3)
            label = f"{action} paired median change"
            print(f"{label}: {change:+.3f} ms ({len(samples)} pairs, limit +{action_limit} ms)")
            limits.append((label, change, action_limit))
        failures = [f"{name} {value:.3f} ms > {limit} ms"
                    for name, value, limit in limits if value > limit]
        if failures:
            raise RuntimeError(f"UI budget exceeded ({', '.join(failures)})")


def warm_shaders(args, root, env):
    # Use an unrelated demo profile. Only Mesa's cache survives into the
    # measured process, which still starts from the freshly copied mailbox.
    warm_env = dict(env)
    warm_env.pop("FELL_STORE")
    for name in ("XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME"):
        path = root / "warm-shaders" / name.lower()
        path.mkdir(mode=0o700, parents=True)
        warm_env[name] = str(path)
    traces = Path(warm_env["XDG_STATE_HOME"]) / "fell" / "trace"
    with open(args.output / "warmup.log", "w") as log, running(
        [args.binary, "--trace", "--demo"], env=warm_env, stdout=log, stderr=log,
    ) as app:
        path = wait_for(app, "shader warmup trace", lambda: next(traces.glob("*.jsonl"), None))
        def warmed():
            milestones = {event["event"] for event in read_events(path)}
            return "usable_inbox_presented" in milestones or {
                "usable_inbox_paint", "presentation_unavailable",
            } <= milestones

        wait_for(app, "shader warmup frame", warmed, timeout=30)


def replay(args):
    width, height = args.window
    with tempfile.TemporaryDirectory(prefix="fell-ui-") as directory:
        root = Path(directory)
        env = {k: v for k, v in os.environ.items() if not k.startswith("FELL_")}
        env.pop("WAYLAND_SOCKET", None)
        for name in ["HOME", "XDG_CONFIG_HOME", "XDG_CONFIG_DIRS", "XDG_DATA_HOME",
                     "XDG_CACHE_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR"]:
            path = root / name.lower()
            path.mkdir(mode=0o700)
            env[name] = str(path)
        fixture = root / "store.db"
        copy_fixture(args.fixture, fixture)
        env.update(
            WAYLAND_DISPLAY="fell-replay", FELL_STORE=str(fixture), FELL_WINDOW=f"{width}x{height}"
        )
        if args.software_ci:
            cache = root / "mesa-cache"
            cache.mkdir(mode=0o700)
            env.update(
                FELL_REDUCE_MOTION="1", LP_NUM_THREADS="2",
                MESA_SHADER_CACHE_DIR=str(cache), MESA_VK_WSI_PRESENT_MODE="immediate",
            )
        compositor_log = args.output / "weston.log"
        command = ["weston", "--no-config", "--backend=x11", "--shell=kiosk",
                   f"--renderer={args.renderer}", f"--width={width}", f"--height={height}",
                   "--socket=fell-replay", f"--log={compositor_log}"]
        with running(command, env=env) as compositor, open(args.output / "fell.log", "w") as log:
            def window_id():
                log_text = compositor_log.read_text() if compositor_log.exists() else ""
                match = re.search(r"window id (\d+)\s*$", log_text, re.MULTILINE)
                if match and (Path(env["XDG_RUNTIME_DIR"]) / "fell-replay").is_socket():
                    return match[1]

            app_env = dict(env, XDG_SESSION_TYPE="wayland")
            app_env.pop("DISPLAY")
            window = wait_for(compositor, "Weston window", window_id)
            if args.software_ci:
                warm_shaders(args, root, app_env)
            traces = Path(env["XDG_STATE_HOME"]) / "fell" / "trace"
            with running([args.binary, "--trace", "--demo"], env=app_env, stdout=log, stderr=log) as app:
                path = wait_for(app, "trace file", lambda: next(traces.glob("*.jsonl"), None))
                try:
                    store_event = wait_for(app, "store open result", lambda: next(
                        (e["event"] for e in read_events(path)
                         if e["event"] in ("store_opened", "store_open_failed")),
                        None,
                    ))
                    if store_event == "store_open_failed":
                        raise RuntimeError(
                            "Fell could not open the disposable FELL_STORE (see fell.log)"
                        )
                    wait_for(app, "usable inbox CPU paint", lambda: any(
                        e["event"] == "usable_inbox_paint" for e in read_events(path)
                    ))
                    # Keep input out of the startup measurement. CPU-only
                    # diagnostics can still run when presentation is absent.
                    try:
                        wait_for(app, "usable inbox presentation", lambda: any(
                            e["event"] in ("usable_inbox_presented", "presentation_unavailable")
                            for e in read_events(path)
                        ), timeout=4)
                    except RuntimeError:
                        if app.poll() is not None:
                            raise
                    subprocess.run(["xdotool", "windowfocus", window, "mousemove",
                                    "--window", window, "8", "55", "click", "1"],
                                   env=env, check=True, timeout=10)
                    batches = replay_batches(args)
                    replay_keys = [key for _, batch in batches for key in batch]
                    for delay, batch in batches:
                        keys = [key for key, _ in batch]
                        subprocess.run(["xdotool", "key", "--delay", str(delay), *keys],
                                       env=env, check=True, timeout=60)
                    expected = len(replay_keys)
                    wait_for(app, "final CPU paint", lambda: sum(
                        e["event"] == "key_painted" for e in read_events(path)
                    ) >= expected, timeout=4)
                    expected_keys = set(range(expected))

                    def feedback_done():
                        events = read_events(path)
                        # An unsupported compositor cannot return more samples.
                        return any(e["event"] == "presentation_unavailable" for e in events) or {
                            e["key_id"] for e in events if e["event"] == "key_presented"
                        } == expected_keys

                    try:
                        wait_for(app, "final presentation feedback", feedback_done, timeout=2)
                    except RuntimeError:
                        if app.poll() is not None:
                            raise
                    enforce_budgets(args, read_events(path), replay_keys)
                finally:
                    (args.output / "trace.jsonl").write_bytes(path.read_bytes())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=lambda p: Path(p).resolve(strict=True))
    parser.add_argument("fixture", type=lambda p: Path(p).resolve(strict=True))
    parser.add_argument("output", type=Path, help="new directory for logs and the trace")
    parser.add_argument("--renderer", choices=("pixman", "gl"), default="pixman")
    parser.add_argument("--software-ci", action="store_true", help="use the hosted software replay settings")
    parser.add_argument("--search", action="store_true", help="replay slash search in builds with it")
    parser.add_argument("--repeat-actions", action="store_true",
                        help="repeat less frequent actions for the paired baseline trace")
    budgets = parser.add_mutually_exclusive_group()
    budgets.add_argument("--ci-factor", type=float, help="enforce the 300/8 ms budgets times this factor")
    budgets.add_argument("--baseline-trace", type=Path, help="enforce paired CI budgets against this trace")
    parser.add_argument("--inside-xvfb", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    args.window = (480, 360) if args.software_ci else (1200, 780)
    if args.ci_factor is not None and not (math.isfinite(args.ci_factor) and args.ci_factor > 0):
        parser.error("--ci-factor must be finite and positive")
    if args.inside_xvfb:
        args.output.mkdir(mode=0o700)
        replay(args)
    else:
        width, height = args.window
        return subprocess.run([
            "xvfb-run", "-a", "-s", f"-screen 0 {width}x{height}x24 -nolisten tcp",
            sys.executable, __file__, *sys.argv[1:], "--inside-xvfb",
        ]).returncode


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as error:
        sys.exit(f"inbox replay: {error}")
