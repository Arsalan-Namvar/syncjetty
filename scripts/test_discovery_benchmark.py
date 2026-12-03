#!/usr/bin/env python3
"""Bounded harness regressions; no Cargo, FUSE, provider or real load required."""
import contextlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import discovery_benchmark as benchmark


class BenchmarkCliTests(unittest.TestCase):
    def run_cli(self, *, pressure=0.0, load=0.0, busy=False, declared_invalid=False, failed_upload=False):
        # The child protocol is the external Engine/Cargo seam, not the clock or
        # host qualification under test. Exercise the real CLI and summary writer.
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory) / "run"
            unix = 1_800_000_000.0
            argv = ["discovery_benchmark.py", "--run", str(run), "--online", "yes",
                    "--idle", "no" if declared_invalid else "yes", "--unthrottled", "yes",
                    "--load", "idle", "--network", "controlled", "--storage", "temporary"]
            original_read = Path.read_text
            cpu = iter(["cpu 100 0 0 900 0 0 0 0\n",
                        "cpu 190 0 0 910 0 0 0 0\n" if busy else "cpu 110 0 0 990 0 0 0 0\n"])

            def proc_read(path, *args, **kwargs):
                if str(path) == "/proc/stat":
                    return next(cpu)
                if str(path).startswith("/proc/pressure/"):
                    return f"some avg10={pressure} avg60=0.00 avg300=0.00 total=0\n"
                return original_read(path, *args, **kwargs)

            class Child:
                def __init__(self, *args, **kwargs):
                    phase = {"kind": "phase", "phase": "local_discovery", "target_ms": 2000,
                             "elapsed_ms": 10.0, "finished_unix": unix + 1.5,
                             "conditions_valid": not declared_invalid,
                             "outcome": "invalid-conditions" if declared_invalid else "within-target"}
                    if failed_upload:
                        operation = {"kind":"operation", "phase":"provisioning", "operation":"upload", "ok":False,
                                     "elapsed_ms":30355.199774, "http":{"transport_failures":1,"throttled_responses":0,"unavailable_responses":0}}
                        (run / "events.jsonl").write_text(json.dumps(operation) + "\n")
                    else:
                        (run / "events.jsonl").write_text(json.dumps(phase) + '\n{"kind":"complete"}\n')

                def wait(self, timeout):
                    return 101 if failed_upload else 0

            with contextlib.ExitStack() as stack:
                stack.enter_context(patch("sys.argv", argv))
                stack.enter_context(patch.object(benchmark.platform, "platform", return_value="controlled Linux"))
                stack.enter_context(patch.object(benchmark.os, "umask"))
                stack.enter_context(patch.object(Path, "read_text", proc_read))
                stack.enter_context(patch.object(benchmark.time, "time", side_effect=[unix, unix, unix + 3]))
                stack.enter_context(patch.object(benchmark.time, "monotonic", side_effect=[10.0, 10.0, 10.0, 13.0]))
                stack.enter_context(patch.object(benchmark.os, "getloadavg", return_value=(load, load, load)))
                stack.enter_context(patch.object(benchmark.os, "cpu_count", return_value=4))
                stack.enter_context(patch.object(benchmark.subprocess, "run", return_value=type("Version", (), {"returncode": 0, "stdout": "fixture"})()))
                stack.enter_context(patch.object(benchmark.subprocess, "Popen", Child))
                stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
                code = benchmark.main()
            return code, json.loads((run / "summary.json").read_text())

    def test_cli_elapsed_uses_monotonic_not_phase_unix(self):
        code, summary = self.run_cli()
        self.assertEqual(code, 0)
        self.assertEqual(summary["process_seconds_including_compilation"], 3.0)
        self.assertEqual(summary["observations"][0]["outcome"], "within-target")

    def test_cli_explicit_invalid_remains_invalid_on_idle_host(self):
        code, summary = self.run_cli(declared_invalid=True)
        self.assertEqual(code, 4)
        phase = summary["observations"][0]
        self.assertTrue(phase["host_idle_observed"])
        self.assertFalse(phase["conditions_valid"])
        self.assertEqual(phase["outcome"], "invalid-conditions")

    def test_cli_observed_invalid_conditions_override_raw_success(self):
        for arguments, reason in [({"pressure": 2.77}, "cpu-pressure"),
                                  ({"load": 3.0}, "load-average"),
                                  ({"busy": True}, "cpu-busy")]:
            with self.subTest(reason=reason):
                code, summary = self.run_cli(**arguments)
                self.assertEqual(code, 4)
                phase = summary["observations"][0]
                self.assertEqual(phase["raw_outcome"], "within-target")
                self.assertEqual(phase["outcome"], "invalid-conditions")
                self.assertIn(reason, phase["host_invalid_reasons"])


    def test_cli_failed_provisioning_is_invalid_not_performance_evidence(self):
        code, summary = self.run_cli(failed_upload=True)
        self.assertEqual(code,101)
        self.assertEqual(summary["status"],"failed-evidence-retained")
        self.assertEqual(summary["performance_outcome"],"invalid-conditions")
        self.assertFalse(summary["scenario_completed"])
        self.assertEqual(summary["observations"],[])
        failure, = summary["provider_failures"]
        self.assertEqual(failure["operation"],"upload")
        self.assertEqual(failure["http"]["transport_failures"],1)


class IntervalTests(unittest.TestCase):
    @staticmethod
    def sample(start, end, reasons=()):
        return {"interval_start_unix": start, "interval_end_unix": end, "invalid_reasons": list(reasons)}

    def qualify(self, samples):
        phase = {"target_ms": 2000, "elapsed_ms": 100, "finished_unix": 10.2,
                 "outcome": "within-target", "conditions_valid": True}
        benchmark.qualify_targets([phase], samples)
        return phase

    def test_straddling_interval_counts_even_when_it_ends_over_one_second_later(self):
        phase = self.qualify([self.sample(10, 12, ["cpu-busy"])])
        self.assertEqual(phase["outcome"], "invalid-conditions")
        self.assertEqual(phase["host_sample_intervals"], [[10, 12]])

    def test_nonoverlapping_interval_within_old_one_second_padding_is_excluded(self):
        phase = self.qualify([self.sample(10, 10.2), self.sample(10.2, 11, ["cpu-busy"])])
        self.assertEqual(phase["outcome"], "within-target")
        self.assertEqual(phase["host_sample_intervals"], [[10, 10.2]])

    def test_partial_missing_or_gapped_coverage_is_invalid(self):
        for samples in [[], [self.sample(10, 10.15)], [self.sample(10.15, 11)],
                        [self.sample(10, 10.14), self.sample(10.16, 11)]]:
            with self.subTest(samples=samples):
                phase = self.qualify(samples)
                self.assertEqual(phase["outcome"], "invalid-conditions")
                self.assertIn("missing-host-coverage", phase["host_invalid_reasons"])


if __name__ == "__main__":
    unittest.main()
