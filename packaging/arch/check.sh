#!/usr/bin/env bash
# Release checks for the Arch package on a clean Arch installation:
#
#   packaging/arch/check.sh NEW_PKG NEW_TARBALL EVIDENCE_DIR [PREVIOUS_PKG] [PREVIOUS_TARBALL]
#
# Run as root in a fresh container of the package's architecture. It checks:
#
# 1. A fresh `pacman -U` pulls in every library fell needs, and Fell opens
#    from its desktop entry under a headless Wayland session.
# 2. `fell --version`, `fell mcp --version` and `fell-mcp --version` agree.
# 3. `pacman -U` over PREVIOUS_PKG keeps an existing profile, and the new
#    version reads it.
# 4. The same through a signed [fell] repository and `pacman -Syu`.
# 5. Moving a ~/.local/bin install (PREVIOUS_TARBALL) to the package with the
#    commands in packaging/arch/README.md keeps the profile, and the launcher
#    and PATH then start /usr/bin/fell.
#
# Without PREVIOUS_PKG, the upgrades start from the new tarball repackaged as
# version 0.0.0. Without PREVIOUS_TARBALL, the migration starts from the new
# tarball. Screenshots of each launch go to EVIDENCE_DIR.
set -euo pipefail

if [[ $# -lt 3 || $# -gt 5 ]]; then
  echo "usage: $0 NEW_PKG NEW_TARBALL EVIDENCE_DIR [PREVIOUS_PKG] [PREVIOUS_TARBALL]" >&2
  exit 2
fi
here=$(cd "$(dirname "$0")" && pwd)
new_pkg=$(realpath "$1")
new_tarball=$(realpath "$2")
mkdir -p "$3"
evidence=$(realpath "$3")
previous_pkg=${4:+$(realpath "$4")}
previous_tarball=${5:+$(realpath "$5")}
arch=$(uname -m)
app_id=dev.predmore.fell
work=$(mktemp -d)
# shellcheck disable=SC2154 # status is assigned inside the trap.
trap 'status=$?; stop_sessions; chown -R --reference="$evidence" "$evidence"; rm -rf "$work"; exit $status' EXIT

step() { printf '\n==> %s\n' "$*"; }
fail() {
  echo "FAIL: $*" >&2
  exit 1
}
pac() { pacman --noconfirm --noprogressbar --disable-sandbox-filesystem "$@"; }
# pkgver-pkgrel from a package file.
pkg_version() { pacman -Qip "$1" | sed -n 's/^Version *: //p'; }
installed_version() { pacman -Q fell | cut -d' ' -f2; }

new_version=$(pkg_version "$new_pkg")
echo "checking fell $new_version on $arch"

# --- Headless Wayland sessions -------------------------------------------

sessions=()

# Create USER with a session: sway on the headless backend with the CPU
# renderer, and a D-Bus session bus when dbus-daemon is installed.
add_user() {
  local user=$1 uid runtime
  useradd --create-home --shell /bin/bash "$user"
  uid=$(id -u "$user")
  runtime=/run/user/$uid
  install -d -m 0700 -o "$user" -g "$user" "$runtime"
  runuser -u "$user" -- mkdir -p "/home/$user/.config/sway"
  cat >"/home/$user/.config/sway/config" <<'EOF'
output HEADLESS-1 resolution 1280x800
default_border none
EOF
  chown "$user": "/home/$user/.config/sway/config"
  {
    echo "HOME=/home/$user"
    echo "USER=$user"
    echo "XDG_RUNTIME_DIR=$runtime"
    echo "PATH=/home/$user/.local/bin:/usr/local/bin:/usr/bin"
    echo "WLR_BACKENDS=headless"
    echo "WLR_RENDERER=pixman"
    echo "WLR_LIBINPUT_NO_DEVICES=1"
    echo "XDG_SESSION_TYPE=wayland"
    echo "XDG_CURRENT_DESKTOP=sway"
    # lavapipe: the containers have no GPU.
    echo "LIBGL_ALWAYS_SOFTWARE=1"
  } >"$runtime/env"
  if command -v dbus-daemon >/dev/null; then
    runuser -u "$user" -- dbus-daemon --session --fork --address="unix:path=$runtime/bus" >/dev/null
    echo "DBUS_SESSION_BUS_ADDRESS=unix:path=$runtime/bus" >>"$runtime/env"
  fi
  local env
  mapfile -t env <"$runtime/env"
  runuser -u "$user" -- env -i "${env[@]}" sway -c "/home/$user/.config/sway/config" \
    >"$work/sway-$user.log" 2>&1 &
  sessions+=("$user")
  local socket ipc
  for _ in $(seq 100); do
    socket=$(find "$runtime" -maxdepth 1 -name 'wayland-*' -type s -printf '%f\n' | head -n1)
    ipc=$(find "$runtime" -maxdepth 1 -name 'sway-ipc.*.sock' -type s | head -n1)
    [[ -n $socket && -n $ipc ]] && break
    sleep 0.1
  done
  if [[ -z $socket || -z $ipc ]]; then
    cat "$work/sway-$user.log" >&2
    fail "sway did not start for $user"
  fi
  printf 'WAYLAND_DISPLAY=%s\nSWAYSOCK=%s\n' "$socket" "$ipc" >>"$runtime/env"
}

stop_sessions() {
  local user
  for user in "${sessions[@]}"; do
    pkill -u "$user" 2>/dev/null || true
  done
}

# Run a command as USER in their session, from their home directory.
as_user() {
  local user=$1 env
  shift
  mapfile -t env <"/run/user/$(id -u "$user")/env"
  runuser -u "$user" -- env -i "${env[@]}" bash -c 'cd && exec "$@"' bash "$@"
}

# The pid of Fell's main window in USER's session, if it is mapped.
window_pid() {
  as_user "$1" swaymsg -t get_tree -r |
    jq -r --arg app "$app_id" '.. | objects | select(.app_id? == $app) | .pid' | head -n1
}

launch_logs() {
  local user=$1 name=$2
  echo "--- gtk-launch, sway and Fell logs for $name" >&2
  cat "$work/launch-$name.log" "$work/sway-$user.log" >&2 || true
  find "/home/$user/.local/state/fell" -type f -name '*.log' -exec tail -n 60 {} + >&2 2>/dev/null || true
}

# Open Fell from its desktop entry, as a launcher does, wait for the window,
# and check which binary it started. Screenshot it as EVIDENCE_DIR/NAME.png,
# then close it.
launch() {
  local user=$1 want=$2 name=$3 pid="" exe
  if [[ -n $(window_pid "$user") ]]; then fail "Fell is already open for $user"; fi
  as_user "$user" gtk-launch "$app_id" >"$work/launch-$name.log" 2>&1 ||
    { cat "$work/launch-$name.log" >&2; fail "gtk-launch $app_id failed for $user"; }
  for _ in $(seq 240); do
    pid=$(window_pid "$user")
    [[ -n $pid ]] && break
    sleep 0.5
  done
  if [[ -z $pid ]]; then
    launch_logs "$user" "$name"
    fail "$name: Fell's window did not open within 120 s"
  fi
  # Read it as the user: root in a container without CAP_SYS_PTRACE cannot.
  exe=$(as_user "$user" readlink "/proc/$pid/exe" || true)
  [[ $exe == "$want" ]] || { launch_logs "$user" "$name"; fail "$name: the launcher started '$exe', expected $want"; }
  # Let the first frames settle, then check Fell is still running.
  sleep 3
  if [[ ! -d /proc/$pid || -z $(window_pid "$user") ]]; then
    launch_logs "$user" "$name"
    fail "$name: Fell exited after its window opened"
  fi
  local shot
  shot=/run/user/$(id -u "$user")/$name.png
  as_user "$user" grim "$shot"
  install -m 0644 "$shot" "$evidence/$name.png"
  kill "$pid"
  for _ in $(seq 100); do
    [[ -d /proc/$pid ]] || break
    sleep 0.1
  done
  if [[ -d /proc/$pid ]]; then
    kill -9 "$pid"
    fail "$name: Fell did not exit on SIGTERM"
  fi
  echo "$name: the launcher opened $exe ($name.png)"
}

# --- Profiles ------------------------------------------------------------

# An IMAP account, the mailbox store Fell creates on first launch, and an
# agent grant in that store. Nothing listens on the IMAP port; sync fails
# quietly and the profile stays as written.
make_profile() {
  local user=$1 fell=$2 name=$3
  as_user "$user" bash -euc '
    mkdir -p ~/.config/fell/accounts
    umask 077
    cat > ~/.config/fell/accounts/mail.toml <<EOF
backend = "imap"
email = "release-check@example.org"
name = "Release check"
username = "release-check@example.org"
password = "release-check"
host = "127.0.0.1"
port = 1143
security = "plain"
EOF
  '
  launch "$user" "$fell" "$name-profile"
  as_user "$user" "$fell" mcp grant packaging-check --account mail --read --draft >/dev/null
}

# The profile's files with their modes and hashes. Nothing may run Fell
# between two snapshots that are compared with `same_files`.
profile_files() {
  local user=$1 into=$2
  as_user "$user" bash -euc '
    find .config/fell .local/share/fell -type f -printf "%m %p\n" | sort
    find .config/fell .local/share/fell -type f -print0 | sort -z | xargs -0 sha256sum
  ' >"$into"
}

same_files() {
  local before=$1 after=$2 what=$3
  diff -u "$before" "$after" || fail "$what changed the profile's files"
  echo "$what kept the profile: $(($(wc -l <"$after") / 2)) files unchanged"
}

# FELL reads the test account and agent grant from USER's profile.
reads_profile() {
  local user=$1 fell=$2 out
  out=$({
    as_user "$user" "$fell" account list
    as_user "$user" "$fell" mcp list
  } 2>&1)
  grep -qF 'release-check@example.org' <<<"$out" || { printf '%s\n' "$out" >&2; fail "$fell does not list the test account"; }
  grep -qF 'packaging-check' <<<"$out" || { printf '%s\n' "$out" >&2; fail "$fell does not list the test agent"; }
}

check_versions() {
  local prefix=$1 got
  for command in "fell --version" "fell mcp --version" "fell-mcp --version"; do
    read -ra argv <<<"$command"
    got=$("$prefix/${argv[0]}" "${argv[@]:1}")
    [[ $got == "$expected" ]] || fail "$prefix/$command printed '$got', expected '$expected'"
  done
  echo "$prefix: fell, fell mcp and fell-mcp all print $expected"
}

# --- 1. Fresh install -------------------------------------------------------

step "Fresh install of $(basename "$new_pkg")"
pac -Syu >/dev/null
# Fell depends on vulkan-driver. A desktop already has one for its GPU; this
# container has none, so provide lavapipe, the CPU driver, before pacman
# would pick the first of many providers.
pac -S --needed vulkan-swrast >/dev/null
pac -U "$new_pkg"
[[ $(installed_version) == "$new_version" ]] || fail "pacman installed $(installed_version)"
pacman -Qkk fell
# package.sh checked that the package carries the tarball's binaries, so the
# tarball's build version is the one every command must print.
mkdir "$work/tarball"
tar -C "$work/tarball" --strip-components=1 -xzf "$new_tarball"
expected=$("$work/tarball/fell" --version)

# Every library fell links must come from a declared dependency: nothing
# else is installed yet.
for program in /usr/bin/fell /usr/bin/fell-mcp; do
  if ldd "$program" | grep -F 'not found'; then
    fail "$program links a library no dependency provides"
  fi
done
# fell loads these at runtime rather than linking them.
for library in libwayland-client.so.0 libvulkan.so.1 libxkbcommon.so.0; do
  [[ -e /usr/lib/$library ]] || fail "no dependency provides $library"
done
[[ -n $(find /usr/share/vulkan/icd.d -name '*.json' 2>/dev/null) ]] || fail "no Vulkan driver is installed"
command -v xdg-open >/dev/null || fail "no dependency provides xdg-open"
[[ -n $(fc-list) ]] || fail "no dependency provides a font"
check_versions /usr/bin

step "Install the session tools for the launch checks"
pac -S --needed sway grim jq desktop-file-utils diffutils >/dev/null
# Arch gives sway the cap_sys_nice file capability. Docker's default
# capability set leaves that out, so exec fails with EPERM. Run sway
# without it here.
setcap -r /usr/bin/sway 2>/dev/null || true
desktop-file-validate /usr/share/applications/$app_id.desktop /usr/share/applications/$app_id.compose.desktop

add_user fresh
launch fresh /usr/bin/fell fresh-install

# --- Upgrade baselines --------------------------------------------------

# A candidate build can be older than the latest release, for example
# 0.1.0rc1 after 0.1.0 shipped. There is nothing to upgrade from then.
if [[ -n $previous_pkg && $(vercmp "$(pkg_version "$previous_pkg")" "$new_version") -ge 0 ]]; then
  echo "$(basename "$previous_pkg") is not older than $new_version; not upgrading from it"
  previous_pkg=
fi
if [[ -z $previous_pkg ]]; then
  step "No older package: repackage the new tarball as 0.0.0"
  FELL_PKGVER=0.0.0 "$here/package.sh" "$new_tarball" "$work/previous" >/dev/null
  previous_pkg=$work/previous/fell-0.0.0-1-$arch.pkg.tar.zst
fi
previous_version=$(pkg_version "$previous_pkg")

# --- 3. pacman -U upgrade ----------------------------------------------

step "Upgrade $previous_version -> $new_version with pacman -U"
pac -R fell >/dev/null
pac -U "$previous_pkg" >/dev/null
[[ $(installed_version) == "$previous_version" ]] || fail "pacman installed $(installed_version)"
add_user upgrade
make_profile upgrade /usr/bin/fell upgrade
reads_profile upgrade /usr/bin/fell
profile_files upgrade "$work/upgrade-before"
pac -U "$new_pkg"
[[ $(installed_version) == "$new_version" ]] || fail "pacman -U left $(installed_version)"
profile_files upgrade "$work/upgrade-after"
same_files "$work/upgrade-before" "$work/upgrade-after" "pacman -U"
reads_profile upgrade /usr/bin/fell
launch upgrade /usr/bin/fell upgrade-opened

# --- 4. Signed repository and pacman -Syu --------------------------------

step "Upgrade $previous_version -> $new_version from a signed [fell] repository"
pac -R fell >/dev/null
export GNUPGHOME=$work/gnupg
install -d -m 0700 "$GNUPGHOME"
gpg --batch --quiet --passphrase '' --quick-gen-key 'Fell release check <release-check@invalid>' ed25519 sign never
key=$(gpg --batch --with-colons --list-secret-keys | awk -F: '/^fpr:/ { print $10; exit }')
gpg --batch --armor --export "$key" >"$work/fell.asc"
pacman-key --init >/dev/null 2>&1 || true
pacman-key --add "$work/fell.asc" >/dev/null
pacman-key --lsign-key "$key" >/dev/null

publish_repo() {
  local pkg=$1
  rm -rf "$work/signed"
  mkdir -p "$work/signed"
  cp "$pkg" "$work/signed/"
  "$here/sign.sh" "$key" "$work/signed/$(basename "$pkg")"
  "$here/repo.sh" "$work/repo.new" "$work/signed/$(basename "$pkg")" >/dev/null
  "$here/sign.sh" "$key" "$work/repo.new/fell.db" "$work/repo.new/fell.files"
  rm -rf "/srv/fell/$arch"
  mkdir -p /srv/fell
  mv "$work/repo.new" "/srv/fell/$arch"
}

publish_repo "$previous_pkg"
# Fetch Fell from the repository, not from a package cache a reused image
# may hold, whose signatures would not match this run's key.
rm -f /var/cache/pacman/pkg/fell-*
cp /etc/pacman.conf "$work/pacman.conf.orig"
# The same entry the README asks users to add, with a local server.
cat >>/etc/pacman.conf <<'EOF'

[fell]
SigLevel = Required DatabaseRequired
Server = file:///srv/fell/$arch
EOF
pac -Sy fell >/dev/null
[[ $(installed_version) == "$previous_version" ]] || fail "pacman -S installed $(installed_version)"
pacman -Si fell | grep -Eq '^Repository *: fell$' || fail "fell did not come from the [fell] repository"
add_user repo
make_profile repo /usr/bin/fell repo
reads_profile repo /usr/bin/fell
profile_files repo "$work/repo-before"
publish_repo "$new_pkg"
pac -Syu
[[ $(installed_version) == "$new_version" ]] || fail "pacman -Syu left $(installed_version)"
profile_files repo "$work/repo-after"
same_files "$work/repo-before" "$work/repo-after" "pacman -Syu"
reads_profile repo /usr/bin/fell
launch repo /usr/bin/fell repo-opened

step "pacman refuses a database signed by an untrusted key"
untrusted=$work/untrusted
install -d -m 0700 "$untrusted"
GNUPGHOME=$untrusted gpg --batch --quiet --passphrase '' --quick-gen-key 'Not Fell <untrusted@invalid>' ed25519 sign never
other=$(GNUPGHOME=$untrusted gpg --batch --with-colons --list-secret-keys | awk -F: '/^fpr:/ { print $10; exit }')
cp "/srv/fell/$arch/fell.db" "$work/fell.db.good"
cp "/srv/fell/$arch/fell.db.sig" "$work/fell.db.sig.good"
GNUPGHOME=$untrusted "$here/sign.sh" "$other" "/srv/fell/$arch/fell.db"
if pac -Syy >"$work/untrusted.log" 2>&1; then
  cat "$work/untrusted.log" >&2
  fail "pacman accepted a repository database signed by an untrusted key"
fi
grep -Ei 'signature|PGP' "$work/untrusted.log" || { cat "$work/untrusted.log" >&2; fail "pacman failed for a reason other than the signature"; }
cp "$work/fell.db.good" "/srv/fell/$arch/fell.db"
cp "$work/fell.db.sig.good" "/srv/fell/$arch/fell.db.sig"
pac -Syy >/dev/null

# Leave the repository configuration as the image had it.
cp "$work/pacman.conf.orig" /etc/pacman.conf
pac -Syy >/dev/null

# --- 5. Move a ~/.local/bin install to the package -----------------------

old_tarball=${previous_tarball:-$new_tarball}
step "Move a manual install of $(basename "$old_tarball") to the package"
pac -R fell >/dev/null
add_user manual
# The manual install packaging/linux/README.md describes.
as_user manual bash -euc '
  cd "$(mktemp -d)"
  tar -xzf "$1"
  cd fell-*-linux
  install -Dm755 -t ~/.local/bin fell fell-mcp
  install -Dm644 -t ~/.local/share/applications dev.predmore.fell.desktop dev.predmore.fell.compose.desktop
  install -Dm644 -t ~/.local/share/icons/hicolor/256x256/apps dev.predmore.fell.png
' bash "$old_tarball"
manual_fell=/home/manual/.local/bin/fell
make_profile manual "$manual_fell" manual
# A custom agent ID, which the move must keep.
as_user manual fell mcp add codex --agent my-codex --read --draft --write >/dev/null 2>&1
grep -qF "/home/manual/.local/bin/fell-mcp" /home/manual/.codex/config.toml ||
  fail "fell mcp add did not point Codex at ~/.local/bin/fell-mcp"
as_user manual fell mcp list >"$work/manual-grants-before" 2>&1
reads_profile manual "$manual_fell"
profile_files manual "$work/manual-before"

pac -U "$new_pkg"
# Before the move the manual copies still win, which is why the README
# has the next step.
[[ $(as_user manual bash -c 'command -v fell') == "$manual_fell" ]] ||
  fail "expected ~/.local/bin/fell to come first on PATH before the move"

# Run the commands from packaging/arch/README.md as written.
awk '/<!-- migration:begin -->/ { on = 1; next } /<!-- migration:end -->/ { on = 0 }
     on && /^```/ { block = !block; next } on && block' "$here/README.md" >"$work/migrate.sh"
[[ -s $work/migrate.sh ]] || fail "README.md has no migration commands between its markers"
echo "Running the README's migration commands:"
sed 's/^/    /' "$work/migrate.sh"
chmod 0644 "$work/migrate.sh"
chmod 0755 "$work"
as_user manual bash -eu "$work/migrate.sh"
[[ $(as_user manual bash -c 'command -v fell') == /usr/bin/fell ]] || fail "fell on PATH is not /usr/bin/fell after the move"
[[ $(as_user manual bash -c 'command -v fell-mcp') == /usr/bin/fell-mcp ]] || fail "fell-mcp on PATH is not /usr/bin/fell-mcp after the move"
profile_files manual "$work/manual-after"
same_files "$work/manual-before" "$work/manual-after" "the move"
reads_profile manual /usr/bin/fell
as_user manual fell mcp list >"$work/manual-grants-after" 2>&1
diff -u "$work/manual-grants-before" "$work/manual-grants-after" || fail "the move changed agent grants"
grep -qF my-codex "$work/manual-grants-after" || fail "the move lost the my-codex grant"
grep -qF -- '"--agent", "my-codex"' /home/manual/.codex/config.toml || {
  cat /home/manual/.codex/config.toml >&2
  fail "the move changed the Codex entry's agent ID"
}
if grep -qF /.local/bin/ /home/manual/.codex/config.toml || ! grep -qF /usr/bin/fell-mcp /home/manual/.codex/config.toml; then
  cat /home/manual/.codex/config.toml >&2
  fail "the Codex entry does not point at /usr/bin/fell-mcp after the move"
fi
launch manual /usr/bin/fell manual-moved
check_versions /usr/bin

step "All Arch package checks passed for $new_version on $arch"
