#!/usr/bin/env python3
"""Bounded harness regressions; no Cargo, FUSE, provider or real load required."""
import contextlib
import io
import socket
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import discovery_benchmark as benchmark


class BenchmarkCliTests(unittest.TestCase):
    def run_cli(self, *, pressure=0.0, load=0.0, busy=False, declared_invalid=False, failed_upload=False, bulk=False, resume=False, change_index=1):
        # The child protocol is the external Engine/Cargo seam, not the clock or
        # host qualification under test. Exercise the real CLI and summary writer.
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory) / "run"
            unix = 1_800_000_000.0
            argv = ["discovery_benchmark.py", "--run", str(run), "--online", "yes",
                    "--idle", "no" if declared_invalid else "yes", "--unthrottled", "yes",
                    "--load", "idle", "--network", "controlled", "--storage", "temporary"]
            if bulk:
                argv.append("--bulk-downloads")
            argv.extend(["--change-file-index", str(change_index)])
            source = ResumeTests().fixture(directory) if resume else None
            if resume:
                profile = Path(directory) / "profile"
                (profile / "run").mkdir(parents=True)
                argv.extend(["--provider", "real-provider", "--size", "full", "--resume-fixture", str(source), "--profile", str(profile)])
                identity = json.loads((source / "identity.json").read_text())
                class Session:
                    data = {"kind": "real-provider", "id": "retained"}
                    def __init__(self, root):
                        pass
                    def require(self, gates):
                        if gates != ["original-account", "upload"]:
                            raise AssertionError("authorization gates bypassed")
                    def owned(self, role):
                        return role == "daemon"
                    def env(self):
                        return {"KEYRING_NAMESPACE": "retained"}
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
                    self_env = kwargs["env"]
                    conditions = json.loads((run / "conditions.json").read_text())
                    if conditions["build_profile"] != "release" or conditions["change_file_index"] != change_index:
                        raise AssertionError("missing build or owned-file provenance")
                    if "--release" not in args[0]:
                        raise AssertionError("performance scenario must use optimized build")
                    if self_env.get("SYNCJETTY_BENCH_CHANGE_FILE_INDEX") != str(change_index):
                        raise AssertionError("incorrect owned file selection")
                    if self_env.get("SYNCJETTY_BENCH_BULK_DOWNLOADS") != ("yes" if bulk else "no"):
                        raise AssertionError("incorrect bulk environment")
                    if self_env.get("SYNCJETTY_BENCH_RESUME") != (str(source) if resume else None):
                        raise AssertionError("incorrect resume environment")
                    if resume:
                        if self_env.get("KEYRING_NAMESPACE") != "retained":
                            raise AssertionError("changed keyring namespace")
                        with contextlib.ExitStack() as other:
                            try:
                                benchmark.resume_fixture(source, "real-provider", "full", other)
                            except BlockingIOError:
                                pass
                            else:
                                raise AssertionError("source lock released during benchmark")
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
                if resume:
                    stack.enter_context(patch.object(benchmark.live_acceptance, "Session", Session))
                    stack.enter_context(patch.object(benchmark, "snapshot", return_value={"accounts": [{"identity": identity, "needs_reconnect": False, "paused": True}]}))
                    stack.enter_context(patch.object(benchmark.dev_live, "validate", return_value={}))
                    original_private_read = benchmark.dev_live.private_read
                    stack.enter_context(patch.object(benchmark.dev_live, "private_read", side_effect=lambda path: "{}" if path.name == "publisher.json" else original_private_read(path)))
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

    def test_change_file_selection_respects_fixture_bounds(self):
        for resume, last in [(False, 19), (True, 9999)]:
            for index in (-1, last + 1):
                with self.subTest(resume=resume, index=index), self.assertRaisesRegex(ValueError, "outside the fixture"):
                    self.run_cli(resume=resume, change_index=index)
            for index in (0, last):
                with self.subTest(resume=resume, index=index):
                    code, _ = self.run_cli(resume=resume, change_index=index)
                    self.assertEqual(code, 0)

    def test_resume_rejects_bulk_before_mutating_owned_files(self):
        with self.assertRaisesRegex(ValueError, "cannot bulk-verify"):
            self.run_cli(resume=True, bulk=True)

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


class ResumeTests(unittest.TestCase):
    def fixture(self, directory):
        source = Path(directory) / "source"
        source.mkdir(mode=0o700)
        artifacts = {
            "conditions.json": {"provider": "real-provider", "size": "full"},
            "identity.json": {"id": "account", "email": "syncjetty@gmail.com", "root_id": "drive-root"},
            "root-intent.json": {"id": "fixture-root"},
        }
        for name, value in artifacts.items():
            benchmark.save(source / name, value)
        for name, values in {
            "owned-identities.jsonl": [{"id": "fixture-root"}],
            "events.jsonl": [{"kind": "phase", "phase": phase, "outcome": "measured", "conditions_valid": True}
                             for phase in ("provisioning", "metadata_activation")],
        }.items():
            (source / name).write_text("".join(json.dumps(value) + "\n" for value in values))
        for path in source.iterdir():
            path.chmod(0o600)
        return source

    def test_source_is_read_only_and_exclusively_locked_until_scope_exits(self):
        with tempfile.TemporaryDirectory() as directory:
            source = self.fixture(directory)
            before = {path.name: path.read_bytes() for path in source.iterdir()}
            with contextlib.ExitStack() as stack:
                actual, identity, provenance = benchmark.resume_fixture(source, "real-provider", "full", stack)
                self.assertEqual(actual, source)
                self.assertEqual(identity["id"], "account")
                self.assertEqual(provenance["root_id"], "fixture-root")
                with contextlib.ExitStack() as other, self.assertRaises(BlockingIOError):
                    benchmark.resume_fixture(source, "real-provider", "full", other)
            with contextlib.ExitStack() as stack:
                benchmark.resume_fixture(source, "real-provider", "full", stack)
            self.assertEqual(before, {path.name: path.read_bytes() for path in source.iterdir()})

    def test_rejects_unsafe_sources(self):
        for mutation in ("public-directory", "public-file", "symlink-directory", "symlink-file", "provider", "size", "account", "missing-phase", "invalid-phase", "malformed"):
            with self.subTest(mutation=mutation), tempfile.TemporaryDirectory() as directory:
                source = self.fixture(directory)
                provider, size = "real-provider", "full"
                if mutation == "public-directory":
                    source.chmod(0o755)
                elif mutation == "public-file":
                    (source / "identity.json").chmod(0o644)
                elif mutation == "symlink-directory":
                    link = Path(directory) / "link"
                    link.symlink_to(source, target_is_directory=True)
                    source = link
                elif mutation == "symlink-file":
                    (source / "identity.json").rename(source / "original.json")
                    (source / "identity.json").symlink_to(source / "original.json")
                elif mutation == "provider":
                    provider = "controlled-adapter"
                elif mutation == "size":
                    size = "micro"
                elif mutation == "account":
                    (source / "identity.json").write_text('{"id":"other","email":"other@example.test","root_id":"root"}')
                elif mutation == "missing-phase":
                    (source / "events.jsonl").write_text('{"kind":"phase","phase":"provisioning","outcome":"measured","conditions_valid":true}\n')
                elif mutation == "invalid-phase":
                    events = [{"kind": "phase", "phase": phase, "outcome": "measured", "conditions_valid": False}
                              for phase in ("provisioning", "metadata_activation")]
                    (source / "events.jsonl").write_text("".join(json.dumps(event) + "\n" for event in events))
                else:
                    (source / "root-intent.json").write_text("not json")
                with contextlib.ExitStack() as stack, self.assertRaises((ValueError, OSError)):
                    benchmark.resume_fixture(source, provider, size, stack)

    def test_rejects_live_runtime_socket_and_mount(self):
        with tempfile.TemporaryDirectory() as directory:
            source = self.fixture(directory)
            with socket.socket(socket.AF_UNIX) as runtime:
                runtime.bind(str(source / "control.sock"))
                with contextlib.ExitStack() as stack, self.assertRaisesRegex(ValueError, "runtime"):
                    benchmark.resume_fixture(source, "real-provider", "full", stack)
            original = Path.read_text
            def read(path, *args, **kwargs):
                if str(path) == "/proc/self/mountinfo":
                    return f"1 2 0:1 / {source}/mount rw - fuse syncjetty rw\n"
                return original(path, *args, **kwargs)
            with patch.object(Path, "read_text", read), contextlib.ExitStack() as stack, self.assertRaisesRegex(ValueError, "unmount"):
                benchmark.resume_fixture(source, "real-provider", "full", stack)

    def test_cleanup_resume_refused_before_creating_output(self):
        with tempfile.TemporaryDirectory() as directory:
            source = self.fixture(directory)
            run = Path(directory) / "new"
            argv = ["benchmark", "--run", str(run), "--resume-fixture", str(source), "--cleanup-ordinary-files",
                    "--provider", "real-provider", "--online", "yes", "--idle", "yes", "--unthrottled", "yes",
                    "--load", "idle", "--network", "test", "--storage", "test"]
            with patch("sys.argv", argv), self.assertRaisesRegex(ValueError, "clean up"):
                benchmark.main()
            self.assertFalse(run.exists())

    def test_bulk_flag_environment(self):
        BenchmarkCliTests().run_cli(bulk=True)

    def test_resume_propagates_source_and_keeps_authorized_namespace(self):
        code, summary = BenchmarkCliTests().run_cli(resume=True)
        self.assertEqual(code, 0)
        self.assertTrue(summary["scenario_completed"])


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
