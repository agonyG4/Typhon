import importlib.util
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "qualify", Path(__file__).resolve().parents[2] / "tools/perf/qualify-hot-policy.py")
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)


class FakeControl:
    def __init__(self):
        self.state = {m: dict(version=1, module=m, generation=0,
                              source=None, rollbackAvailable=False) for m in mod.MODULES}
        self.trace = None
        self.fail = False

    def get(self, m):
        return dict(self.state[m])

    def apply(self, m, source, generation):
        if self.state[m]["generation"] != generation:
            raise RuntimeError("stale")
        if self.state[m]["source"] != source:
            self.state[m].update(source=source, generation=generation + 1, rollbackAvailable=True)
        return self.get(m)

    def call(self, *args):
        if args[:3] == ("presentation", "trace", "start"):
            self.trace = Path(args[3])
            self.trace.write_text(json.dumps(dict(event="frame_timing", actual_sequence=1,
                target_sequence=1, timestamp_ns=6_000_000, composite_started_ns=0)) + "\n")
        elif args == ("presentation", "trace", "stop"):
            self.trace = None
        return {}


class RunnerTests(unittest.TestCase):
    def args(self, root):
        return SimpleNamespace(module="cursor", source="budget us:200 add",
            output=Path(root)/"run", workload="mock", refresh_hz=165, motion=False,
            seconds=1, trials=3, instance="test")

    def test_matched_capture_and_restore(self):
        ctl = FakeControl()
        ctl.apply("cursor", "budget", 0)
        with tempfile.TemporaryDirectory() as root, patch.object(mod.time, "sleep"):
            args = self.args(root)
            result = mod.run(args, ctl)
            self.assertEqual([r["label"] for r in result], list("ABB AAB".replace(" ", "")))
            self.assertEqual(ctl.get("cursor")["source"], "budget")
            self.assertTrue(all(r["valid_frame_capture"] for r in result))
            self.assertTrue((args.output/"restored.json").exists())

    def test_failure_stops_trace_and_restores(self):
        ctl = FakeControl()
        with tempfile.TemporaryDirectory() as root, patch.object(mod.time, "sleep"), patch.object(
                mod, "collect_motion", side_effect=RuntimeError("capture failed")):
            with self.assertRaisesRegex(RuntimeError, "capture failed"):
                mod.run(self.args(root), ctl)
            self.assertIsNone(ctl.trace)
            self.assertIsNone(ctl.get("cursor")["source"])

    def test_concurrent_change_not_overwritten(self):
        ctl = FakeControl()
        def change(*args):
            ctl.apply("cursor", "budget us:900 add", ctl.get("cursor")["generation"])
            return []
        with tempfile.TemporaryDirectory() as root, patch.object(mod.time, "sleep"), patch.object(
                mod, "collect_motion", side_effect=change):
            with self.assertRaises(RuntimeError):
                mod.run(self.args(root), ctl)
            self.assertEqual(ctl.get("cursor")["source"], "budget us:900 add")


if __name__ == "__main__":
    unittest.main()
