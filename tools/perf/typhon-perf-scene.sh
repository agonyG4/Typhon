#!/usr/bin/env bash
# Enable perf sampling for one named scene while recording per-thread CPU of
# the compositor, then disable it again. Scene boundaries are written to
# scenes.tsv as CLOCK_MONOTONIC seconds so `perf report --time` can slice the
# single session perf.data per scene.
#
#   tools/perf/typhon-perf-scene.sh <label> <seconds> [command ...]
#
# With a command, the command runs during the window (e.g. a client or the
# Vesktop CDP scroll script) and the window ends when it exits or the timeout
# expires, whichever is first.
#
# Works on KWin too (TYPHON_PERF_DIR unset there has no FIFO): it then only
# records per-thread CPU, which is the cross-compositor comparison.
set -euo pipefail

label="$1"; seconds="$2"; shift 2
out_dir="${TYPHON_PERF_DIR:-/mnt/Aether/Desktop/GitHub/Typhon-target/diagnostics/perf}"
here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
mkdir -p -- "$out_dir"

compositor_pid="${COMPOSITOR_PID:-$(pgrep -x oblivion-one || pgrep -x kwin_wayland || true)}"
if [[ -z "$compositor_pid" ]]; then
    echo "no compositor process found" >&2
    exit 1
fi
compositor_pid="${compositor_pid%%$'\n'*}"

perf_ctl() {
    [[ -p "$out_dir/perf.ctl" ]] || return 0
    # A FIFO without a live perf reader would block forever.
    timeout 5 bash -c 'printf "%s\n" "$1" >"$2"; read -r _ <"$3"' _ \
        "$1" "$out_dir/perf.ctl" "$out_dir/perf.ack" || echo "perf control '$1' timed out" >&2
}

mono() { python3 -c 'import time; print(f"{time.clock_gettime(time.CLOCK_MONOTONIC):.6f}")'; }

perf_ctl enable
start="$(mono)"
python3 "$here/thread_cpu.py" "$seconds" "$compositor_pid" ${EXTRA_PIDS:-} \
    >"$out_dir/$label.threads.txt" &
sampler=$!
if (($#)); then
    timeout "$seconds" "$@" || true
else
    sleep "$seconds"
fi
wait "$sampler" || true
end="$(mono)"
perf_ctl disable
printf '%s\t%s\t%s\n' "$label" "$start" "$end" >>"$out_dir/scenes.tsv"
head -12 "$out_dir/$label.threads.txt"
