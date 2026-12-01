# Changelog

## Unreleased

- Copy and select are easier to find. Hover a sender, a person in the open recipient list, or the subject for a copy button, or right-click a person to copy their address with or without their name. `Space y` (**Copy and select**) gathers the copy and selection keys, including `Space y p` to copy anyone's address in the conversation. The copy and select chords moved from `Space c` to `Space y`: `Space c y` is now `Space y y`, `Space c a` is `Space y a`, and `Space c v`, `Space c V` and `Space c b` are `Space y v`, `Space y V` and `Space y b`.
- Add `--version` to `fell` and `fell-mcp`. The inbox command palette's **About** entry shows the same build version as the logs.
- Focus on Proton Mail Bridge. Onboarding drops the Fastmail, Gmail, and iCloud presets; **Other IMAP account** goes straight to the server settings. `save_sent = "auto"` no longer detects Gmail hosts, so set `save_sent = "server"` on a server that files its own Sent copy.
- Build and test tagged Linux releases on amd64 and arm64. Each release includes an AppImage and a tarball per architecture, with a shared checksum manifest.
- Publish signed pacman packages for Arch Linux and Omarchy on x86_64 and aarch64, plus a signed `[fell]` repository so `pacman -Syu` keeps Fell up to date. The package installs `fell` and `fell-mcp` in `/usr/bin` with the launcher entries and icon. The Arch install guide also shows how to retire a `~/.local/bin` install without losing mail or settings.

## 0.1.0

- Native Wayland inbox with threaded mail, vim navigation, and Proton Mail Bridge or generic IMAP sync.
- Markdown compose with human confirmation before sending.
- Local search and scoped agent access over MCP.
