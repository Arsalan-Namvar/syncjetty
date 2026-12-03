#!/usr/bin/env python3
"""Opt-in real Engine/FUSE discovery benchmark; never uses live_acceptance step.

Every run is new and private. Real-provider mode reuses a retained session's
Secret Service namespace, not its database, mounts, or control commands. Only
new benchmark-created ordinary files are eligible for optional cleanup.
"""
import contextlib
import argparse
import fcntl
import json
import os
from pathlib import Path
import platform
import signal
import socket
import struct
import subprocess
import sys
import time
import uuid

import dev_live
import live_acceptance

REPO = Path(__file__).resolve().parent.parent


def snapshot(path):
    with socket.socket(socket.AF_UNIX) as stream:
        stream.settimeout(10)
        stream.connect(str(path))
        _, uid, _ = struct.unpack("3i", stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        if uid != os.getuid():
            raise ValueError("retained daemon has wrong owner")
        stream.sendall(b'"Snapshot"\n')
        def exact(count):
            data = bytearray()
            while len(data) < count:
                block = stream.recv(count - len(data))
                if not block:
                    raise ValueError("incomplete public IPC response")
                data.extend(block)
            return data
        body = bytearray()
        while True:
            count = struct.unpack("!I", exact(4))[0]
            if count == 0:
                break
            if count > 65536 or len(body) + count > 128 * 1024 * 1024:
                raise ValueError("invalid public IPC frame")
            body.extend(exact(count))
        response = json.loads(body)
        if set(response) != {"Ok"}:
            raise ValueError("retained status is unavailable")
        return response["Ok"]


def save(path, value):
    with path.open("x") as output:
        json.dump(value, output, indent=2, sort_keys=True)
        output.write("\n")
        output.flush()
        os.fsync(output.fileno())


def host_sample(previous=None):
    values = [int(value) for value in Path("/proc/stat").read_text().splitlines()[0].split()[1:]]
    total, idle = sum(values[:8]), values[3] + values[4]
    busy = None
    if previous and total > previous["cpu_total"]:
        busy = 1 - (idle - previous["cpu_idle"]) / (total - previous["cpu_total"])
    pressure = {}
    for kind in ("cpu", "memory", "io"):
        pressure[kind] = Path(f"/proc/pressure/{kind}").read_text().strip()
    cpu_pressure = float(pressure["cpu"].split("avg10=",1)[1].split()[0])
    load = os.getloadavg()[0]
    at = time.time()
    load_limit = max(1, os.cpu_count() * 0.5)
    reasons = []
    if busy is None:
        reasons.append("missing-cpu-interval")
    elif busy > 0.25:
        reasons.append("cpu-busy")
    if max(load, previous["load1"] if previous else load) > load_limit:
        reasons.append("load-average")
    if max(cpu_pressure, previous["cpu_pressure_avg10"] if previous else cpu_pressure) > 1.0:
        reasons.append("cpu-pressure")
    return {"at":at,"interval_start_unix":previous["at"] if previous else None,"interval_end_unix":at,
            "cpu_total":total,"cpu_idle":idle,"busy_fraction":busy,"load1":load,"pressure":pressure,
            "cpu_pressure_avg10":cpu_pressure,"idle_observed":not reasons,"invalid_reasons":reasons}

def qualify_targets(phases, samples):
    """Use actual counter intervals, not a one-second point-sample approximation."""
    for phase in phases:
        if phase.get("target_ms") is None:
            continue
        phase_end_unix = phase["finished_unix"]
        phase_start_unix = phase_end_unix - phase["elapsed_ms"] / 1000
        relevant = [sample for sample in samples
                    if sample["interval_start_unix"] is not None
                    and sample["interval_start_unix"] < phase_end_unix
                    and sample["interval_end_unix"] > phase_start_unix]
        covered_until = phase_start_unix
        reasons = set()
        for sample in relevant:
            if sample["interval_start_unix"] > covered_until:
                reasons.add("missing-host-coverage")
            covered_until = max(covered_until, sample["interval_end_unix"])
            reasons.update(sample["invalid_reasons"])
        if not relevant or covered_until < phase_end_unix:
            reasons.add("missing-host-coverage")
        phase["host_sample_intervals"] = [[sample["interval_start_unix"], sample["interval_end_unix"]] for sample in relevant]
        phase["host_invalid_reasons"] = sorted(reasons)
        phase["host_idle_observed"] = not reasons
        phase["raw_outcome"] = phase["outcome"]
        if reasons:
            phase["outcome"] = "invalid-conditions"
            phase["conditions_valid"] = False



def resume_fixture(path, provider, size, stack):
    """Lock existing evidence without creating or changing any source artifact."""
    if provider != "real-provider":
        raise ValueError("fixture resume requires real-provider")
    source = dev_live.outside(path)
    fd = os.open(source, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    stack.callback(os.close, fd)
    info = os.fstat(fd)
    if info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise ValueError("fixture directory must be owner-private")
    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    for line in Path("/proc/self/mountinfo").read_text().splitlines():
        field = line.split()[4]
        mount = Path(field.replace("\\040", " ").replace("\\011", "\t").replace("\\012", "\n").replace("\\134", "\\"))
        if mount == source or source in mount.parents:
            raise ValueError("unmount source fixture before resuming")
    # Bound runtime sockets survive in /proc while a benchmark controller/daemon
    # is live, even when the previous harness has not written a final summary.
    for line in Path("/proc/net/unix").read_text().splitlines()[1:]:
        fields = line.split(maxsplit=7)
        if len(fields) == 8:
            socket_path = Path(fields[7])
            if socket_path == source or source in socket_path.parents:
                raise ValueError("stop source benchmark runtime before resuming")
    conditions = json.loads(dev_live.private_read(source / "conditions.json"))
    if conditions.get("provider") != provider or conditions.get("size") != size:
        raise ValueError("fixture provider/size mismatch")
    identity = json.loads(dev_live.private_read(source / "identity.json"))
    if not isinstance(identity, dict) or identity.get("email") != "syncjetty@gmail.com" or not identity.get("id") or not identity.get("root_id"):
        raise ValueError("fixture account identity missing")
    root = json.loads(dev_live.private_read(source / "root-intent.json"))
    owned = [json.loads(line) for line in dev_live.private_read(source / "owned-identities.jsonl").splitlines()]
    if not isinstance(root, dict) or not root.get("id") or not owned or any(not isinstance(item, dict) or not item.get("id") for item in owned):
        raise ValueError("malformed fixture ownership evidence")
    events = [json.loads(line) for line in dev_live.private_read(source / "events.jsonl").splitlines()]
    completed = {event.get("phase") for event in events if event.get("kind") == "phase" and event.get("outcome") == "measured" and event.get("conditions_valid") is True}
    if not {"provisioning", "metadata_activation"} <= completed:
        raise ValueError("fixture provisioning/metadata phases are incomplete")
    return source, identity, {"source_run": str(source), "source_conditions": conditions, "root_id": root["id"]}


def main():
    with contextlib.ExitStack() as stack:
        return benchmark_main(stack)


def benchmark_main(stack):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--provider", choices=("controlled-adapter", "real-provider"), default="controlled-adapter")
    parser.add_argument("--size", choices=("micro", "full"), default="micro")
    parser.add_argument("--run", type=Path, required=True, help="NEW private directory outside the checkout; retained on failure")
    parser.add_argument("--profile", type=Path, default=Path(os.environ.get("XDG_STATE_HOME", Path.home() / ".local/state")) / "syncjetty-live")
    parser.add_argument("--publisher", type=Path, default=Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / "syncjetty/publisher.json")
    parser.add_argument("--authorize-new-disposable-root", action="store_true", help="explicit permission: designated syncjetty@gmail.com only")
    parser.add_argument("--cleanup-ordinary-files", action="store_true", help="permanent delete only benchmark-created files; ALL remote folders retained")
    parser.add_argument("--resume-fixture", type=Path, help="reuse an unmounted private real-provider fixture; source evidence stays read-only")
    parser.add_argument("--bulk-downloads", action="store_true", help="explicitly download every ordinary fixture file")
    parser.add_argument("--change-file-index", type=int, default=0, help="owned small-file index to edit; choose an untouched file when resuming")
    parser.add_argument("--online", choices=("yes", "no", "unknown"), required=True)
    parser.add_argument("--idle", choices=("yes", "no", "unknown"), required=True)
    parser.add_argument("--unthrottled", choices=("yes", "no", "unknown"), required=True)
    parser.add_argument("--load", choices=("idle", "active", "unknown"), required=True)
    parser.add_argument("--network", required=True, help="operator observation: link type, measured latency/bandwidth, VPN/proxy/rate limit")
    parser.add_argument("--storage", required=True, help="device/filesystem and power mode, without private paths")
    parser.add_argument("--target-dir", type=Path, help="reuse orchestrator Cargo artifacts")
    parser.add_argument("--timeout", type=int, default=10800)
    args = parser.parse_args()
    os.umask(0o077)
    run = dev_live.outside(args.run)
    source = source_identity = provenance = None
    if args.resume_fixture:
        if args.bulk_downloads:
            raise ValueError("fixture resume cannot bulk-verify files edited by earlier runs")
        if args.cleanup_ordinary_files:
            raise ValueError("fixture resume cannot clean up ordinary files")
        source, source_identity, provenance = resume_fixture(args.resume_fixture, args.provider, args.size, stack)
    if args.provider == "real-provider" and not args.authorize_new_disposable_root and source is None:
        raise ValueError("real provider requires explicit NEW disposable-root authorization")
    if args.timeout <= 0:
        raise ValueError("timeout must be positive")
    if not 0 <= args.change_file_index < (10000 if args.size == "full" else 20):
        raise ValueError("change-file-index is outside the fixture")
    run.mkdir(mode=0o700)  # exclusive; never adopt user material or overwrite evidence
    identity = None
    env = os.environ.copy()
    retained_lock = None
    if args.provider == "real-provider":
        root = dev_live.outside(args.profile) / "run"
        session = live_acceptance.Session(root)
        with (root / ".lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            # Keep the same open-file-description lock for the entire benchmark,
            # including outside this identity-read block. No second controller.
            retained_lock = os.fdopen(os.dup(lock.fileno()), "a")
            stack.callback(retained_lock.close)
            if session.data.get("blocked"):
                raise ValueError("resolve retained session failure before benchmarking")
            session.require(["original-account", "upload"])
            if session.data["kind"] != "real-provider" or not session.owned("daemon"):
                raise ValueError("start the retained authorized real-provider session first")
            state = snapshot(root / "runtime/syncjetty/control.sock")
            accounts = [account for account in state["accounts"] if account["identity"]["email"] == "syncjetty@gmail.com"]
            if len(accounts) != 1 or accounts[0]["needs_reconnect"]:
                raise ValueError("designated authorized account missing or requires reconnect")
            if any(account.get("checking") or (not account.get("paused") and not account.get("work_offline")) for account in state["accounts"]):
                raise ValueError("pause retained accounts in their UI before benchmark; do not measure concurrent background load")
            identity = accounts[0]["identity"]
            if source_identity is not None and identity != source_identity:
                raise ValueError("fixture account does not match retained authorized account")
            env = session.env()  # reuse only keyring helper; override XDG database/runtime below
            env.update(dev_live.validate(json.loads(dev_live.private_read(args.publisher))))
            save(run / "retained-provenance.json", {"session_id": session.data["id"], "binary": session.data.get("provenance"), "account_email": identity["email"]})
    runtime = run / "runtime"
    runtime.mkdir(mode=0o700)
    (run / "state").mkdir(mode=0o700)
    if identity:
        save(run / "identity.json", identity)
    conditions = {
        "online": args.online == "yes", "idle": args.idle == "yes", "unthrottled": args.unthrottled == "yes", "load": args.load,
        "declared": {"online":args.online,"idle":args.idle,"unthrottled":args.unthrottled},
        "network":args.network,"storage":args.storage,"platform":platform.platform(),"architecture":platform.machine(),
        "cpu":next((line.split(":",1)[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines() if line.startswith("model name")),"unknown"),
        "logical_cpus":os.cpu_count(),"memory":Path("/proc/meminfo").read_text().splitlines()[0],"loadavg_start":os.getloadavg(),
        "python":platform.python_version(),"started_unix":time.time(),"provider":args.provider,"size":args.size,
        "software":{},"wire_bytes_measured":False,"comparison_with_rclone":False,
        "build_profile":"release",
    }
    conditions["resume_fixture"] = provenance
    conditions["change_file_index"] = args.change_file_index
    conditions["bulk_downloads"] = args.bulk_downloads
    conditions["idle_thresholds"] = {"maximum_cpu_busy_fraction":0.25,"maximum_load1_per_logical_cpu":0.5,"maximum_cpu_pressure_some_avg10_percent":1.0,"sample_seconds":1}
    for name, command in {"rustc":["rustc","--version"],"cargo":["cargo","--version"],"fuse":["fusermount3","--version"],"revision":["git","rev-parse","HEAD"]}.items():
        result = subprocess.run(command,cwd=REPO,capture_output=True,text=True,timeout=10)
        conditions["software"][name] = result.stdout.strip() if result.returncode == 0 else "unavailable"
    save(run / "conditions.json",conditions)
    env.update(SYNCJETTY_BENCH_RUN=str(run),SYNCJETTY_BENCH_ID=uuid.uuid4().hex,SYNCJETTY_BENCH_PROVIDER=args.provider,
               SYNCJETTY_BENCH_SIZE=args.size,SYNCJETTY_BENCH_CLEANUP="ordinary-files" if args.cleanup_ordinary_files else "retain",
               XDG_RUNTIME_DIR=str(runtime),XDG_STATE_HOME=str(run / "state"))
    env.pop("SYNCJETTY_BENCH_RESUME", None)
    if source is not None:
        env["SYNCJETTY_BENCH_RESUME"] = str(source)
    env["SYNCJETTY_BENCH_BULK_DOWNLOADS"] = "yes" if args.bulk_downloads else "no"
    env["SYNCJETTY_BENCH_CHANGE_FILE_INDEX"] = str(args.change_file_index)
    command = ["cargo","test","--release","--locked","--test","performance"]
    if args.target_dir:
        command.extend(["--target-dir",str(args.target_dir.absolute())])
    command.extend(["--","--ignored","--exact","discovery_workload","--nocapture"])
    # Compilation is recorded separately, never counted in any discovery phase.
    process_started_monotonic = time.monotonic()
    with (run / "process.log").open("x") as output:
        samples = [host_sample()]
        try:
            process = subprocess.Popen(command,cwd=REPO,env=env,stdout=output,stderr=subprocess.STDOUT,start_new_session=True)
            try:
                deadline = time.monotonic() + args.timeout
                while True:
                    try:
                        code = process.wait(timeout=min(1,max(0.001,deadline-time.monotonic())))
                        break
                    except subprocess.TimeoutExpired:
                        samples.append(host_sample(samples[-1]))
                        if time.monotonic() >= deadline:
                            raise
            except (subprocess.TimeoutExpired, KeyboardInterrupt):
                os.killpg(process.pid, signal.SIGTERM)
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    os.killpg(process.pid, signal.SIGKILL)
                    process.wait()
                code = 124
        except OSError:
            code = 127
    samples.append(host_sample(samples[-1]))
    process_seconds = time.monotonic() - process_started_monotonic
    save(run / "host-samples.json",samples)
    phases = []
    provider_failures = []
    events = run / "events.jsonl"
    if events.exists():
        for line in events.read_text().splitlines():
            item = json.loads(line)
            if item.get("kind") in ("phase", "complete"):
                phases.append(item)
            elif item.get("kind") == "operation" and item.get("ok") is False:
                # Only recorder-owned safe fields: never copy provider bodies,
                # credentials or exception strings into the public summary.
                provider_failures.append({key:item.get(key) for key in ("phase","operation","elapsed_ms","http")})
    # Validate actual overlapping CPU intervals and their load/pressure endpoints.
    # Operator declarations and provider invalidations remain independently binding.
    qualify_targets(phases, samples)
    if code == 0 and any(phase.get("outcome") == "missed-target" for phase in phases):
        code = 2
    if code == 0 and not any(phase.get("kind") == "complete" for phase in phases):
        code = 3
    if code == 0 and any(phase.get("target_ms") is not None and phase.get("outcome") == "invalid-conditions" for phase in phases):
        code = 4
    completed = any(phase.get("kind") == "complete" for phase in phases)
    targets = [phase for phase in phases if phase.get("target_ms") is not None]
    if code not in (0, 2, 4) or provider_failures or not completed or not targets:
        performance_outcome = "invalid-conditions"
    elif any(phase.get("outcome") == "invalid-conditions" for phase in targets):
        performance_outcome = "invalid-conditions"
    elif any(phase.get("outcome") == "missed-target" for phase in targets):
        performance_outcome = "missed-target"
    else:
        performance_outcome = "within-target"
    result = {"exit_code":code,"process_seconds_including_compilation":process_seconds,"loadavg_end":os.getloadavg(),"observations":phases,
              "status":"completed" if code == 0 else "failed-evidence-retained","live_evidence":args.provider == "real-provider",
              "scenario_completed":completed,"performance_outcome":performance_outcome,"provider_failures":provider_failures}
    save(run / "summary.json",result)
    print(json.dumps(result,indent=2))
    print(f"Private evidence retained: {run}")
    return code


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (Exception, KeyboardInterrupt):
        print("Benchmark refused or failed; inspect private evidence and prerequisites. No credentials displayed.",file=sys.stderr)
        sys.exit(1)
