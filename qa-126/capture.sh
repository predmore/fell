#!/usr/bin/env bash
set -eu
app=$1
out=$2
mode=$3
width=$4
height=$5
mkdir -p "$out"
chmod +x "$app"
export XDG_RUNTIME_DIR="$(mktemp -d)"
export XDG_SESSION_TYPE=wayland WAYLAND_DISPLAY=fell-evidence
export XDG_CONFIG_HOME="$XDG_RUNTIME_DIR/config" XDG_DATA_HOME="$XDG_RUNTIME_DIR/data"
export XDG_CACHE_HOME="$XDG_RUNTIME_DIR/cache" XDG_STATE_HOME="$XDG_RUNTIME_DIR/state"
export VK_DRIVER_FILES="$(find /usr/share/vulkan/icd.d -name 'lvp_icd*.json' -print -quit)" LP_NUM_THREADS=2
export FELL_WINDOW="${width}x${height}"
export FELL_FRAME_LOG="$out/$mode-frames.jsonl"
theme=tokyo-night
if [[ $mode == light ]]; then theme=catppuccin-latte; fi
export FELL_OMARCHY_THEME="$PWD/qa-126/themes/$theme/colors.toml"
mkdir -p "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_CACHE_HOME" "$XDG_STATE_HOME"
weston --no-config --backend=x11 --shell=kiosk --renderer=pixman \
    --width="$width" --height="$height" --socket="$WAYLAND_DISPLAY" --log="$out/$mode-weston.log" &
weston_pid=$!
trap 'kill "$weston_pid" 2>/dev/null || true' EXIT
for attempt in $(seq 100); do
    if [[ -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]]; then
        window=$(sed -nE 's/^.*window id ([0-9]+)$/\1/p' "$out/$mode-weston.log" | head -1)
        if [[ -n "$window" ]]; then break; fi
    fi
    sleep .1
done
env -u DISPLAY "$app" --trace --demo > "$out/$mode-fell.log" 2>&1 &
app_pid=$!
trace=""
for attempt in $(seq 120); do
    kill -0 "$app_pid" || { cat "$out/$mode-fell.log"; exit 1; }
    trace=$(find "$XDG_STATE_HOME" -name '*.jsonl' -print -quit)
    if [[ -n "$trace" ]] && grep -q '"event":"usable_inbox_paint"' "$trace"; then break; fi
    sleep .1
done
xdotool windowfocus "$window"
mouse() {
    xdotool mousemove --window "$window" "$1" "$2" click "$3" mousemove --window "$window" 2 2
    sleep .45
}
shot() {
    ffmpeg -v error -y -f x11grab -video_size "${width}x${height}" -i "$DISPLAY" -frames:v 1 "$1"
}
toggle() { xdotool key --delay 90 space question p; }
mouse 240 141 1
if [[ $mode == keys ]]; then
    ffmpeg -v error -y -f x11grab -framerate 30 -video_size "${width}x${height}" -i "$DISPLAY" \
      -t 5 -c:v libx264 -preset ultrafast -crf 19 -pix_fmt yuv420p "$out/keys.mp4" &
    recorder=$!
    sleep .6
    toggle
    sleep .8
    xdotool key --delay 140 j j j k k
    sleep .6
    toggle
    wait "$recorder"
else
    shot "$out/$mode-before.png"
    case $mode in
      dark) toggle ;;
      light)
        xdotool key colon
        sleep .15
        xdotool type --delay 25 'frame times'
        xdotool key Return
        ;;
      narrow) mouse 390 "$((height-13))" 3 ;;
    esac
    sleep .6
    shot "$out/$mode-after.png"
    mouse "$((width-70))" "$((height-13))" 1
    shot "$out/$mode-closed.png"
fi
cp "$trace" "$out/$mode-trace.jsonl"
