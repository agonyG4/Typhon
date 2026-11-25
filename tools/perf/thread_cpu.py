#!/usr/bin/env python3
"""Per-thread CPU share of the given processes over a time window.

usage: thread_cpu.py SECONDS PID [PID ...]

Prints the busiest threads (percent of one core), per-process totals, and the
median CPU frequency seen during the window. Reads only /proc and sysfs, so it
works for any compositor without perf permissions.
"""
import glob
import os
import statistics
import sys
import time


def snapshot(pids):
    ticks = {}
    for pid in pids:
        for task in glob.glob(f"/proc/{pid}/task/*"):
            try:
                stat = open(f"{task}/stat").read()
            except OSError:
                continue
            name = stat[stat.index("(") + 1 : stat.rindex(")")]
            fields = stat[stat.rindex(")") + 2 :].split()
            ticks[(pid, int(task.rsplit("/", 1)[1]), name)] = int(fields[11]) + int(fields[12])
    return ticks


def frequencies():
    values = []
    for path in glob.glob("/sys/devices/system/cpu/cpu*/cpufreq/scaling_cur_freq"):
        try:
            values.append(int(open(path).read()))
        except OSError:
            pass
    return values


def main():
    duration = float(sys.argv[1])
    pids = [int(pid) for pid in sys.argv[2:]]
    before = snapshot(pids)
    start = time.monotonic()
    samples = []
    while time.monotonic() - start < duration:
        samples.append(frequencies())
        time.sleep(0.2)
    after = snapshot(pids)
    elapsed = time.monotonic() - start
    hz = os.sysconf("SC_CLK_TCK")
    rows = []
    totals = {}
    for key, value in after.items():
        share = (value - before.get(key, 0)) / hz / elapsed * 100
        rows.append((share, key))
        totals[key[0]] = totals.get(key[0], 0.0) + share
    for share, (pid, _tid, name) in sorted(rows, reverse=True)[:16]:
        print(f"{pid:>7} {name:<22} {share:5.1f}%")
    for pid, share in totals.items():
        try:
            comm = open(f"/proc/{pid}/comm").read().strip()
        except OSError:
            comm = "?"
        print(f"total {pid} {comm}: {share:.1f}%")
    flat = [value for sample in samples for value in sample]
    if flat:
        print(f"cpu MHz median {statistics.median(flat) / 1000:.0f}")


if __name__ == "__main__":
    main()
