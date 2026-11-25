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
sleep 3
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
