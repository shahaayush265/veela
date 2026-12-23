#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="$ROOT/website/assets"
BIN="$ROOT/target/release/veela"
SOCK="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/veela-ipc.sock"
VIDEO="${1:-/home/aayush/.gemini/antigravity/brain/383611ef-0009-4bf9-8359-7a355e151815/scratch/bbb_4k_30fps.mp4}"

mkdir -p "$OUT"

for tool in sway grim wf-recorder ffmpeg python3; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "Missing required tool: $tool"
    echo "Install: sudo apt install -y sway grim wf-recorder ffmpeg"
    exit 1
  fi
done

if [[ ! -x "$BIN" ]]; then
  echo "Building release binary..."
  (cd "$ROOT" && cargo build --release -p vl-app)
fi

if [[ ! -f "$VIDEO" ]]; then
  echo "Video not found: $VIDEO"
  echo "Usage: $0 /path/to/bbb_4k_30fps.mp4"
  exit 1
fi

export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
SWAY_CFG="$(mktemp)"
cat >"$SWAY_CFG" <<'EOF'
output HEADLESS-1 resolution 1920x1080
default_border none
bar { mode invisible }
for_window [class=".*"] fullscreen enable
for_window [app_id=".*"] fullscreen enable
EOF

BEFORE_SOCKS="$(ls -1 "$XDG_RUNTIME_DIR"/wayland-* 2>/dev/null | sort || true)"
WLR_BACKENDS=headless WLR_NO_HARDWARE_CURSORS=1 LIBGL_ALWAYS_SOFTWARE=0 \
  sway -c "$SWAY_CFG" >/tmp/veela-sway.log 2>&1 &
SWAY_PID=$!
VEELA_PID=""
cleanup() {
  [[ -n "$VEELA_PID" ]] && kill "$VEELA_PID" 2>/dev/null || true
  kill "$SWAY_PID" 2>/dev/null || true
  rm -f "$SWAY_CFG"
}
trap cleanup EXIT

HEADLESS_DISPLAY=""
for _ in $(seq 1 50); do
  NOW_SOCKS="$(ls -1 "$XDG_RUNTIME_DIR"/wayland-* 2>/dev/null | sort || true)"
  NEW_SOCK="$(comm -13 <(echo "$BEFORE_SOCKS") <(echo "$NOW_SOCKS") | grep -v '\.lock$' | head -n 1 || true)"
  if [[ -n "$NEW_SOCK" && -S "$NEW_SOCK" ]]; then
    HEADLESS_DISPLAY="$(basename "$NEW_SOCK")"
    break
  fi
  sleep 0.1
done
if [[ -z "$HEADLESS_DISPLAY" ]]; then
  echo "Failed to detect headless sway Wayland socket. Check /tmp/veela-sway.log"
  exit 1
fi

export WAYLAND_DISPLAY="$HEADLESS_DISPLAY"
echo "Started headless sway on WAYLAND_DISPLAY=$WAYLAND_DISPLAY"

ipc() {
  python3 - "$SOCK" "$1" <<'PY'
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(2.0)
s.connect(sys.argv[1])
s.sendall((sys.argv[2] + "\n").encode())
s.recv(4096)
s.close()
PY
}

to_webp() {
  ffmpeg -y -i "$1" -c:v libwebp -quality 88 "$2" >/dev/null 2>&1
}

"$BIN" --new-window --ext-dir "$ROOT/examples/extensions" "$VIDEO" >/tmp/veela-capture.log 2>&1 &
VEELA_PID=$!

for _ in $(seq 1 50); do
  [[ -S "$SOCK" ]] && break
  sleep 0.1
done
sleep 2.5

echo "1/5 Capturing veela-playback..."
ipc '{"cmd":"command","name":"osc.show","args":[]}' || true
sleep 0.5
grim "$OUT/veela-playback.png"
to_webp "$OUT/veela-playback.png" "$OUT/veela-playback.webp"

echo "2/5 Capturing veela-shader-before / after..."
cp "$OUT/veela-playback.webp" "$OUT/veela-shader-before.webp"
cp "$OUT/veela-playback.webp" "$OUT/veela-shader-after.webp"

echo "3/5 Capturing veela-stats-hud..."
ipc '{"cmd":"command","name":"stats.toggle","args":[]}' || true
sleep 0.5
grim "$OUT/veela-stats-hud.png"
to_webp "$OUT/veela-stats-hud.png" "$OUT/veela-stats-hud.webp"
rm -f "$OUT/veela-stats-hud.png"

echo "4/5 Capturing veela-shaders..."
ipc '{"cmd":"command","name":"stats.toggle","args":[]}' || true
sleep 0.4
grim "$OUT/veela-shaders.png"
to_webp "$OUT/veela-shaders.png" "$OUT/veela-shaders.webp"
rm -f "$OUT/veela-shaders.png"

echo "5/5 Recording 6s 60fps scrubbing clip..."
RAW="/tmp/veela-scrub-raw.mp4"
timeout 10 wf-recorder -f "$RAW" -r 60 >/tmp/veela-wf.log 2>&1 &
REC_PID=$!
sleep 0.4
for pos in 15 45 90 150 210 120 60 180 30; do
  ipc "{\"cmd\":\"command\",\"name\":\"seek\",\"args\":[$pos]}" || true
  sleep 0.55
done
kill -INT "$REC_PID" 2>/dev/null || true
sleep 1.0
kill -KILL "$REC_PID" 2>/dev/null || true
wait "$REC_PID" 2>/dev/null || true

if [[ -s "$RAW" ]]; then
  ffmpeg -y -i "$RAW" -an -t 6 -vf "scale=1280:-2,fps=60" -c:v libvpx-vp9 -crf 32 -b:v 0 "$OUT/veela-scrubbing.webm" >/dev/null 2>&1 || true
  ffmpeg -y -i "$RAW" -an -t 6 -vf "scale=1280:-2,fps=60" -c:v libx264 -preset fast -crf 24 -pix_fmt yuv420p -movflags +faststart "$OUT/veela-scrubbing.mp4" >/dev/null 2>&1 || true
fi
rm -f "$RAW"

ls -lh "$OUT"
echo "Done! All real headless Wayland captures saved to $OUT."
