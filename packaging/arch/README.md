# Fell on Arch Linux and Omarchy

Each release publishes a signed pacman package for `x86_64` and `aarch64`. It installs `fell` and `fell-mcp` in `/usr/bin`, the launcher entries in `/usr/share/applications`, and the icon. pacman installs WebKitGTK 4.1, GTK 3 and the other libraries Fell needs.

You can add Fell's pacman repository once and get updates with `pacman -Syu`, or install one package downloaded from GitHub Releases.

## Trust Fell's signing key

Both ways check Fell's signature, so import the key once:

```sh
curl -fsSLO https://raw.githubusercontent.com/predmore/fell/main/packaging/arch/fell.asc
gpg --show-keys fell.asc
sudo pacman-key --add fell.asc
sudo pacman-key --lsign-key EFC25BDBD59E71E03C7CF0C2C44FCC830D7F0C2E
```

`gpg --show-keys` must print the fingerprint `EFC25BDBD59E71E03C7CF0C2C44FCC830D7F0C2E`. Don't continue if it prints anything else.

## Install from the pacman repository

Add this to the end of `/etc/pacman.conf`:

```ini
[fell]
SigLevel = Required DatabaseRequired
Server = https://predmore.github.io/fell/pacman/$arch
```

Then install Fell:

```sh
sudo pacman -Syu fell
```

Fell renders with Vulkan. Omarchy already has a Vulkan driver installed. On another system without one, pacman asks which `vulkan-driver` to install: pick the one for your GPU, such as `vulkan-radeon`, `vulkan-intel` or `nvidia-utils`.

`sudo pacman -Syu` (or `yay`) updates Fell along with the rest of the system. The repository carries stable releases only.

## Install a package from GitHub Releases

Download the package for your machine, its signature and the checksum manifest from the [latest release](https://github.com/predmore/fell/releases/latest) into a new directory. Install the package only if both the checksum and Fell's signature check out:

```sh
mkdir fell-download && cd fell-download
arch=$(uname -m)
gh release download --repo predmore/fell \
  --pattern "fell-*-$arch.pkg.tar.zst" --pattern "fell-*-$arch.pkg.tar.zst.sig" --pattern SHA256SUMS &&
  sha256sum --ignore-missing -c SHA256SUMS &&
  sudo pacman-key --verify fell-*-"$arch".pkg.tar.zst.sig &&
  sudo pacman -U fell-*-"$arch".pkg.tar.zst
```

A package installed this way updates only when you install a newer file. Add the repository to get updates through `pacman -Syu`.

Package versions follow the release tag. `v0.1.0` is `fell-0.1.0-1-x86_64.pkg.tar.zst`. Release candidates use `rc` without the hyphen, such as `fell-0.1.0rc1-1-aarch64.pkg.tar.zst` for `v0.1.0-rc.1`. pacman sorts them before the final release.

## Move from a manual install

If you installed Fell from the tarball, copies in `~/.local/bin` and launchers in `~/.local/share/applications` come before the packaged ones. Your shell keeps running the old `fell`, and the launcher keeps opening it. Close Fell and your agent tools, install the package, then remove the old copies and point agents at the packaged `fell-mcp`:

<!-- migration:begin -->
```sh
rm -f ~/.local/bin/fell ~/.local/bin/fell-mcp
rm -f ~/.local/share/applications/dev.predmore.fell.desktop \
  ~/.local/share/applications/dev.predmore.fell.compose.desktop
rm -f ~/.local/share/icons/hicolor/256x256/apps/dev.predmore.fell.png
if command -v update-desktop-database >/dev/null; then
  update-desktop-database ~/.local/share/applications
fi
hash -r
type -a fell fell-mcp

old=$HOME/.local/bin/fell-mcp
for config in ~/.claude.json ~/.codex/config.toml ~/.gemini/settings.json \
  ~/.config/opencode/opencode.json ~/.config/goose/config.yaml; do
  if [ -f "$config" ] && grep -qF "$old" "$config"; then
    sed -i.bak "s|$old|/usr/bin/fell-mcp|g" "$config" && echo "updated $config"
  fi
done
```
<!-- migration:end -->

`type -a` should list only `/usr/bin/fell` and `/usr/bin/fell-mcp`. If it lists another copy, such as one in `~/bin`, remove that copy too.

The loop at the end updates agents connected with `fell mcp add` to start `/usr/bin/fell-mcp`. Each agent keeps its ID, account and scopes, and each changed file keeps a `.bak` copy. Edit any other harness config that names `~/.local/bin/fell-mcp` the same way.

If you used the AppImage, delete the AppImage and any launcher you made for it. Agent entries that start the AppImage with `mcp serve …` keep working if you replace the AppImage's path with `/usr/bin/fell`.

The move keeps your mail, accounts and settings. They live in `~/.config/fell` and `~/.local/share/fell`, and account passwords stay in the desktop keyring. The default mail app setting keeps working because the package uses the same launcher name, `dev.predmore.fell.desktop`.

## Remove Fell

`sudo pacman -R fell` removes the program and leaves your mail and settings in your home directory.

## Release checks

Every release build runs [`check.sh`](check.sh) in clean Arch containers on both architectures. These checks run:

- A fresh `pacman -U` installs every library Fell links or loads.
- Fell opens from its launcher entry in a headless Wayland session.
- `fell --version`, `fell mcp --version` and `fell-mcp --version` print the same build.
- Upgrading from the previous release keeps an existing profile, through `pacman -U` and through a signed `[fell]` repository with `pacman -Syu`.
- pacman refuses a repository database signed by an untrusted key.
- The migration commands above, run exactly as written, move a `~/.local/bin` install to the package and keep its profile.

Each launch is saved as a screenshot in the workflow's `arch-check-<arch>` artifact.
