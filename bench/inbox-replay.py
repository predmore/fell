#!/usr/bin/env python3
"""Replay the inbox on a synthetic store in an isolated Wayland session."""

import argparse
from contextlib import closing, contextmanager
import json
import math
import os
from pathlib import Path
import re
import sqlite3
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


def describe(name, samples):
    if not samples:
        print(f"{name}: no samples")
        return
    samples = sorted(samples)
    p50 = samples[math.ceil(len(samples) * 0.50) - 1]
    p95 = samples[math.ceil(len(samples) * 0.95) - 1]
    print(f"{name}: {len(samples)} keys, p50 {p50:.3f} ms, p95 {p95:.3f} ms, "
          f"max {samples[-1]:.3f} ms")
    return p95


def report(events, search, factor):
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
    frame_p95 = describe("Compositor presentation", presented.values())
    expected_actions = ["Next"] * 200 + ["Open conversation", "Page down", "Back to list",
                                          "Archive", "Undo"]
    if search:
        expected_actions += ["Search mail"] + ["Edit search"] * 5
    if (painted.keys() != received.keys() or list(received.values()) != expected_actions):
        raise RuntimeError(f"incomplete replay: expected {len(expected_actions)} inbox keys, "
                           f"received {len(received)}, painted {len(painted)}")
    missing = len(received.keys() - presented.keys())
    if missing:
        print(f"Compositor feedback missing for {missing} keys")
    if factor is None:
        return
    usable = startup.get("usable_inbox_presented")
    if usable is None or missing or frame_p95 is None:
        raise RuntimeError("presentation coverage is incomplete")
    if usable > 300 * factor or frame_p95 > 8 * factor:
        raise RuntimeError(f"UI budget exceeded (startup ≤ {300 * factor:g} ms, "
                           f"presentation p95 ≤ {8 * factor:g} ms)")


def send_wayland_keys(env, batches):
    # Give Sway time to establish keyboard focus and let Fell receive the
    # keymap before sending the measured keys. Fell has no F12 binding.
    command = ["wtype", "-k", "F12", "-s", "300"]
    for delay, keys in batches:
        for key in keys:
            if key == "ctrl+d":
                command.extend(["-M", "ctrl", "-k", "d", "-m", "ctrl"])
            else:
                command.extend(["-k", key])
            command.extend(["-s", str(delay)])
    subprocess.run(command, env=env, check=True, timeout=60)


@contextmanager
def compositor(args, root, env):
    width, height = args.window
    runtime = Path(env["XDG_RUNTIME_DIR"])
    app_env = {**env, "XDG_SESSION_TYPE": "wayland"}
    app_env.pop("DISPLAY", None)
    app_env.pop("WAYLAND_DISPLAY", None)
    if args.sway:
        refresh = os.environ.get("REPLAY_REFRESH", "60")
        config = root / "sway.conf"
        config.write_text(
            f"xwayland disable\noutput HEADLESS-1 mode {width}x{height}@{refresh}Hz\n"
            "default_border none\nseat seat0 fallback true\n"
        )
        sway_env = {
            **app_env, "WLR_BACKENDS": "headless", "WLR_RENDERER": "pixman",
            "WLR_LIBINPUT_NO_DEVICES": "1",
        }
        with open(args.output / "sway.log", "w") as log, running(
            ["sway", "--config", config], env=sway_env, stdout=log, stderr=log,
        ) as child:
            display = wait_for(child, "Sway socket", lambda: next(
                (path.name for path in runtime.glob("wayland-*") if path.is_socket()), None,
            ))
            app_env["WAYLAND_DISPLAY"] = display
            yield app_env, lambda batches: send_wayland_keys(app_env, batches)
        return

    config = root / "weston.ini"
    config.write_text("[core]\nrepaint-window=14\n")
    compositor_log = args.output / "weston.log"
    command = ["weston", f"--config={config}", "--backend=x11", "--shell=kiosk",
               f"--renderer={args.renderer}", f"--width={width}", f"--height={height}",
               "--socket=fell-replay", f"--log={compositor_log}"]
    app_env["WAYLAND_DISPLAY"] = "fell-replay"
    with running(command, env=env) as child:
        def window_id():
            log_text = compositor_log.read_text() if compositor_log.exists() else ""
            match = re.search(r"window id (\d+)\s*$", log_text, re.MULTILINE)
            if match and (runtime / "fell-replay").is_socket():
                return match[1]

        window = wait_for(child, "Weston window", window_id)

        def send(batches):
            subprocess.run(["xdotool", "windowfocus", window, "mousemove",
                            "--window", window, "8", "55", "click", "1"],
                           env=env, check=True, timeout=10)
            for delay, keys in batches:
                subprocess.run(["xdotool", "key", "--delay", str(delay), *keys],
                               env=env, check=True, timeout=30)

        yield app_env, send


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
        env.update(FELL_STORE=str(fixture), FELL_WINDOW=f"{width}x{height}")
        if args.reduce_motion:
            env["FELL_REDUCE_MOTION"] = "1"
        if args.warm_shaders:
            env["MESA_SHADER_CACHE_DIR"] = str(root / "mesa-cache")
            Path(env["MESA_SHADER_CACHE_DIR"]).mkdir(mode=0o700)
        with compositor(args, root, env) as (app_env, send), open(
            args.output / "fell.log", "w",
        ) as log:
            if args.warm_shaders:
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
                    batches = [(125, ["j"] * 200),
                               (300, ["Return", "ctrl+d", "Escape", "e", "u"])]
                    if args.search:
                        batches.append((70, ["slash", *"boile"]))
                    send(batches)
                    expected = sum(len(keys) for _, keys in batches)
                    wait_for(app, "final CPU paint", lambda: sum(
                        e["event"] == "key_painted" for e in read_events(path)
                    ) >= expected, timeout=4)
                    try:
                        wait_for(app, "final presentation feedback", lambda: sum(
                            e["event"] == "key_presented" for e in read_events(path)
                        ) >= expected, timeout=2)
                    except RuntimeError:
                        if app.poll() is not None:
                            raise
                    report(read_events(path), args.search, args.ci_factor)
                finally:
                    (args.output / "trace.jsonl").write_bytes(path.read_bytes())


def window_size(value):
    if not re.fullmatch(r"[1-9][0-9]*x[1-9][0-9]*", value):
        raise argparse.ArgumentTypeError("expected WIDTHxHEIGHT")
    return tuple(value.split("x"))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=lambda p: Path(p).resolve(strict=True))
    parser.add_argument("fixture", type=lambda p: Path(p).resolve(strict=True))
    parser.add_argument("output", type=Path, help="new directory for logs and the trace")
    parser.add_argument("--renderer", choices=("pixman", "gl"), default="pixman")
    parser.add_argument("--sway", action="store_true", help="use headless Sway and wtype")
    parser.add_argument("--window", type=window_size, default="1200x780", help="replay viewport")
    parser.add_argument("--search", action="store_true", help="replay slash search in builds with it")
    parser.add_argument("--reduce-motion", action="store_true", help="disable UI animations")
    parser.add_argument("--warm-shaders", action="store_true", help="prime Mesa's shader cache")
    parser.add_argument("--ci-factor", type=float, help="enforce the 300/8 ms budgets times this factor")
    parser.add_argument("--inside-xvfb", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.ci_factor is not None and not (math.isfinite(args.ci_factor) and args.ci_factor > 0):
        parser.error("--ci-factor must be finite and positive")
    if args.sway or args.inside_xvfb:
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
