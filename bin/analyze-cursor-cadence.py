#!/usr/bin/env python3
"""Analyze cursor KMS observations, not optical latency."""
import argparse
import bisect
import collections
import json
import math
from pathlib import Path


def records(path):
    with Path(path).open() as stream:
        for line in stream:
            if line.strip():
                yield json.loads(line)


def summary_ns(values):
    values = sorted(values)
    if not values:
        return {"count": 0}
    return {"count": len(values), **{
        name: round(values[max(0, math.ceil(len(values) * p) - 1)] / 1e6, 3)
        for name, p in (("p50_ms", .5), ("p95_ms", .95), ("p99_ms", .99), ("max_ms", 1))
    }}


MIN_STABLE_OBSERVATIONS = 1000


def cadence_warnings(stats):
    """Say why an output's report cannot support a cadence conclusion.

    Zero gaps and empty percentiles look the same whether the cursor was
    idle, hidden by a focused game or pointer lock, or never moved, so name
    the cause instead of leaving the reader to infer it.
    """
    submissions = stats["submissions"]
    gaps = len(stats["motion_gaps"])
    warnings = []
    if submissions and stats["hidden"] == submissions:
        warnings.append(
            "The hardware cursor was hidden for every submission, so this trace has no "
            "desktop cursor motion. A focused game or pointer lock hides it; record again "
            "with a visible cursor over a non-game window.")
    elif submissions > stats["hidden"] and gaps == 0:
        warnings.append(
            "The cursor was visible but no consecutive motion presentations were observed. "
            "Move the pointer continuously while recording.")
    elif 0 < gaps < MIN_STABLE_OBSERVATIONS:
        warnings.append(
            f"Only {gaps} motion observations; percentiles below "
            f"{MIN_STABLE_OBSERVATIONS} are not stable tail estimates.")
    return warnings


def analyze_presentation(rows, refresh_hz, motion_times=()):
    # A restart/trace restart is a different observation domain.
    streams = collections.defaultdict(list)
    for row in rows:
        streams[(row.get("process_id"), row.get("source_id"))].append(row)
    result = []
    refresh_ns = 1e9 / refresh_hz
    motion_times = sorted(motion_times)
    for (pid, source), events in streams.items():
        events.sort(key=lambda r: r.get("sequence", r.get("from_sequence", 0)))
        # Retention loss can hide updates; never bridge it when measuring gaps.
        segments = [[]]
        for event in events:
            if event.get("record") == "loss":
                segments.append([])
            else:
                segments[-1].append(event)
        output = collections.defaultdict(lambda: {
            "submissions": 0, "missing_pageflip": 0, "invalid_timing": 0,
            "late_latched": 0, "repeated_motion": 0, "hidden": 0,
            "queue_wait": [], "submit_duration": [], "submit_to_flip": [],
            "motion_gaps": [], "active_motion_gaps": [],
        })
        for segment in segments:
            flips = {r["transaction_id"]: r["timestamp_ns"] for r in segment
                     if r.get("event") == "pageflip_presented"}
            visible = collections.defaultdict(list)
            for row in segment:
                if row.get("event") != "cursor_epoch_submitted":
                    continue
                stats = output[row["output_id"]]
                stats["submissions"] += 1
                stats["late_latched"] += row["planned_epoch"] != row["submitted_epoch"]
                flip = flips.get(row["carrier_transaction_id"])
                if flip is None:
                    stats["missing_pageflip"] += 1
                    # Unknown completion breaks cadence continuity.
                    visible[row["output_id"]].append((row["timestamp_ns"], None))
                    continue
                queued, started, returned = (row[k] for k in
                    ("queued_at_ns", "submit_started_ns", "timestamp_ns"))
                if not queued <= started <= returned <= flip:
                    stats["invalid_timing"] += 1
                    visible[row["output_id"]].append((flip, None))
                    continue
                stats["queue_wait"].append(started - queued)
                stats["submit_duration"].append(returned - started)
                stats["submit_to_flip"].append(flip - returned)
                if not row.get("hardware_visible", False):
                    stats["hidden"] += 1
                    visible[row["output_id"]].append((flip, None))
                else:
                    visible[row["output_id"]].append((flip, row["motion_revision"]))
            for output_id, observations in visible.items():
                stats = output[output_id]
                previous = None
                for flip, revision in sorted(observations, key=lambda x: x[0]):
                    if revision is None:
                        previous = None
                        continue
                    if previous is not None:
                        earlier, old_revision = previous
                        if revision == old_revision:
                            stats["repeated_motion"] += 1
                            continue
                        if revision < old_revision or flip <= earlier:
                            previous = (flip, revision)
                            continue
                        gap = flip - earlier
                        stats["motion_gaps"].append(gap)
                        if motion_times:
                            start = bisect.bisect_left(motion_times, earlier)
                            end = bisect.bisect_left(motion_times, flip)
                            samples = motion_times[start:end]
                            # Require temporal coverage as well as density for the
                            # nominal 1 kHz input workload. Catch-up bursts after a
                            # descheduled producer must not qualify as active motion.
                            if (len(samples) >= max(4, math.ceil(gap / 1e6 * .55))
                                    and samples[0] - earlier <= 4_000_000
                                    and flip - samples[-1] <= 4_000_000
                                    and all(b - a <= 4_000_000 for a, b in zip(samples, samples[1:]))):
                                stats["active_motion_gaps"].append(gap)
                    previous = (flip, revision)
        for output_id, stats in output.items():
            report = {k: summary_ns(v) if isinstance(v, list) else v for k, v in stats.items()}
            report["motion_gaps_over_two_refreshes"] = sum(
                gap >= 1.95 * refresh_ns for gap in stats["motion_gaps"])
            report["active_motion_gaps_over_two_refreshes"] = (
                sum(gap >= 1.95 * refresh_ns for gap in stats["active_motion_gaps"])
                if motion_times else None)
            report["warnings"] = cadence_warnings(stats)
            result.append({"process_id": pid, "source_id": source, "output_id": output_id,
                           "retention_loss_records": len(segments) - 1, **report})
    return result


def analyze_input(rows):
    samples = [r for r in rows if r.get("type") == "sample"]
    fields = ("input_batch_to_dispatch_complete_ns", "dispatch_duration_ns",
              "hit_test_cpu_ns", "effect_scene_resolution_ns",
              "dispatch_complete_to_arbitration_ns")
    return {"samples": len(samples), "timing": {
        k: summary_ns([s[k] for s in samples if isinstance(s.get(k), int) and s[k] >= 0])
        for k in fields}, "slow_dispatch_samples": [
            {k: s.get(k) for k in ("sample_id", "raw_motion_events",
                "coalesced_motion_events", "hit_test_full_scene_scans", *fields)}
            for s in sorted(samples, key=lambda s: s.get("dispatch_duration_ns") or 0,
                            reverse=True)[:10]
        ]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("presentation", type=Path)
    parser.add_argument("--refresh-hz", type=float, required=True)
    parser.add_argument("--cursor-trace", type=Path)
    parser.add_argument("--motion", type=Path, help="same-capture CLOCK_MONOTONIC JSON array of [ns, dx, dy]")
    args = parser.parse_args()
    if not math.isfinite(args.refresh_hz) or args.refresh_hz <= 0:
        parser.error("refresh rate must be positive and finite")
    motion = []
    if args.motion:
        motion = [r[0] for r in json.loads(args.motion.read_text()) if r[1] or r[2]]
    result = analyze_presentation(records(args.presentation), args.refresh_hz, motion)
    report = {"presentation": result, "observation_kind": "KMS pageflip, not optical latency"}
    if not result:
        report["warning"] = "No actual cursor submission records; legacy traces cannot establish cursor cadence."
    if args.cursor_trace:
        report["input"] = analyze_input(records(args.cursor_trace))
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
