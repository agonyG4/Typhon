#!/usr/bin/env python3
"""True Tone for the Typhon display, driven by an iPhone's ambient light sensor.

The iPhone's CoreBrightness logs ~4 ambient samples per second
(`sample update (mode 2): lux=… CCT=…`). Its CCT field is calibrated: with the
phone facing this monitor at D65 it read 6494-6531 K. (The logged xy and the
"Harmony" white point ramps live in an uncalibrated space — they read ~8600 K
for the same white — so they are not used.)

The display white point moves from D65 toward the ambient CCT by --strength,
clamped to [--min, --max], and each change ramps over --ramp seconds through
`astreactl whitepoint set kelvin=K`. On exit the white point is reset.

Keep the phone's front sensor away from this monitor, or it measures the
display it is tinting.

Usage: truetone-sync.py [--strength 0.5] [--min 4500] [--max 7500] [--dry-run]
"""

from __future__ import annotations

import argparse
import collections
import queue
import re
import shutil
import signal
import statistics
import subprocess
import sys
import threading
import time

SAMPLE = re.compile(r"sample update \(mode \d+\): lux=([\d.]+) CCT=([\d.]+)")
NEUTRAL_K = 6500.0


def syslog_reader(events: queue.Queue) -> None:
    """Feed (lux, cct) samples; restart the syslog stream if it drops."""
    while True:
        proc = subprocess.Popen(
            ["pymobiledevice3", "syslog", "live", "-pn", "backboardd", "-m", "sample update"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            bufsize=1,
        )
        assert proc.stdout is not None
        for line in proc.stdout:
            if m := SAMPLE.search(line):
                events.put((float(m.group(1)), float(m.group(2))))
        proc.wait()
        events.put(None)
        time.sleep(2.0)


class Sink:
    def __init__(self, astreactl: str, dry_run: bool) -> None:
        self.astreactl = astreactl
        self.dry_run = dry_run
        self.last: int | None = None

    def set(self, kelvin: float) -> None:
        value = int(round(kelvin))
        if value == self.last:
            return
        self.last = value
        if self.dry_run:
            print(f"set kelvin={value}", flush=True)
            return
        subprocess.run(
            [self.astreactl, "whitepoint", "set", f"kelvin={value}"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )

    def reset(self) -> None:
        self.last = None
        if not self.dry_run:
            subprocess.run([self.astreactl, "whitepoint", "reset"], stdout=subprocess.DEVNULL, check=False)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--astreactl", default=shutil.which("astreactl") or "astreactl")
    parser.add_argument("--strength", type=float, default=0.5, help="0 = off, 1 = match ambient")
    parser.add_argument("--min", dest="min_k", type=float, default=4500.0)
    parser.add_argument("--max", dest="max_k", type=float, default=7500.0)
    parser.add_argument("--ramp", type=float, default=5.0, help="seconds per transition")
    parser.add_argument("--rate", type=float, default=20.0, help="ramp update rate (Hz)")
    parser.add_argument("--threshold", type=float, default=75.0, help="minimum target change (K)")
    parser.add_argument("--dry-run", action="store_true", help="print instead of applying")
    args = parser.parse_args()

    sink = Sink(args.astreactl, args.dry_run)
    events: queue.Queue = queue.Queue()
    threading.Thread(target=syslog_reader, args=(events,), daemon=True).start()
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))

    window: collections.deque[float] = collections.deque(maxlen=8)  # ~2 s of samples
    current = NEUTRAL_K
    target = NEUTRAL_K
    ramp: tuple[float, float, float] | None = None  # (start K, target K, start time)
    period = 1.0 / args.rate
    print("truetone-sync: waiting for iPhone ambient samples (screen must be on)…", flush=True)
    try:
        while True:
            try:
                event = events.get(timeout=period if ramp else None)
            except queue.Empty:
                event = None
            now = time.monotonic()
            if event is not None:
                _lux, cct = event
                window.append(cct)
                ambient = statistics.median(window)
                wanted = NEUTRAL_K + args.strength * (ambient - NEUTRAL_K)
                wanted = min(args.max_k, max(args.min_k, wanted))
                if abs(wanted - target) >= args.threshold:
                    target = wanted
                    ramp = (current, target, now)
                    print(f"ambient {ambient:.0f} K → display {target:.0f} K", flush=True)
            if ramp is not None:
                start, goal, began = ramp
                progress = 1.0 if args.ramp <= 0 else min(1.0, (now - began) / args.ramp)
                current = start + (goal - start) * progress
                sink.set(current)
                if progress >= 1.0:
                    ramp = None
    except KeyboardInterrupt:
        pass
    finally:
        sink.reset()
        print("truetone-sync: white point reset", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
