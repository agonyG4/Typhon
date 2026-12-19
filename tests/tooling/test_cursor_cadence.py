import importlib.util
import pathlib
import unittest

path = pathlib.Path(__file__).resolve().parents[2] / "bin" / "analyze-cursor-cadence.py"
spec = importlib.util.spec_from_file_location("cursor_cadence", path)
mod = importlib.util.module_from_spec(spec)
spec.loader.exec_module(mod)


def submission(seq, carrier, revision, timestamp, visible=True, source=1):
    return {"record": "event", "event": "cursor_epoch_submitted", "process_id": 1,
            "source_id": source, "sequence": seq, "output_id": 1, "transaction_id": carrier + 100,
            "carrier_transaction_id": carrier, "planned_epoch": revision - 1,
            "submitted_epoch": revision, "motion_revision": revision,
            "hardware_visible": visible, "queued_at_ns": timestamp - 2,
            "submit_started_ns": timestamp - 1, "timestamp_ns": timestamp}


def flip(seq, carrier, timestamp, source=1):
    return {"record": "event", "event": "pageflip_presented", "process_id": 1,
            "source_id": source, "sequence": seq, "transaction_id": carrier, "timestamp_ns": timestamp}


class CursorCadenceTests(unittest.TestCase):
    def test_actual_epoch_and_carrier_join(self):
        rows = [submission(1, 1, 10, 5_000_000), flip(2, 1, 6_000_000),
                submission(3, 2, 11, 17_000_000), flip(4, 2, 18_000_000)]
        stats = mod.analyze_presentation(rows, 165, range(6_000_000, 18_000_000, 1_000_000))[0]
        self.assertEqual(stats["late_latched"], 2)
        self.assertEqual(stats["motion_gaps"]["max_ms"], 12)
        self.assertEqual(stats["active_motion_gaps_over_two_refreshes"], 1)
        self.assertEqual(stats["missing_pageflip"], 0)

    def test_catchup_burst_does_not_qualify_as_continuous_motion(self):
        rows = [submission(1, 1, 10, 5_000_000), flip(2, 1, 6_000_000),
                submission(3, 2, 11, 199_000_000), flip(4, 2, 200_000_000)]
        burst = range(188_000_000, 190_000_000, 10_000)
        stats = mod.analyze_presentation(rows, 165, burst)[0]
        self.assertEqual(stats["motion_gaps"]["max_ms"], 194)
        self.assertEqual(stats["active_motion_gaps"]["count"], 0)
        continuous = range(6_000_000, 200_000_000, 1_000_000)
        stats = mod.analyze_presentation(rows, 165, continuous)[0]
        self.assertEqual(stats["active_motion_gaps"]["max_ms"], 194)

    def test_hidden_missing_loss_and_restart_break_cadence(self):
        rows = [submission(1, 1, 10, 1_000_000), flip(2, 1, 2_000_000),
                submission(3, 2, 11, 3_000_000, False), flip(4, 2, 4_000_000),
                submission(5, 3, 12, 5_000_000), flip(6, 3, 6_000_000),
                submission(7, 4, 13, 7_000_000),
                submission(8, 5, 14, 8_000_000), flip(9, 5, 9_000_000),
                {"record": "loss", "process_id": 1, "source_id": 1, "from_sequence": 10},
                submission(11, 6, 15, 20_000_000), flip(12, 6, 21_000_000),
                submission(1, 7, 1, 30_000_000, source=2), flip(2, 7, 31_000_000, source=2)]
        stats = mod.analyze_presentation(rows, 165)
        self.assertEqual(len(stats), 2)
        self.assertEqual(stats[0]["motion_gaps"]["count"], 0)
        self.assertEqual(stats[0]["missing_pageflip"], 1)
        self.assertEqual(stats[0]["hidden"], 1)
        self.assertEqual(stats[0]["retention_loss_records"], 1)

    def test_unusable_traces_say_why(self):
        # A game that hides the cursor looks identical to an idle desktop in the
        # raw percentiles; the report must name the cause.
        hidden = []
        for i in range(1, 6):
            hidden += [submission(2 * i - 1, i, 10 + i, i * 10_000_000, False),
                       flip(2 * i, i, i * 10_000_000 + 1_000_000)]
        warnings = mod.analyze_presentation(hidden, 165)[0]["warnings"]
        self.assertEqual(len(warnings), 1)
        self.assertIn("hidden for every submission", warnings[0])

        # Visible, but the same motion revision every time: nothing moved.
        still = []
        for i in range(1, 6):
            still += [submission(2 * i - 1, i, 10, i * 10_000_000),
                      flip(2 * i, i, i * 10_000_000 + 1_000_000)]
        warnings = mod.analyze_presentation(still, 165)[0]["warnings"]
        self.assertEqual(len(warnings), 1)
        self.assertIn("no consecutive motion", warnings[0])

        # Real motion, but far below the 1,000 observations needed for a tail.
        moving = []
        for i in range(1, 6):
            moving += [submission(2 * i - 1, i, 10 + i, i * 10_000_000),
                       flip(2 * i, i, i * 10_000_000 + 1_000_000)]
        warnings = mod.analyze_presentation(moving, 165)[0]["warnings"]
        self.assertEqual(len(warnings), 1)
        self.assertIn("Only 4 motion observations", warnings[0])

        # Enough observations and visible motion: nothing to warn about.
        many = []
        for i in range(1, 1102):
            many += [submission(2 * i - 1, i, 10 + i, i * 10_000_000),
                     flip(2 * i, i, i * 10_000_000 + 1_000_000)]
        self.assertEqual(mod.analyze_presentation(many, 165)[0]["warnings"], [])

    def test_legacy_trace_and_missing_input_fields(self):
        self.assertEqual(mod.analyze_presentation([flip(1, 1, 10)], 165), [])
        stats = mod.analyze_input([{"type": "sample", "sample_id": 1, "dispatch_duration_ns": 8_000_000}])
        self.assertEqual(stats["timing"]["dispatch_duration_ns"]["max_ms"], 8)
        self.assertEqual(stats["timing"]["hit_test_cpu_ns"]["count"], 0)


if __name__ == "__main__":
    unittest.main()
