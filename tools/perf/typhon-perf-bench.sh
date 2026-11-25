#!/usr/bin/env bash
# Compositor-neutral CPU bench. Run it inside the session to measure (Typhon
# under typhon-perf-wrap.sh, or KWin for comparison). Each scene records
# per-thread CPU; under the perf wrapper it also enables sampling.
#
#   tools/perf/typhon-perf-bench.sh <run-label>
#
# Scenes:
#   idle      nothing animating for 10 s
#   cube      vkcube --wsi wayland windowed (one continuous vsync client)
#   vesktop   Vesktop scroll through the CDP script, only when a diagnostic
#             Vesktop listens on 127.0.0.1:19422
# Keep the desktop as it is between runs; compare runs in the same boot.
# New windows cascade by window count, and a client under a blurred bar or
# Dock makes that blur rerun every frame, so on Typhon the cube is moved to
# a fixed spot clear of the shell (CUBE_X/CUBE_Y, default output centre).
set -euo pipefail

run="${1:?run label}"
here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
base="${TYPHON_PERF_DIR:-/mnt/Aether/Desktop/GitHub/Typhon-target/diagnostics/perf}"
export TYPHON_PERF_DIR="$base"
diagnostics="$(dirname -- "$base")"
scene() { "$here/typhon-perf-scene.sh" "$run-$1" "${@:2}"; }

echo "== idle"
sleep 2
scene idle 10

echo "== cube"
vkcube --wsi wayland >/dev/null 2>&1 &
gears=$!  # client pid
sleep 2
astreactl="$here/../../target/release/astreactl"
if pgrep -x oblivion-one >/dev/null && [[ -x "$astreactl" ]]; then
    cube_id="$("$astreactl" --instance "${TYPHON_INSTANCE:-oblivion-one-tty}" --json windows 2>/dev/null | python3 -c '
import json, sys
ids = [w["id"] for w in json.load(sys.stdin)["windows"] if w.get("pid") == int(sys.argv[1])]
print(ids[0] if ids else "")' "$gears")"
    if [[ -n "$cube_id" ]]; then
        "$astreactl" --instance "${TYPHON_INSTANCE:-oblivion-one-tty}" window move "$cube_id" "${CUBE_X:-710}" "${CUBE_Y:-290}" || true
    else
        echo "cube window not found; placement not fixed" >&2
    fi
fi
sleep 1
EXTRA_PIDS="$gears" scene cube 10
kill "$gears" 2>/dev/null || true
wait "$gears" 2>/dev/null || true

if curl -sf http://127.0.0.1:19422/json/list >/dev/null 2>&1; then
    echo "== vesktop"
    renderer="$(pgrep -f 'vesktop.*type=renderer' | head -1 || true)"
    gpu="$(pgrep -f 'vesktop.*type=gpu-process' | head -1 || true)"
    EXTRA_PIDS="$renderer $gpu" scene vesktop 40 \
        env VBENCH_RESET_SCROLL=1 node "$diagnostics/vesktop-latency.mjs" scroll _ "perf-$run"
else
    echo "== vesktop skipped (no CDP on 127.0.0.1:19422)"
fi
echo "results in $base ($run-*)"
