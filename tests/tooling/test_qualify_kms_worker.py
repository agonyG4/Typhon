import pathlib
import subprocess
import tempfile
import unittest


SCRIPT = pathlib.Path(__file__).resolve().parents[2] / "bin" / "qualify-kms-worker"
BASE = {
    "kms_commit_transport": "worker",
    "worker_process_id": "1000",
    "worker_instance_born_ns": "1800000000000000000",
    "worker_instance_serial": "1",
    "worker_output_id": "1",
    "worker_output_epoch": "1",
    "worker_crtc_id": "42",
    "worker_primary_pageflip_acks": "90",
    "worker_cursor_pageflip_acks": "9",
    "worker_overlay_pageflip_acks": "1",
    "worker_eventfd_notification_failures": "0",
    "worker_scheduler_cancel_mismatches": "0",
    "worker_duplicate_pageflip_acks": "0",
    "perf_records_suppressed": "0",
    "worker_jobs_enqueued": "100",
    "worker_jobs_submitted": "100",
    "worker_queue_full": "0",
    "worker_busy_deferrals": "1",
    "worker_busy_exhausted": "0",
    "worker_result_mismatches": "0",
    "worker_pageflip_timeouts": "0",
    "worker_fatal_events": "0",
    "worker_active": "false",
    "worker_queue_depth": "0",
    "worker_inflight": "false",
    "worker_runtime_queue_depth": "0",
    "worker_runtime_queue_depth_max": "1",
    "worker_kernel_inflight": "0",
    "worker_shutdown_inflight_abandons": "0",
}


class QualificationTests(unittest.TestCase):
    @staticmethod
    def record(fields):
        return "perf native.scheduler " + " ".join(f"{key}={value}" for key, value in fields.items()) + chr(10)

    def qualify(self, fields, prefix=""):
        with tempfile.NamedTemporaryFile(mode="w") as log:
            log.write(prefix + self.record(fields))
            log.flush()
            return subprocess.run(["bash", str(SCRIPT), log.name], capture_output=True, text=True)

    def test_clean_completed_traffic(self):
        self.assertEqual(self.qualify(BASE).returncode, 0)

    def test_empty_or_incomplete_logs_fail(self):
        self.assertNotEqual(self.qualify({}).returncode, 0)
        for key in BASE:
            with self.subTest(key=key):
                self.assertNotEqual(self.qualify({k: v for k, v in BASE.items() if k != key}).returncode, 0)

    def test_unsettled_or_failed_work_does_not_pass(self):
        for key, value in [
            ("worker_active", "true"), ("worker_inflight", "true"),
            ("worker_kernel_inflight", "1"), ("worker_busy_exhausted", "1"),
            ("worker_shutdown_inflight_abandons", "1"), ("worker_runtime_queue_depth_max", "2"),
            ("worker_jobs_submitted", "0"), ("worker_pageflip_timeouts", "1"),
        ]:
            with self.subTest(key=key):
                self.assertNotEqual(self.qualify({**BASE, key: value}).returncode, 0)

    def test_exact_key_and_final_values(self):
        self.assertEqual(self.qualify(BASE, "worker_jobs_submitted=0" + chr(10)).returncode, 0)
        fields = {k: v for k, v in BASE.items() if k != "worker_inflight"}
        self.assertNotEqual(self.qualify(fields, "not_worker_inflight=false " + chr(10)).returncode, 0)


    def test_partial_record_cannot_borrow_earlier_fields(self):
        incomplete = {k: v for k, v in BASE.items() if k != "worker_inflight"}
        self.assertNotEqual(self.qualify(incomplete, self.record(BASE)).returncode, 0)

    def test_historical_failure_and_counter_reset_cannot_be_hidden(self):
        for key, value in [
            ("worker_result_mismatches", "1"),
            ("worker_runtime_queue_depth_max", "2"),
            ("worker_jobs_enqueued", "101"),
            ("worker_primary_pageflip_acks", "91"),
        ]:
            with self.subTest(key=key):
                self.assertNotEqual(self.qualify(BASE, self.record({**BASE, key: value})).returncode, 0)

    def test_ack_accounting_and_suppressed_records(self):
        for key, value in [
            ("worker_primary_pageflip_acks", "89"),
            ("worker_overlay_pageflip_acks", "2"),
            ("worker_jobs_enqueued", "99"),
            ("perf_records_suppressed", "1"),
            ("worker_eventfd_notification_failures", "1"),
            ("worker_duplicate_pageflip_acks", "1"),
        ]:
            with self.subTest(key=key):
                self.assertNotEqual(self.qualify({**BASE, key: value}).returncode, 0)

    def test_active_intermediate_snapshot_can_settle(self):
        active = {**BASE, "worker_jobs_submitted": "99",
                  "worker_primary_pageflip_acks": "89", "worker_active": "true",
                  "worker_inflight": "true", "worker_kernel_inflight": "1"}
        self.assertEqual(self.qualify(BASE, self.record(active)).returncode, 0)

    def test_duplicate_or_malformed_record_fails(self):
        duplicate = self.record(BASE).rstrip() + " worker_inflight=false" + chr(10)
        self.assertNotEqual(self.qualify(BASE, duplicate).returncode, 0)
        self.assertNotEqual(self.qualify(BASE, 'perf native.scheduler decision="unterminated' + chr(10)).returncode, 0)

    def test_independent_instances_and_output_generations(self):
        second = {**BASE, "worker_instance_serial": "2", "worker_output_id": "2", "worker_crtc_id": "43",
                  "worker_jobs_enqueued": "10", "worker_jobs_submitted": "10",
                  "worker_primary_pageflip_acks": "10", "worker_cursor_pageflip_acks": "0",
                  "worker_overlay_pageflip_acks": "0"}
        result = self.qualify(second, self.record(BASE))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("2 instances", result.stdout)
        self.assertNotEqual(self.qualify(second, self.record({**BASE, "worker_inflight": "true"})).returncode, 0)
        self.assertNotEqual(self.qualify(BASE, self.record({**BASE, "worker_output_epoch": "2"})).returncode, 0)
        self.assertEqual(self.qualify({**BASE, "worker_output_epoch": "2"}, self.record(BASE)).returncode, 0)

    def test_same_instance_cannot_move_output(self):
        for key in ("worker_output_id", "worker_crtc_id"):
            self.assertNotEqual(self.qualify({**BASE, key: "99"}, self.record(BASE)).returncode, 0)

    def test_unrelated_log_fields_do_not_qualify(self):
        bare = " ".join(f"{key}={value}" for key, value in BASE.items())
        with tempfile.NamedTemporaryFile(mode="w") as log:
            log.write(bare + chr(10))
            log.flush()
            result = subprocess.run(["bash", str(SCRIPT), log.name], capture_output=True)
            self.assertNotEqual(result.returncode, 0)

if __name__ == "__main__":
    unittest.main()
