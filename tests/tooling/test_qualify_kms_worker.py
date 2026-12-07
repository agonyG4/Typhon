import pathlib
import subprocess
import tempfile
import unittest


SCRIPT = pathlib.Path(__file__).resolve().parents[2] / "bin" / "qualify-kms-worker"
BASE = {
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
    def qualify(self, fields, prefix=""):
        with tempfile.NamedTemporaryFile(mode="w") as log:
            log.write(prefix + " ".join(f"{key}={value}" for key, value in fields.items()) + chr(10))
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
        self.assertNotEqual(self.qualify(fields, "not_worker_inflight=false ").returncode, 0)


if __name__ == "__main__":
    unittest.main()
