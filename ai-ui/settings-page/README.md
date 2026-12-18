# Settings › AI (#775, PR #968)

Fixture mail (`fell --demo`) in a fell-dev sandbox, with scripted harnesses in
`agents.toml`: `cloud-agent` (remote, the panel harness) and `local-llm`
(declared local), both `/usr/bin/true`. `capture.sh` drives every shot.
`none-*` uses a profile with no harness installed.

- `before-dark-index.png`: Settings on main (no AI section).
- `{dark,light,narrow}-{index,page-off,confirm-remote,confirm-local,page-on,agents,page-blocked,page-on-remote}.png`
- `xs-*`: the same states at 480x900.
- `none-{index,page-off,enter-notice,agents}.png`
- `after-keyboard.mp4` and `recording-strip.png` (a frame every 2 s).
