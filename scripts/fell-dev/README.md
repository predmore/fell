# fell-dev

Optional helpers for working on Fell. Nothing here is needed to build or run Fell: on Linux, `cargo` and your own Wayland session work as the main [README](../../README.md) describes, and `fell-dev` never changes them.

`fell-dev` does three things:

- **On macOS**, it builds and runs Fell in an [OrbStack](https://orbstack.dev) Linux machine, with the display available over VNC in Screen Sharing.
- **On any Linux machine**, it runs Fell in a private headless Wayland session (sway). Windows, screenshots, recordings and typed keys stay in that session, away from your desktop. Use it for UI evidence and for agents working while you use the machine.
- **For UI evidence**, it switches stock Omarchy themes for the windows it launches, resizes the display, and captures screenshots and recordings. Your desktop theme is never changed.

Rendering on the macOS machine is done on the CPU (lavapipe), and its compositor is sway, not Hyprland. Use it for building, tests, layout and screenshots. Measure rendering performance (`fell --trace`, [the inbox replay](../../bench/README.md#replay-the-inbox)) on real hardware.

## macOS

```sh
scripts/fell-dev/setup-macos.sh          # creates the OrbStack machine "fell", installs ~/.local/bin/fell-dev
```

It creates an Ubuntu 26.04 machine and installs the CI build dependencies, the pinned Rust toolchain with rust-analyzer and cargo-deny, sway, wayvnc, grim, wtype, wf-recorder, and the stock Omarchy themes. Run it again to update the machine or the installed `fell-dev`. Screenshots go to `~/Pictures/fell-dev` unless `FELL_DEV_SHOTS` is set when you run setup.

From any checkout, including worktrees, `fell-dev` runs inside the machine in the same directory. Your checkouts stay on macOS, and build output stays on the machine's disk. Each checkout gets its own target dir. A new one starts as a reflink copy of the most recently used one, so a fresh worktree rebuilds only Fell's own crates.

```sh
fell-dev cargo test --workspace --all-features
fell-dev demo                 # sample inbox on the headless display
fell-dev view                 # open it in Screen Sharing (password: fell-dev vnc)
```

The VNC server only listens on localhost.

### Worktrees and clones

All worktrees share one machine and one display. When two worktrees need the display at the same time, give one its own copy-on-write clone of the machine:

```sh
fell-dev clone        # in the worktree: clone "fell-<worktree>", bound to this checkout, VNC on the next port
fell-dev machines     # clones, their checkouts and ports
fell-dev release      # stop this checkout's windows, delete its clone and its build output
fell-dev gc           # delete clones and build output whose checkout no longer exists
```

A clone shares the base machine's disk until it changes, so it starts with warm build output. Clones also share that machine's memory and CPU. `orb config` shows `memory_mib` and `cpu`; changing either needs an OrbStack restart. Many parallel GPUI builds can exhaust that memory, and the kernel will kill Sway and the linkers. Cap `[build] jobs` in the machine's `~/.cargo/config.toml` when several clones build at once.

## Linux

Install `sway`, `grim`, `wtype`, `wf-recorder` and `jq`, plus `wayvnc` if you want to watch the session from another machine. On Arch and Omarchy:

```sh
sudo pacman -S --needed sway grim wtype wf-recorder jq
```

Then run `scripts/fell-dev/fell-dev` from a checkout, or link it onto your `PATH`. Builds use cargo's usual target dir. The session uses the GPU when a render node is present.

Optional settings go in `~/.config/fell-dev/env`:

| Setting | Meaning |
| --- | --- |
| `FELL_DEV_TARGETS` | Keep one target dir per checkout under this directory, seeded by reflink copy (btrfs, XFS). |
| `FELL_DEV_SHOTS` | Where screenshots and recordings go. Default: `~/.local/state/fell-dev/shots`. |
| `FELL_DEV_SIZE` | Initial display size. Default: `1440x900`. |
| `FELL_DEV_START_TIMEOUT` | Seconds `run`, `demo` and `sandbox` wait for Fell's window. Default: `60`. |

To enable VNC, create `~/.config/fell-dev/wayvnc.conf` in [wayvnc's config format](https://github.com/any1/wayvnc#configuration). Keep `address=127.0.0.1` unless you mean to expose it.

## Commands

| Command | What it does |
| --- | --- |
| `up`, `down`, `status` | Start, stop or describe the session. Commands that need it start it. |
| `cargo ARGS…` | Cargo for this checkout. |
| `run [ARGS…]` | Build, then launch `fell` with your normal profile. |
| `demo [ARGS…]` | Build, then launch `fell --demo` in a fresh profile for this checkout. |
| `sandbox NAME [ARGS…]` | Build, then launch `fell` with a separate persistent profile. |
| `stop` | Stop windows fell-dev launched from this checkout. A Fell you started yourself is never stopped. |
| `theme NAME` / `builtin` / `off` / `list` | Stock Omarchy theme for windows fell-dev launches. Applies live. |
| `size WxH` | Resize the display, for example `760x900` for a narrow window. |
| `shot [FILE]` | Screenshot. Prints the path. |
| `record [-t SECONDS] [FILE]` | Record until Ctrl-C or SECONDS. |
| `keys ARGS…` | Type into the focused window with `wtype`, for example `fell-dev keys jjk -k Return`. |
| `targets`, `prune` | List or delete per-checkout target dirs (with `FELL_DEV_TARGETS`). |

Without FILE, screenshots and recordings go to `FELL_DEV_SHOTS` with a timestamped name. FILE is a path on the Linux side, and a relative path lands in the checkout. On macOS, use a path under `/Users` or `/Volumes`, such as `~/Pictures/...`, so the file is visible to both systems.

`run`, `demo` and `sandbox` replace a window fell-dev already has open on the same profile, and return once the new window is mapped. If Fell exits first, they print the end of its log and fail. A window can still show its loading state for a moment after that.

A typical set of screenshots for a PR (see [CONTRIBUTING.md](../../CONTRIBUTING.md)):

```sh
out=~/Pictures/fell-dev/my-change && mkdir -p "$out"
fell-dev demo
fell-dev theme tokyo-night && fell-dev shot "$out/dark.png"
fell-dev theme catppuccin-latte && fell-dev shot "$out/light.png"
fell-dev size 760x900 && fell-dev shot "$out/narrow.png" && fell-dev size 1440x900
fell-dev record -t 10 "$out/keys.mp4" & sleep 1; fell-dev keys jjk -k Return; wait
```
