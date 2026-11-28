# Notes for coding agents

Read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a PR. Visible changes also follow [docs/ux.md](docs/ux.md) and [docs/scope.md](docs/scope.md).

## Where you are running

Fell is developed on more than one kind of machine. Check which one you are on (`uname -s`, `$WAYLAND_DISPLAY`) rather than assuming.

- **Linux desktop, such as Omarchy on Hyprland.** Build, test and run with `cargo` as the [README](README.md) says. Windows you open appear on the user's desktop. To run Fell, take screenshots or send keys without disturbing it, use the headless session in [scripts/fell-dev](scripts/fell-dev/README.md) if its tools are installed.
- **macOS.** Fell does not build natively. When `fell-dev` is on `PATH`, prefix Linux commands with it: `fell-dev cargo test --workspace`. When it is not, say so instead of setting up a machine yourself.
- **CI** runs Ubuntu with the toolchain in `rust-toolchain.toml`.

## Checks

CI runs these. Run them before asking for review, with `fell-dev` in front on macOS:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo deny check
```

## Evidence for visible changes

`fell-dev demo`, `theme`, `size`, `shot`, `record` and `keys` produce the screenshots and recordings CONTRIBUTING.md asks for. Keep them outside the repository.

Only measure rendering performance (`fell --trace`, `bench/inbox-replay.py`) on real hardware with a GPU. The macOS machine renders on the CPU, so do not report its timings.
