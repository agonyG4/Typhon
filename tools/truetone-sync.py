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

The monitor's response to a CTM white point is not a clean power law (NVIDIA
regamma + panel), so `--calibrate` uses the iPhone as a colorimeter: with a
full-screen white window and the phone's sensor against the screen, it sweeps
requested white points, records what the sensor measures, and saves the
table. Normal runs invert it so the display shows the CCT actually wanted.

Calibrations are stored per --profile, so one monitor can keep a table per
setting that changes its response (e.g. NVIDIA digital vibrance via
nvibrant, which software cannot read back): calibrate and run with the same
profile name.

Usage: truetone-sync.py [--profile NAME] [--strength 0.5] [--min 4500] [--max 7500]
       truetone-sync.py --calibrate [--profile NAME]
"""

from __future__ import annotations

import argparse
import collections
import json
import os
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
CALIBRATION_PATH = os.path.join(
    os.environ.get("XDG_CONFIG_HOME") or os.path.expanduser("~/.config"),
    "typhon",
    "truetone-calibration.json",
)
# Alternate far-apart targets: the iPhone's CoreBrightness only switches its
# ambient filter to fast mode on large changes, so a small step (6500 -> 6000)
# reads as a stale plateau and ends a settle-based step early (measured:
# 6000 K and 5500 K both read ~6500 K in a monotonic sweep).
CALIBRATION_STEPS = (6500, 3000, 6000, 3500, 5500, 4000, 5000, 4500, 6500)


def read_profiles() -> dict:
    """All stored calibrations; a legacy top-level table becomes `default`."""
    try:
        with open(CALIBRATION_PATH) as file:
            data = json.load(file)
    except (OSError, ValueError):
        return {}
    if not isinstance(data, dict):
        return {}
    profiles = dict(data.get("profiles") or {})
    if "points" in data and "default" not in profiles:
        profiles["default"] = {"points": data["points"]}
    return profiles


def mired(kelvin: float) -> float:
    return 1e6 / kelvin


# Sensor readings this close to the neutral reading are not trusted: a
# visible 6000 K step read 6488-6518 K in four sweeps, so near neutral the
# iPhone CCT under-reports small shifts and a raw table would overcorrect.
DEAD_ZONE_K = 100.0


def load_calibration(profile: str) -> list[tuple[float, float]] | None:
    """(measured, requested) pairs in mireds relative to neutral, sorted, monotone.

    Mireds space color shifts evenly, so interpolating there between neutral
    and the first trusted point gives a smooth curve across the dead zone.
    """
    try:
        points = [
            (float(p["measured"]), float(p["requested"]))
            for p in read_profiles()[profile]["points"]
        ]
    except (KeyError, ValueError, TypeError):
        return None
    neutral = [measured for measured, requested in points if requested == NEUTRAL_K]
    if not neutral:
        return None
    neutral_measured = statistics.mean(neutral)
    best: dict[float, list[float]] = {}
    for measured, requested in points:
        if requested != NEUTRAL_K and abs(measured - neutral_measured) < DEAD_ZONE_K:
            continue
        best.setdefault(requested, []).append(measured)
    # Offsets from neutral in mireds: (measured shift, requested shift).
    pairs = sorted(
        (mired(statistics.mean(values)) - mired(neutral_measured), mired(requested) - mired(NEUTRAL_K))
        for requested, values in best.items()
    )
    monotone: list[tuple[float, float]] = []
    for measured, requested in pairs:
        if not monotone or (measured > monotone[-1][0] and requested > monotone[-1][1]):
            monotone.append((measured, requested))
    return monotone if len(monotone) >= 2 else None


def request_for(wanted: float, table: list[tuple[float, float]] | None) -> float:
    """Requested white point that makes the display measure `wanted` K."""
    if not table:
        return wanted
    shift = mired(wanted) - mired(NEUTRAL_K)
    if shift <= table[0][0]:
        (m0, r0), (m1, r1) = table[0], table[1]
    elif shift >= table[-1][0]:
        (m0, r0), (m1, r1) = table[-2], table[-1]
    else:
        index = next(i for i in range(1, len(table)) if table[i][0] >= shift)
        (m0, r0), (m1, r1) = table[index - 1], table[index]
    requested_shift = r0 + (shift - m0) * (r1 - r0) / (m1 - m0)
    return 1e6 / (mired(NEUTRAL_K) + requested_shift)


def apply_warmth(kelvin: float, warmth: float) -> float:
    """Scale a white point's distance from neutral (in mireds) by `warmth`.

    The iPhone CCT only sees the blue-orange axis; with NVIDIA vibrance a
    warm white also gains purity, so a calibrated profile can look warmer
    than it measures. `warmth` < 1 pulls it back by eye.
    """
    return 1e6 / (mired(NEUTRAL_K) + (mired(kelvin) - mired(NEUTRAL_K)) * warmth)


def profile_warmth(profile: str) -> float:
    try:
        return float(read_profiles()[profile].get("warmth", 1.0))
    except (KeyError, ValueError, TypeError, AttributeError):
        return 1.0


def save_profile_warmth(profile: str, warmth: float) -> None:
    profiles = read_profiles()
    profiles.setdefault(profile, {})["warmth"] = warmth
    os.makedirs(os.path.dirname(CALIBRATION_PATH), exist_ok=True)
    with open(CALIBRATION_PATH, "w") as file:
        json.dump({"profiles": profiles}, file, indent=2)


def calibrate(
    sink: "Sink",
    events: queue.Queue,
    profile: str,
    min_settle: float = 0.75,
    timeout: float = 5.0,
    stable_samples: int = 4,
) -> int:
    """Sweep CALIBRATION_STEPS; each step ends once the sensor settles.

    The CTM lands within a frame and the sensor reports every ~255 ms, so a
    step waits `min_settle` for the old light to leave the sensor, then stops
    as soon as `stable_samples` consecutive readings agree (~2 s per step).
    """
    print(f"calibrate [{profile}]: full-screen white window, iPhone sensor against the screen.", flush=True)
    started = time.monotonic()
    points = []
    try:
        for requested in CALIBRATION_STEPS:
            apply = (lambda: sink.set(requested, force=True)) if requested != NEUTRAL_K else sink.reset
            apply()
            step_start = time.monotonic()
            resent = False
            readings: list[float] = []
            measured = None
            while time.monotonic() - step_start < timeout:
                elapsed = time.monotonic() - step_start
                if not resent and elapsed >= 0.3:
                    # A set that lands while a flip is in flight rides on the next
                    # frame; on a static screen there may be none, so resend once.
                    apply()
                    resent = True
                try:
                    event = events.get(timeout=0.05)
                except queue.Empty:
                    continue
                if event is None or time.monotonic() - step_start < min_settle:
                    continue
                readings.append(event[1])
                window = readings[-stable_samples:]
                if len(window) == stable_samples and max(window) - min(window) <= max(40.0, 0.01 * requested):
                    measured = statistics.median(window)
                    break
            if measured is None:
                if not readings:
                    print(f"  {requested} K: no samples (is the iPhone screen on?)", flush=True)
                    return 1
                measured = statistics.median(readings[-stable_samples:])
                print(f"  {requested} K: sensor did not settle; using the last readings", flush=True)
            points.append({"requested": requested, "measured": round(measured, 1)})
            print(
                f"  requested {requested} K → measured {measured:.0f} K "
                f"({time.monotonic() - step_start:.1f} s)",
                flush=True,
            )
    finally:
        sink.reset()
    profiles = read_profiles()
    previous = profiles.get(profile) or {}
    profiles[profile] = {"points": points}
    if "warmth" in previous:
        profiles[profile]["warmth"] = previous["warmth"]
    os.makedirs(os.path.dirname(CALIBRATION_PATH), exist_ok=True)
    with open(CALIBRATION_PATH, "w") as file:
        json.dump({"profiles": profiles}, file, indent=2)
    print(
        f"calibration [{profile}] saved to {CALIBRATION_PATH} in {time.monotonic() - started:.0f} s",
        flush=True,
    )
    return 0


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

    def set(self, kelvin: float, force: bool = False) -> None:
        value = int(round(kelvin))
        if value == self.last and not force:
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
    parser.add_argument("--ramp", type=float, default=1.5, help="seconds per transition")
    parser.add_argument("--rate", type=float, default=20.0, help="ramp update rate (Hz)")
    parser.add_argument("--threshold", type=float, default=75.0, help="minimum target change (K)")
    parser.add_argument(
        "--lux-floor",
        type=float,
        default=10.0,
        help="below this the monitor dominates what the phone sees: stay neutral",
    )
    parser.add_argument("--lux-full", type=float, default=50.0, help="full --strength from this lux up")
    parser.add_argument("--dry-run", action="store_true", help="print instead of applying")
    parser.add_argument("--calibrate", action="store_true", help="measure this monitor's response")
    parser.add_argument("--profile", default="default", help="calibration profile name")
    parser.add_argument(
        "--warmth",
        type=float,
        help="scale the shift from neutral (1 = calibrated, 0.7 = 30%% less warm); default: profile's",
    )
    parser.add_argument("--save-warmth", action="store_true", help="store --warmth in the profile")
    args = parser.parse_args()

    sink = Sink(args.astreactl, args.dry_run)
    events: queue.Queue = queue.Queue()
    threading.Thread(target=syslog_reader, args=(events,), daemon=True).start()
    # Closing the terminal sends SIGHUP; exit through the reset like Ctrl+C.
    for signum in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(signum, lambda *_: sys.exit(0))
    if args.calibrate:
        return calibrate(sink, events, args.profile)
    if args.save_warmth:
        if args.warmth is None:
            parser.error("--save-warmth needs --warmth")
        save_profile_warmth(args.profile, args.warmth)
        print(f"warmth {args.warmth} saved to profile '{args.profile}'", flush=True)
    warmth = args.warmth if args.warmth is not None else profile_warmth(args.profile)
    table = load_calibration(args.profile)
    if table:
        print(f"calibration: profile '{args.profile}' (warmth {warmth}) from {CALIBRATION_PATH}", flush=True)
    else:
        known = ", ".join(sorted(read_profiles())) or "none"
        print(f"calibration: no profile '{args.profile}' (have: {known}); run --calibrate", flush=True)

    window: collections.deque[float] = collections.deque(maxlen=4)  # ~1 s of samples
    lux_window: collections.deque[float] = collections.deque(maxlen=4)
    # Samples taken while our own transition shows on screen describe the
    # monitor, not the room (measured: toggling the display 6500 <-> 4500 K
    # moved the "ambient" reading by 750-1200 K at ~2 lux).
    ignore_until = 0.0
    current = NEUTRAL_K
    target = NEUTRAL_K
    ramp: tuple[float, float, float] | None = None  # (start K, target K, start time)
    resend_at: float | None = None
    period = 1.0 / args.rate
    print("truetone-sync: waiting for iPhone ambient samples (screen must be on)…", flush=True)
    try:
        while True:
            try:
                event = events.get(timeout=period if ramp or resend_at else None)
            except queue.Empty:
                event = None
            now = time.monotonic()
            if event is not None and ramp is None and now >= ignore_until:
                lux, cct = event
                window.append(cct)
                lux_window.append(lux)
                ambient = statistics.median(window)
                room_lux = statistics.median(lux_window)
                # In a dark room the phone mostly sees this monitor, so
                # adapting to it is a feedback loop: fade strength by lux.
                span = max(1e-6, args.lux_full - args.lux_floor)
                light = min(1.0, max(0.0, (room_lux - args.lux_floor) / span))
                strength = args.strength * light
                wanted = NEUTRAL_K + strength * (ambient - NEUTRAL_K)
                wanted = min(args.max_k, max(args.min_k, wanted)) if strength > 0 else NEUTRAL_K
                if abs(wanted - target) >= args.threshold:
                    target = wanted
                    ramp = (current, target, now)
                    window.clear()
                    print(
                        f"ambient {ambient:.0f} K @ {room_lux:.0f} lux (strength {strength:.2f})"
                        f" → display {target:.0f} K",
                        flush=True,
                    )
            if ramp is not None:
                start, goal, began = ramp
                progress = 1.0 if args.ramp <= 0 else min(1.0, (now - began) / args.ramp)
                current = start + (goal - start) * progress
                sink.set(request_for(apply_warmth(current, warmth), table))
                if progress >= 1.0:
                    ramp = None
                    resend_at = now + 0.3
                    ignore_until = now + 0.5
            elif resend_at is not None and now >= resend_at:
                # The last set may have landed during an in-flight flip on a
                # screen that then went static; resend so it reaches KMS.
                sink.set(request_for(apply_warmth(current, warmth), table), force=True)
                resend_at = None
    except KeyboardInterrupt:
        pass
    finally:
        sink.reset()
        print("truetone-sync: white point reset", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
