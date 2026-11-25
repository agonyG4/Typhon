#!/usr/bin/env bash
# Launch the compositor under `perf record` with sampling disabled until a
# bench script enables it through the control FIFO. Use it as the launcher's
# release binary:
#
#   OBLIVION_ONE_BINARY=/home/agony/GitHub/Typhon/tools/perf/typhon-perf-wrap.sh \
#       bin/start-oblivion-one
#
# perf must be the compositor's parent: ptrace_scope=1 blocks attaching later,
# and perf_event_paranoid=2 still allows user-space sampling of a child.
# Sampling stays off (-D -1) until typhon-perf-scene.sh writes "enable".
set -euo pipefail

real_binary="${TYPHON_PERF_REAL_BINARY:-/home/agony/GitHub/Typhon/target/release/oblivion-one}"
out_dir="${TYPHON_PERF_DIR:-/mnt/Aether/Desktop/GitHub/Typhon-target/diagnostics/perf}"
mkdir -p -- "$out_dir"
ctl="$out_dir/perf.ctl"
ack="$out_dir/perf.ack"
rm -f -- "$ctl" "$ack"
mkfifo -m 600 -- "$ctl" "$ack"
stamp="$(date +%Y%m%d-%H%M%S)"
printf '%s\n' "$real_binary" >"$out_dir/session-$stamp.binary"
sha256sum -- "$real_binary" >>"$out_dir/session-$stamp.binary"

# DWARF unwinding works with the release profile (line tables + unwind
# tables); no frame-pointer build is needed. 499 Hz keeps overhead small.
# --user-callchains is required: with perf_event_paranoid=2 any callchain
# request that does not exclude kernel frames fails to open the event.
exec perf record \
    -F "${TYPHON_PERF_FREQ:-499}" \
    --call-graph "dwarf,${TYPHON_PERF_STACK:-16384}" \
    -e cycles:u \
    --user-callchains \
    --clockid CLOCK_MONOTONIC \
    -D -1 \
    --control "fifo:$ctl,$ack" \
    -o "$out_dir/session-$stamp.perf.data" \
    -- "$real_binary" "$@"
