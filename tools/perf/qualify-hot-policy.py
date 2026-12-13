#!/usr/bin/env python3
"""Matched, generation-checked live policy A/B; no session restart or flag changes.

Requires an already deployed module-capable compositor and a stable workload
started by the operator. Does not own or terminate that workload.
"""
import argparse
import collections
from contextlib import nullcontext
import importlib.util
import json
import math
import os
from pathlib import Path
import subprocess
import time

REPO = Path(__file__).resolve().parents[2]
MODULES = ("cursor", "scheduler", "pacing", "graph")
SPEC = importlib.util.spec_from_file_location(
    "cursor_cadence", REPO / "bin/analyze-cursor-cadence.py")
CADENCE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CADENCE)


class Control:
    def __init__(self, binary, instance):
        self.command = [str(binary), "--instance", instance, "--json"]

    def call(self, *args):
        return json.loads(subprocess.check_output(
            self.command + list(args), text=True, timeout=20))

    def get(self, module):
        s = self.call("presentation", "module", "get", module)
        if s.get("version") != 1 or s.get("module") != module or type(s.get("generation")) is not int:
            raise RuntimeError("module endpoint unsupported or invalid")
        return s

    def apply(self, module, source, generation):
        args = ["presentation", "module"]
        args += ["reset", module] if source is None else ["load", module, source]
        response = self.call(*args, str(generation))
        if response.get("version") != 1 or response.get("module") != module or type(response.get("generation")) is not int:
            raise RuntimeError("mutation response invalid; inspect live module before retry")
        return response


def order(trials):
    # Alternate AB and BA, without confusing a phase with a different flag.
    return [label for i in range(trials) for label in ("AB" if i % 2 == 0 else "BA")]


def motion_device(enabled):
    if not enabled:
        return nullcontext(None)
    from evdev import UInput, ecodes as E
    return UInput({E.EV_REL: [E.REL_X, E.REL_Y],
                   E.EV_KEY: [E.BTN_LEFT]}, name="Typhon policy qualification pointer")


def collect_motion(seconds, pointer):
    if pointer is None:
        time.sleep(seconds)
        return []
    from evdev import ecodes as E
    samples = []
    start = time.monotonic_ns()
    next_tick = start
    emitted = 0
    end = start + int(seconds * 1e9)
    while time.monotonic_ns() < end:
        phase = (emitted // 40) % 4
        dx, dy = ((1, 0), (0, 1), (-1, 0), (0, -1))[phase]
        pointer.write(E.EV_REL, E.REL_X, dx)
        pointer.write(E.EV_REL, E.REL_Y, dy)
        pointer.syn()
        now = time.monotonic_ns()
        samples.append([now, dx, dy])
        emitted += 1
        # Skip expired ticks rather than manufacturing a catch-up burst.
        next_tick = max(next_tick + 1_000_000, now + 1_000_000)
        time.sleep(max(0, next_tick - time.monotonic_ns()) / 1e9)
    return samples


def summarize(trace, motion, refresh):
    rows = list(CADENCE.records(trace))
    frames = [r for r in rows if r.get("event") == "frame_timing"]
    late = sum(r["actual_sequence"] > r["target_sequence"] for r in frames)
    losses = sum(r.get("record") == "loss" for r in rows)
    cursor = CADENCE.analyze_presentation(rows, refresh, [x[0] for x in motion])
    sufficient_cursor_samples = bool(motion) and len(cursor) == 1 and (
        cursor[0]["active_motion_gaps"]["count"] >= 1000
        and cursor[0]["invalid_timing"] == 0
        and cursor[0]["retention_loss_records"] == 0
    )
    return {
        "frames": len(frames), "late": late,
        "late_pct": 100 * late / len(frames) if frames else None,
        "render_to_present": CADENCE.summary_ns([
            r["timestamp_ns"] - r["composite_started_ns"] for r in frames
            if r.get("composite_started_ns") is not None and r["timestamp_ns"] >= r["composite_started_ns"]]),
        "deadline_outcomes": dict(collections.Counter(r.get("deadline_outcome") for r in frames)),
        "retention_loss": losses, "cursor": cursor,
        "valid_frame_capture": bool(frames) and not losses,
        "primary_p99_sample_count_sufficient": len(frames) >= 1000 and not losses,
        "cursor_p99_sample_count_sufficient": sufficient_cursor_samples and not losses,
    }


def save(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n")


def run(args, ctl):
    initial = {m: ctl.get(m) for m in MODULES}
    flags = ctl.call("presentation", "get")
    outputs = ctl.call("outputs")
    args.output.mkdir(parents=True, exist_ok=False)
    save(args.output / "initial.json", {"modules": initial, "flags": flags,
         "outputs": outputs, "workload": args.workload, "refresh_hz": args.refresh_hz,
         "synthetic_motion": args.motion, "seconds": args.seconds, "trials": args.trials,
         "instance": args.instance, "candidate": args.source})
    current = initial[args.module]
    owned = False
    report = []
    with motion_device(args.motion) as pointer:
        try:
            for i, label in enumerate(order(args.trials), 1):
                if ctl.get(args.module) != current:
                    raise RuntimeError("module modified by another client")
                for m in MODULES:
                    if m != args.module and ctl.get(m) != initial[m]:
                        raise RuntimeError(f"unmatched module change: {m}")
                current = ctl.apply(args.module, None if label == "A" else args.source, current["generation"])
                owned = True
                if ctl.get(args.module) != current:
                    raise RuntimeError("module changed before readback; refusing to continue")
                if label == "B" and current["source"] is None:
                    raise RuntimeError("candidate did not load")
                time.sleep(1)
                name = f"{i:02d}-{label}"
                trace = args.output / f"{name}.jsonl"
                before = ctl.call("performance")
                ctl.call("presentation", "trace", "start", str(trace))
                try:
                    motion = collect_motion(args.seconds, pointer)
                finally:
                    ctl.call("presentation", "trace", "stop")
                after = ctl.call("performance")
                save(args.output / f"{name}-motion.json", motion)
                save(args.output / f"{name}-performance.json", {"before": before, "after": after})
                result = summarize(trace, motion, args.refresh_hz)
                if ctl.get(args.module) != current:
                    raise RuntimeError("module changed during capture")
                for m in MODULES:
                    if m != args.module and ctl.get(m) != initial[m]:
                        raise RuntimeError(f"unmatched module change: {m}")
                end_flags = ctl.call("presentation", "get")
                # Adaptive bufferingMode is an outcome, not a controlled input.
                if {k:v for k,v in end_flags.items() if k != "bufferingMode"} != {k:v for k,v in flags.items() if k != "bufferingMode"}:
                    raise RuntimeError("presentation settings changed")
                if ctl.call("outputs") != outputs:
                    raise RuntimeError("output snapshot changed; capture not matched")
                report.append({"label": label, "policy": current, **result})
                save(args.output / "report.json", report)
                print(f"{name}: frames={result['frames']} late={result['late']} loss={result['retention_loss']}", flush=True)
        finally:
            if owned:
                # A concurrent writer wins. Never overwrite a different generation.
                restored = ctl.apply(args.module, initial[args.module]["source"], current["generation"])
                if ctl.get(args.module) != restored or restored["source"] != initial[args.module]["source"]:
                    raise RuntimeError("restoration not confirmed")
                save(args.output / "restored.json", restored)
    return report


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("module", choices=MODULES)
    p.add_argument("source")
    p.add_argument("--output", type=lambda s: Path(s).expanduser().absolute(), required=True)
    p.add_argument("--workload", required=True, help="description of controlled external workload")
    p.add_argument("--refresh-hz", type=float, required=True)
    p.add_argument("--seconds", type=float, default=12)
    p.add_argument("--trials", type=int, default=3)
    p.add_argument("--motion", action="store_true", help="inject relative mouse motion, no clicks")
    p.add_argument("--instance", default=os.getenv("TYPHON_INSTANCE", "oblivion-one-tty"))
    p.add_argument("--ctl", type=Path, default=REPO / "target/release/astreactl")
    a = p.parse_args()
    if not math.isfinite(a.seconds) or not 1 <= a.seconds <= 120 or not 1 <= a.trials <= 10:
        p.error("seconds must be 1..120, trials 1..10")
    if not math.isfinite(a.refresh_hz) or a.refresh_hz <= 0:
        p.error("refresh must be positive and finite")
    run(a, Control(a.ctl, a.instance))


if __name__ == "__main__":
    main()
