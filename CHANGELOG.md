# Changelog

## Unreleased

- Open the agent panel from Compose with `Space a p` to give the agent the current draft. Fell remembers the panel width, supports input methods in the prompt, and notifies you when an agent needs approval in the background. ([#694](https://github.com/predmore/fell/pull/694), [#686](https://github.com/predmore/fell/pull/686), [#681](https://github.com/predmore/fell/pull/681))
- Select text and focus links in agent replies. The transcript holds its scroll position while new text arrives, and Fell's mail tools keep their readable labels across sessions. Fell also handles startup retry, tool previews, and context more reliably. ([#697](https://github.com/predmore/fell/pull/697), [#690](https://github.com/predmore/fell/pull/690), [#678](https://github.com/predmore/fell/pull/678), [#675](https://github.com/predmore/fell/pull/675))
- Fell asks before switching an agent harness to a mode that skips its permission prompts. ([#698](https://github.com/predmore/fell/pull/698))
- Hidden newsletter preheaders stay out of the reader and reply quotes. Drag selection follows the cell under the pointer, and swapping the ends of a visual block preserves its width. ([#676](https://github.com/predmore/fell/pull/676), [#699](https://github.com/predmore/fell/pull/699), [#695](https://github.com/predmore/fell/pull/695))
- Narrow tables space the fields they show, and the reader shows the split-thread shortcut when that action is available. Mail with responsive padding keeps visible content in both horizontal and vertical writing modes. ([#691](https://github.com/predmore/fell/pull/691), [#700](https://github.com/predmore/fell/pull/700))
- Compose preserves Markdown hard line breaks and handles inline image references split across lines. `Ctrl-w` deletes to a Vim word boundary in text fields, and Help and which-key show shifted letters in Vim's uppercase form. ([#689](https://github.com/predmore/fell/pull/689), [#677](https://github.com/predmore/fell/pull/677), [#692](https://github.com/predmore/fell/pull/692), [#693](https://github.com/predmore/fell/pull/693))
- Compose keeps blank rows and nearby text steady when editing or pasting. ([#680](https://github.com/predmore/fell/pull/680))
- Settings → Accounts includes **Send changes to server**. Fell remembers when you explicitly turn it off, including after reconnecting the account. Failed or unconfirmed server changes stay visible in the status bar after restart. ([#683](https://github.com/predmore/fell/pull/683), [#685](https://github.com/predmore/fell/pull/685))
- Server moves, undo, Trash purge and Bridge label changes use verified message copies. If a Sent or Drafts write cannot be verified, Fell preserves the local copy and avoids changing an unrelated or unverified server copy. ([#671](https://github.com/predmore/fell/pull/671), [#684](https://github.com/predmore/fell/pull/684), [#682](https://github.com/predmore/fell/pull/682))

## 0.1.0

- Native Wayland inbox with threaded mail, vim navigation, and Proton Mail Bridge or generic IMAP sync.
- Markdown compose with human confirmation before sending. Paste from other apps arrives as clean Markdown, and the composer has Vim registers, a visible visual selection and dot-repeat.
- An agent panel in the app (`Space a p`). Fell launches the AI harness you already use, such as Claude Code, over the Agent Client Protocol, with Fell's own MCP tools. Each agent's mail access is off until you grant it. Agents can't send, and when the harness asks permission for its own tools, Fell shows the request and waits for you. Fell never calls a model API or stores an API key.
- Local search and scoped agent access over MCP.
- HTML mail renders natively, with a Web view for complex newsletters and a Wide view for oversized ones. Remote images stay blocked until you allow them for a message or a sender.
- Select and copy reader text with the mouse, or from the keyboard with Vim visual mode: `v`, `V` (whole source lines) and `Ctrl-v`, motions, text objects and counts. Header text selects too, and replying with a selection quotes just that text.
- Move between panes with `Alt-h/j/k/l` or `Ctrl-w h/j/k/l`.
- Write-back to the server stays opt-in (`write_back = true`) in this release. A local log of the server actions Fell sends helps diagnose problems.
- Copy and select are easier to find. Hover a sender, a person in the open recipient list, or the subject for a copy button, or right-click a person to copy their address with or without their name. `Space y` (**Copy and select**) gathers the copy and selection keys, including `Space y p` to copy anyone's address in the conversation. The copy and select chords moved from `Space c` to `Space y`: `Space c y` is now `Space y y`, `Space c a` is `Space y a`, and `Space c v`, `Space c V` and `Space c b` are `Space y v`, `Space y V` and `Space y b`.
- Add `--version` to `fell` and `fell-mcp`. The inbox command palette's **About** entry shows the same build version as the logs.
- Focus on Proton Mail Bridge. Onboarding drops the Fastmail, Gmail, and iCloud presets; **Other IMAP account** goes straight to the server settings. `save_sent = "auto"` no longer detects Gmail hosts, so set `save_sent = "server"` on a server that files its own Sent copy.
- Build and test tagged Linux releases on amd64 and arm64. Each release includes an AppImage and a tarball per architecture, with a shared checksum manifest.
- Publish signed pacman packages for Arch Linux and Omarchy on x86_64 and aarch64, plus a signed `[fell]` repository so `pacman -Syu` keeps Fell up to date. The package installs `fell` and `fell-mcp` in `/usr/bin` with the launcher entries and icon. The Arch install guide also shows how to retire a `~/.local/bin` install without losing mail or settings.
