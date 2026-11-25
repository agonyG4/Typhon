#!/usr/bin/env bash
# Summarise one scene of a perf session recorded by typhon-perf-wrap.sh.
#
#   tools/perf/typhon-perf-report.sh <session.perf.data> <scene-label>
#
# Prints per-thread self time (comm), the top self symbols, and the top
# inclusive symbols of the compositor DSO, limited to the scene's time window.
set -euo pipefail

data="$1"; label="$2"
dir="$(dirname -- "$data")"
window="$(awk -F'\t' -v l="$label" '$1 == l { print $2 "," $3 }' "$dir/scenes.tsv" | tail -1)"
[[ -n "$window" ]] || { echo "scene $label not in $dir/scenes.tsv" >&2; exit 1; }
# The wrapped session is still recording: read a snapshot with a patched
# header (perf finalises it only on exit).
snapshot="${data%.perf.data}.snapshot.perf.data"
python3 "$(dirname -- "$0")/perf_live_snapshot.py" "$data" "$snapshot"
# perf follows every child of the compositor (shell, apps); keep only the
# compositor's own threads.
pid="${COMPOSITOR_PID:-$(pgrep -x oblivion-one | head -1)}"
common=(-i "$snapshot" --time "$window" --pid "$pid" --stdio --percentage relative --percent-limit 0.7)

echo "### threads ($label)"
perf report "${common[@]}" --no-children --sort comm -g none 2>/dev/null | grep -E '^ +[0-9]'
echo "### self symbols"
perf report "${common[@]}" --no-children --sort comm,dso,sym -g none 2>/dev/null | grep -E '^ +[0-9]' | head -40
echo "### inclusive (oblivion-one symbols)"
perf report "${common[@]}" --children --dsos oblivion-one --sort comm,sym -g none 2>/dev/null | grep -E '^ +[0-9]' | head -60
