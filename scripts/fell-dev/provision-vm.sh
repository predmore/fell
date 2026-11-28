#!/usr/bin/env bash
# Provision an Ubuntu machine (normally an OrbStack machine made by
# setup-macos.sh) to build Fell and run it in a headless Wayland session.
# Safe to run again; it updates what is already there.
#
# usage: provision-vm.sh REPO_DIR SHOTS_DIR
set -euo pipefail

repo=${1:?usage: provision-vm.sh REPO_DIR SHOTS_DIR}
shots=${2:?usage: provision-vm.sh REPO_DIR SHOTS_DIR}
conf=${XDG_CONFIG_HOME:-$HOME/.config}/fell-dev

echo "==> Packages"
# CI's build dependencies (.github/workflows/ci.yml) plus a software Vulkan
# driver, the headless session tools and fonts close to a stock Omarchy.
sudo apt-get update -q
sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -q --no-install-recommends \
  build-essential gcc g++ clang cmake pkg-config git curl ca-certificates jq python3 \
  libfontconfig-dev libfreetype-dev libwayland-dev wayland-protocols \
  libxkbcommon-dev libxkbcommon-x11-dev libx11-xcb-dev libxcb1-dev \
  libvulkan-dev libvulkan1 mesa-vulkan-drivers \
  libwebkit2gtk-4.1-dev \
  sway wayvnc grim wtype wf-recorder dbus-user-session \
  fonts-dejavu fonts-noto-core fonts-noto-color-emoji fonts-jetbrains-mono

echo "==> Rust"
if ! command -v rustup >/dev/null && [[ ! -x $HOME/.cargo/bin/rustup ]]; then
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --default-toolchain none --profile minimal --no-modify-path
fi
export PATH="$HOME/.cargo/bin:$PATH"
# shellcheck disable=SC2016  # written for the login shell to expand
grep -qs '.cargo/env' "$HOME/.profile" || echo '. "$HOME/.cargo/env"' >> "$HOME/.profile"
toolchain=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$repo/rust-toolchain.toml")
rustup toolchain install "$toolchain" --profile minimal \
  --component rustfmt,clippy,rust-analyzer,rust-src
command -v cargo-deny >/dev/null || cargo "+$toolchain" install --locked cargo-deny

echo "==> Omarchy themes"
themes=$HOME/.local/share/omarchy
if [[ -d $themes/.git ]]; then
  git -C "$themes" pull -q --ff-only || echo "warning: could not update $themes"
else
  rm -rf "$themes"
  git clone -q --depth 1 --filter=blob:none --sparse https://github.com/basecamp/omarchy.git "$themes"
  git -C "$themes" sparse-checkout set themes
fi

echo "==> fell-dev settings"
mkdir -p "$conf"
# Build output stays on the Linux disk, one dir per checkout. fell-dev
# sources this file, so the shots path is shell-quoted.
{
  # shellcheck disable=SC2016  # $HOME expands when fell-dev sources the file
  printf '%s\n' 'FELL_DEV_TARGETS=$HOME/.cache/fell-target'
  printf 'FELL_DEV_SHOTS=%q\n' "$shots"
} > "$conf/env"
vnc=$conf/wayvnc.conf
if [[ ! -f $vnc ]]; then
  # Read every byte the pipeline makes, so nothing in it can die of SIGPIPE.
  password=$(head -c 32 /dev/urandom | base64 | tr -dc 'A-Za-z0-9')
  password=${password:0:16}
  (umask 077; cat > "$vnc" <<EOF
address=127.0.0.1
port=5911
enable_auth=true
relax_encryption=true
username=$USER
password=$password
EOF
  )
fi
chmod 600 "$vnc"

# Keep the user manager running without a login so `orb -m` commands and
# clones have a session bus.
sudo loginctl enable-linger "$USER"

echo "==> done"
