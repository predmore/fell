#!/usr/bin/env bash
set -eu
app=$1
out=$2
mkdir -p "$out"
chmod +x "$app"
export XDG_RUNTIME_DIR="$(mktemp -d)"
export WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 XDG_SESSION_TYPE=wayland
export VK_DRIVER_FILES="$(find /usr/share/vulkan/icd.d -name 'lvp_icd*.json' -print -quit)"
export LP_NUM_THREADS=2
unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET SWAYSOCK
cat > "$XDG_RUNTIME_DIR/sway.conf" <<'CONF'
xwayland disable
output HEADLESS-1 mode 1440x900
default_border none
focus_follows_mouse no
seat seat0 fallback true
CONF
sway -c "$XDG_RUNTIME_DIR/sway.conf" > "$out/sway.log" 2>&1 &
sway_pid=$!
trap 'kill "$sway_pid" 2>/dev/null || true' EXIT
for attempt in $(seq 100); do
    SWAYSOCK=$(find "$XDG_RUNTIME_DIR" -type s -name 'sway-ipc.*' -print -quit)
    wayland=$(find "$XDG_RUNTIME_DIR" -type s -name 'wayland-*' -print -quit)
    if [[ -n "$SWAYSOCK" && -n "$wayland" ]]; then
       break
    fi
    if ! kill -0 "$sway_pid"; then
       cat "$out/sway.log"
       exit 1
    fi
    sleep .1
done
export SWAYSOCK WAYLAND_DISPLAY="${wayland##*/}"
export XDG_CONFIG_HOME="$XDG_RUNTIME_DIR/config" XDG_DATA_HOME="$XDG_RUNTIME_DIR/data"
export XDG_CACHE_HOME="$XDG_RUNTIME_DIR/cache" XDG_STATE_HOME="$XDG_RUNTIME_DIR/state"
export FELL_FRAME_LOG="$out/frames.jsonl"
export FELL_WINDOW=1440x900 FELL_OMARCHY_THEME="$XDG_RUNTIME_DIR/theme/colors.toml"
mkdir -p "${FELL_OMARCHY_THEME%/*}" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME" "$XDG_STATE_HOME"
theme() {
    cp "qa-126/themes/$1/colors.toml" "$FELL_OMARCHY_THEME"
    sleep .5
}
mouse() {
    swaymsg "seat seat0 cursor set $1 $2"
    swaymsg "seat seat0 cursor press button$3"
    swaymsg "seat seat0 cursor release button$3"
    swaymsg 'seat seat0 cursor set 40 40'
    sleep .5
}
theme tokyo-night
"$app" --trace --demo > "$out/fell.log" 2>&1 &
app_pid=$!
for attempt in $(seq 120); do
    kill -0 "$app_pid" || { cat "$out/fell.log"; exit 1; }
    if swaymsg -t get_tree | jq -e 'any(.. | objects; .app_id? == "dev.predmore.fell")' >/dev/null; then
       break
    fi
    sleep .1
done
sleep .5
mouse 230 144 1
grim "$out/dark-before.png"
toggle() {
    wtype -k space -s 90 -k question -s 90 -k p
}
mouse 500 887 3
grim "$out/mouse-on.png"
mouse 1370 887 1
grim "$out/mouse-off.png"
toggle
sleep .5
grim "$out/dark-after.png"
mouse 1370 887 1
theme catppuccin-latte
grim "$out/light-before.png"
wtype -k Escape -s 130 -k colon -s 130 'frame times' -s 300 -k Return
sleep .7
grim "$out/light-after.png"
mouse 1370 887 1
theme tokyo-night
swaymsg 'output HEADLESS-1 mode 760x900'
sleep .5
grim "$out/narrow-before.png"
mouse 500 887 3
grim "$out/narrow-after.png"
mouse 680 887 1
swaymsg 'output HEADLESS-1 mode 980x720'
sleep .5
wf-recorder -f "$out/keys.mp4" > "$out/recorder.log" 2>&1 &
recorder=$!
sleep 1
toggle
sleep .7
wtype -d 120 'jjjkk'
sleep .6
toggle
sleep 1
kill -INT "$recorder"
wait "$recorder"

cp "$XDG_STATE_HOME"/fell/trace/*.jsonl "$out/trace.jsonl"
