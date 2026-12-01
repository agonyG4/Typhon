#!/bin/sh
set -eu
out="${1:?provide an absolute build output directory}"
case "$out" in /*) ;; *) echo 'absolute output required' >&2; exit 1;; esac
mkdir -p "$out"
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cc -O2 -Wall -Wextra -Werror "$here/pipewire-monitor.c" $(pkg-config --cflags --libs libpipewire-0.3) -o "$out/typhon-audio-monitor"
