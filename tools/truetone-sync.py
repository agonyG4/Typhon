#!/usr/bin/env python3
"""Mirror an iPhone's True Tone onto the Typhon display white point.

iOS CoreBrightness ("Harmony") logs each True Tone ramp as
`[WP update: Harmony]: (x0;y0) -> (x1;y1) t: seconds`. This replays those
ramps locally at RATE_HZ through `astreactl whitepoint set x= y=`, which the
compositor turns into a CRTC color transformation matrix.

Usage: truetone-sync.py [--astreactl PATH] [--rate HZ] [--dry-run]
Needs `pymobiledevice3` able to read the device syslog (USB or tunnel).
On exit the white point is reset to neutral.
"""

from __future__ import annotations

import argparse
import queue
import re
import shutil
import signal
import subprocess
import sys
import threading
import time

NUM = r"(-?[\d.]+)"
RAMP = re.compile(rf"\[WP update: Harmony\]: \({NUM};{NUM}\) -> \({NUM};{NUM}\) t: {NUM}")
TT_STATE = re.compile(r"\[Color Mitigation\] .*?ttActive=(\d)")
D65 = (0.3127, 0.3290)


def mccamy(x: float, y: float) -> float:
    n = (x - 0.3320) / (0.1858 - y)
    return 449 * n**3 + 3525 * n**2 + 6823.3 * n + 5520.33


def syslog_reader(events: queue.Queue) -> None:
    """Feed parsed True Tone events; restart the syslog stream if it drops."""
    while True:
        proc = subprocess.Popen(
            ["pymobiledevice3", "syslog", "live", "-m", "CoreBrightness"],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            bufsize=1,
        )
        assert proc.stdout is not None
        for line in proc.stdout:
            if m := RAMP.search(line):
                x0, y0, x1, y1, seconds = map(float, m.groups())
                events.put(("ramp", (x0, y0), (x1, y1), seconds))
            elif m := TT_STATE.search(line):
                events.put(("active", m.group(1) == "1"))
        proc.wait()
        events.put(("disconnected",))
        time.sleep(2.0)


class Sink:
    def __init__(self, astreactl: str, dry_run: bool) -> None:
        self.astreactl = astreactl
        self.dry_run = dry_run
        self.last: tuple[float, float] | None = None

    def set(self, xy: tuple[float, float]) -> None:
        rounded = (round(xy[0], 5), round(xy[1], 5))
        if rounded == self.last:
            return
        self.last = rounded
        if self.dry_run:
            print(f"set x={rounded[0]} y={rounded[1]} (~{mccamy(*rounded):.0f} K)", flush=True)
            return
        subprocess.run(
            [self.astreactl, "whitepoint", "set", f"x={rounded[0]}", f"y={rounded[1]}"],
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
    parser.add_argument("--rate", type=float, default=20.0, help="ramp update rate (Hz)")
    parser.add_argument("--dry-run", action="store_true", help="print instead of applying")
    args = parser.parse_args()

    sink = Sink(args.astreactl, args.dry_run)
    events: queue.Queue = queue.Queue()
    threading.Thread(target=syslog_reader, args=(events,), daemon=True).start()
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))

    current = D65
    ramp: tuple[tuple[float, float], tuple[float, float], float, float] | None = None
    active = True
    period = 1.0 / args.rate
    print("truetone-sync: waiting for iPhone True Tone updates…", flush=True)
    try:
        while True:
            try:
                event = events.get(timeout=period if ramp else None)
            except queue.Empty:
                event = None
            now = time.monotonic()
            if event is not None:
                kind = event[0]
                if kind == "ramp":
                    _, start, target, seconds = event
                    # Start from what we show now so interrupted ramps stay smooth.
                    ramp = (current, target, now, max(seconds, 0.0))
                    print(f"ramp → {mccamy(*target):.0f} K in {seconds:.1f}s", flush=True)
                elif kind == "active" and event[1] != active:
                    active = event[1]
                    print(f"True Tone {'on' if active else 'off'}", flush=True)
                    if not active:
                        ramp = (current, D65, now, 1.0)
                elif kind == "disconnected":
                    print("syslog stream ended; retrying…", flush=True)
            if ramp is not None:
                start, target, began, seconds = ramp
                progress = 1.0 if seconds <= 0 else min(1.0, (now - began) / seconds)
                current = (
                    start[0] + (target[0] - start[0]) * progress,
                    start[1] + (target[1] - start[1]) * progress,
                )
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
