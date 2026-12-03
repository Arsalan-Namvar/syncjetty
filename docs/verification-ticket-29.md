# Ticket #29: incremental discovery performance

## Evidence status

**Full-inventory discovery targets passed on the recorded release build:**
local **756.53 ms** (target 2,000 ms), remote **3,784.31 ms** (target 30,000 ms),
qualified real Google/FUSE run `n`, exit 0. See the qualified optimized result
below for conditions, separate transfer timings and retained limitations.
Earlier attempts and their failures are preserved chronologically below.

Initial scoped safety gates reported by the orchestrator:
scoped safety gates passed: 15 Rust discovery/performance checks and seven Python
clock/host-interval and failure-classification regressions (seven in 0.014 s).
The final Python run was reported by the orchestrator after the latest edits.
A deliberately invalid controlled micro returned
exit 4 as required; controlled observations are not Google Drive evidence.

The authorized real-provider micro at
`/tmp/sj-perf-live-micro-20261203-d` returned exit 0: local discovery **633.37 ms**,
remote discovery **145.30 ms**, with qualified idle observations and zero
throttles. This establishes only the micro workload, not the 10,000-file target.

The initial full attempt at `/tmp/sj-perf-live-full-20261203-e` failed during
provisioning: exit 101 after **92.5649 s**, no completed phase observations, and
325 journaled identity records reported by the orchestrator. Inspection of the
private operation log shows a failed **upload**, elapsed **30,355.20 ms**, two
Drive requests, **one transport failure**, zero throttled/denied/unavailable HTTP
responses. Thus this was observed transport unavailability during upload, not a
completed discovery measurement or a measured target miss. The evidence cannot
establish whether the underlying transport failure was transient, nor authorize
a retry. The full fixture and journals remain retained; no automatic retry,
new-root creation or cleanup is authorized by this failure.

A separately authorized second full attempt at
`/tmp/sj-perf-live-full-20261203-f` also failed during provisioning: exit 101
after **605.4948 s including compilation**, no completed phase observations,
and **3,279 journaled identity intents** (not a count of successful uploads).
The failing upload returned the adapter's `Conflict` error after **5,854.86 ms**,
with four Drive requests and zero recorded transport failures, throttled,
denied or unavailable responses. These counters do not establish the underlying
cause of `Conflict`; it must not be relabeled a network failure or performance
target miss. The final summary records `scenario_completed=false` and
`performance_outcome=invalid-conditions`. This attempt used tmpfs for its run
directory; physical backing and power state were unobserved, and bandwidth/rate
limits were unmeasured. Both interrupted fixtures remain retained. The second
authorization covered one new root and no cleanup; no further live retry or
cleanup was authorized by that failure. At that stage, full-scale discovery
targets and measured full-workload bottleneck attribution remained unproven.

Bounded local follow-up passed the production-adapter tests
`google::upload_tests::create_completion_cannot_borrow_a_later_versions_validator`
and `google::upload_tests::changed_contents_are_not_reported_as_successful_upload`,
each **1/1 in 0.01 s**. Completion validation intentionally rejects changed
versions, changed metadata or mismatched contents rather than reporting upload
success. The retained operation record contains no response metadata or precise
conflict stage, so those checks do not identify which condition caused the live
failure. No production fix or automatic retry is justified by this evidence.

The summary now explicitly records `scenario_completed`, `performance_outcome`
and safe provider failure counters even when provisioning aborts before any
timing phase completes. Failed/unavailable runs are `invalid-conditions`, never
compliance evidence. The new bounded Python failure-classification regression
passed in the final seven-test orchestrator run.
No native-versus-rclone comparison has been performed or claimed.

### Resumed conflict investigation and correction

The user restored both outstanding acceptance criteria and explicitly authorized
one new full disposable root, mounted reads and one-file local/remote edits,
with every fixture retained and no cleanup. The historical failures above are
preserved; their earlier authorization limits describe those attempts, not the
new authorization.

A read-only inspection of six unmatched ordinary-file intents from attempt `f`
found five present with expected name, parent, MIME type, 1,024-byte size and
SHA-256 checksum, all at version 2; one returned 404. This establishes committed
contents for those five identities, not the precise original conflict stage.
The production adapter correctly refuses to pair completion metadata with a
different version's validator. Production upload validation remains unchanged.

The benchmark now reconciles a provisioning `Conflict` by inspecting only its
durably journaled reserved identity, checking expected metadata, downloading and
comparing exact bytes with bounded buffers, then requiring unchanged entry and
revision on reinspection. It never retries creation, adopts by name, or overwrites
a mismatching item. Missing, changed or unverifiable state still fails. Separate
reconciliation inspection/download records include HTTP calls and completed
download bytes without double-counting nested task-local HTTP counters.

Final local verification after the accounting correction:

```sh
export CARGO_TARGET_DIR=/home/arsalan/Projects/syncjetty/target
cargo test --locked --test performance -- --skip discovery_workload
python3 -m unittest discover -s scripts -p test_discovery_benchmark.py
cargo test --locked --lib create_completion_cannot_borrow_a_later_versions_validator
cargo test --locked --lib changed_contents_are_not_reported_as_successful_upload
```

Results: two performance tests passed (0.02 s), seven Python tests passed
(0.048 s), and both production-adapter tests passed (0.02 s each). The recovery
regression exercises exact success, changed bytes/name/parent/size/MIME type,
missing identity after Conflict, empty validator, concurrent metadata/revision
change, and unowned identity rejection; an independent mutation counter enforces
one attempt, or zero for an unowned identity. Separate Standards and Spec reviews
found no remaining actionable defects after correcting reconciliation accounting.

The final controlled Engine/FUSE micro at
`/tmp/sj-perf-reconcile-final-micro-20261203-i` completed the scenario, but returned
exit 4: local discovery 23.943341 ms and remote discovery 1,000.090003 ms were
both **invalid-conditions** due to observed overlapping CPU pressure. These are
not live Google or qualified performance acceptance. The earlier controlled
micro `g` completed with exit 0 before the accounting-only correction.

The newly authorized full run is retained at
`/tmp/sj-perf-reconcile-full-20261203-h`. Its executable includes safe committed-
create reconciliation but predates the accounting-only correction: successful
reconciliation events and underlying HTTP traffic are recorded, while its raw
logical provisioning operation/download-byte totals omit verification downloads.
Do not silently relabel those raw totals as final-source accounting.

### Discovery-first sequencing correction

The original full run `h` completed provisioning in **3,569.34 s**, metadata
activation in **129.998 s**, and an idle check in **56.678 s**. It then spent
roughly 100 minutes reading only 818 of 10,003 files before reaching either
discovery target. Its default bulk-read prerequisite was the benchmark-sequencing
defect: metadata inventory, not completion of all downloads, is needed for the
one-file targets. User-requested interruption retained the complete fixture and
evidence; its summary records exit 124. Normal unmount initially failed because
the terminated FUSE process left eight requests waiting; aborting only that dead
owned connection allowed normal unmount. No remote cleanup was performed.

Default execution now primes one file, measures discovery, verifies resulting
contents, and only then performs an explicitly requested `--bulk-downloads`
phase. `--resume-fixture` reuses journaled identities in a fresh Engine/database
and mount, without reprovisioning or modifying source evidence.

Post-edit checks:

- `cargo test --locked --test performance -- --skip discovery_workload`:
  **3 passed**, including incomplete/foreign/ambiguous retained-fixture rejection.
- `python3 scripts/test_discovery_benchmark.py`: **13 passed**, including private
  source, locking, mount/runtime refusal, cleanup refusal and environment paths.
- `cargo test --locked --test discovery_performance --test discovery`:
  **15 passed**.
- Controlled real-FUSE micro `j`: complete, exit **0**, one initial 1,024-byte
  download, local discovery **20.096138 ms**, remote discovery **1,363.908458 ms**,
  no bulk phase. These are controlled, not Google measurements.
- Controlled real-FUSE micro `l` with `--bulk-downloads`: complete, bulk phase
  after remote discovery, exactly **76,800 additional download bytes**. Exit
  **4** correctly rejects target samples because of overlapping CPU busy/pressure
  intervals; no passing timing claim is made for that run.

Both micro logs and summaries are retained at
`/tmp/sj-perf-sequenced-micro-20261203-j` and
`/tmp/sj-perf-sequenced-bulk-20261203-l`. The separately retained full resume
`/tmp/sj-perf-resumed-full-20261203-k` completed in **453.69 s**, exit **2**,
`scenario_completed=true`, `performance_outcome=missed-target`. It reused source
`h`, created no new root, ran no bulk transfer or cleanup, and unmounted cleanly.
Fresh metadata activation took **148,447.381315 ms** with zero content bytes;
idle check **62,261.777242 ms**; one-file prime **5,531.382782 ms** and exactly
1,024 download bytes. Local discovery **6,581.461758 ms** missed 2,000 ms;
remote discovery **3,595.461215 ms** passed 30,000 ms. Both target intervals
qualified with no host invalid reasons or provider errors. Explicit upload
completion **129,576.857768 ms** and final mounted-content verification
**6,976.892315 ms** were measured separately. The complete scenario also retained
known identity through injected outage/offline state and reopen. This is actual
full-inventory Google/FUSE evidence. At that stage it did **not** establish full
acceptance: the qualified local miss required the build-profile correction below.

Offline replay of a private copy of run `k` reproduces the cached save without
credentials or provider traffic: open/truncate **3,156.37 ms**, write **986.31 ms**,
fsync **0.19 ms**, Snapshot **493.34 ms**. Temporary persistence instrumentation
isolated repeated 5,020,422-byte snapshot serialization at **455–561 ms**, versus
SQLite execution at **7–38 ms** per commit. The benchmark invoked unoptimized
`cargo test`; `k` remains a qualified **debug-build miss**, not invalid evidence.
The harness now selects `cargo test --release` and records `build_profile`.
Compilation remains outside phase timings. Production durability is unchanged.
On the identical copied-state replay, the optimized build measured open/truncate
**146.771094 ms**, write **63.309227 ms**, fsync **0.177288 ms** and Snapshot
**12.127140 ms**; the complete replay passed in **0.67 s**. This isolates build
optimization as the dominant local-replay difference without changing production
storage or its durable commits. It is not a live Google timing claim. Temporary
probe test and tagged instrumentation were removed after measurement.

For continuation after a completed run edited file zero, select an untouched
owned small file with `--change-file-index 1`. The selected identity is recorded,
its parent comes from fixture index/validated journal, and exact original bytes
are still required before either update. No reset of file zero, widened byte
acceptance, new root or cleanup is performed. Index must fit the declared
fixture; already edited files fail the strict prime check. Existing authorization
must cover the selected fixture file, not just a previous identity.
Resume rejects `--bulk-downloads`: prior runs may have edited other identities,
and the original provisioning journal alone cannot prove their current bytes.
Bulk verification remains available for a fresh fixture, where every nonselected
file must still match its original exact bytes.

Final optimized-harness checks: **15 Python tests passed** (including release
provenance, index bounds and early resume/bulk rejection); **3 optimized Rust
performance regressions passed** in 0.01 s. Controlled real-FUSE release micro
`/tmp/sj-perf-release-micro-20261203-m` completed on selected index one in the
other child folder, preserving the 1,024-byte prime and exact final contents.
It correctly returned exit 4 for overlapping host pressure after compilation;
its local **3.404978 ms** and remote **1,394.893324 ms** raw observations are not
qualified timing claims. Separate Standards and Spec reviews found no remaining
findings after rejecting ambiguous resumed bulk verification.

### Qualified optimized full-inventory result

`/tmp/sj-perf-release-full-20261203-n` completed in **383.893105 s** (harness
elapsed; outer command 385.09 s), **exit 0**, `scenario_completed=true`,
`performance_outcome=within-target`, `live_evidence=true`. The recorded release
build reused the existing 10,003-file fixture `h` and selected untouched file one;
no new remote root, bulk pass or cleanup. All 11 remote folders remain retained.

| Observation | Measured time | Target / content |
| --- | ---: | --- |
| Metadata activation | 108,234.536600 ms | Zero content transferred |
| Idle check | 34,343.122934 ms | Zero content transferred |
| One-file prime | 2,779.350768 ms | 1,024 download bytes |
| Local discovery | **756.533427 ms** | **Passed 2,000 ms** |
| Explicit upload completion | 78,402.525265 ms | 1,024 upload bytes |
| Independent remote mutation | 1,880.320434 ms | 1,024 upload bytes |
| Remote discovery | **3,784.308395 ms** | **Passed 30,000 ms** |
| Final mounted-content verification | 6,617.796953 ms | 1,024 download bytes |

Both target intervals qualified with empty host-invalid reasons, no provider
errors, throttled responses, transport failures or unavailable responses. Neither
target waited for content-transfer completion. Exact final mounted bytes passed;
the scenario completed and its mount is absent from `/proc/self/mountinfo`.
Injected unavailable/offline checks remain labeled `invalid-conditions`, not
successful timing samples. This establishes the two discovery targets for this
recorded release-profile scenario, not a bulk-download throughput claim, a
debug-build pass, a hardware-independent guarantee or a native/rclone comparison.
Private summaries, conditions, host samples and operation journals remain with
the run; the earlier debug miss and pressure-invalid micro are unchanged.


## Exact workload

The full fixture has a new uniquely named `syncjetty-benchmark-<random UUID>` root,
ten child folders `small-00` through `small-09`, and three direct root files:

- `file-00000.bin` through `file-09999.bin`, exactly 1,024 bytes each. File index
  modulo ten selects its folder: each child folder has exactly 1,000 files.
- `large-0.bin`: 8,388,608 bytes; `large-1.bin`: 16,777,216 bytes;
  `large-2.bin`: 33,554,432 bytes.
- Initial bytes are all `0x5a`, generated with bounded 64 KiB buffers. Every
  explicit mounted read checks all bytes and exact EOF, not only file sizes.
- Exactly **10,003 ordinary files, 11 folders including the root**, depth two
  below the root (file paths). The root has thirteen fixture children.
- Initial ordinary content: **68,960,256 bytes**. Default discovery verification
  downloads only the edited 1,024-byte file, then performs two 1,024-byte updates
  and a final 1,024-byte mounted read. Bulk downloads are separately opt-in with
  `--bulk-downloads` and run after discovery timing; they are not prerequisites
  for the two discovery targets. Counters report actual transfers, including
  reconciliation downloads. No absolute initial-transfer guarantee is invented.

Micro mode follows the same Engine/FUSE/provider paths with twenty 1,024-byte
files across two folders and large files of 8,192, 16,384 and 32,768 bytes:
77,824 initial content bytes, 23 ordinary files, three folders including the root.
It is intended for seconds once artifacts are built. It is not representative
full-scale or live performance evidence. Full mode is explicitly opt-in; run the
final real-provider full fixture **once**, after the micro and safety checks.

## Phases and endpoints

The public Engine control/state seam and actual FUSE mount are exercised, with
SQLite FULL durability unchanged. The production Google adapter remains the live
transport. No alternate HTTP implementation or simulated live timings are used.

1. **Provisioning** creates a fresh remote root and immutable owned-identity
   journal; uploads with at most eight concurrent small-file tasks. This is
   explicit transfer preparation, excluded from activation timing.
2. **Metadata activation** starts at activation approval, waits for real mount and
   complete root/child inventories, and verifies exact per-folder counts, no
   partial page/replay/incompleteness, no download operations or upload queue.
   No content read occurs during activation.
3. **Idle check** measures explicit metadata checking separately, including its
   actual provider calls and global changes-log traffic.
4. **Explicit downloads** primes and verifies the single edited fixture file
   through real FUSE. The complete metadata inventory remains loaded, but no bulk
   content transfer delays the one-file discovery measurements.
5. **Local discovery** starts before one mounted truncate/write/fsync and stops
   at public durable pending-upload publication, with upload completion held at
   the adapter. Target: **2,000 ms**. It includes local save latency, not remote
   transfer completion. The upload hold does not suppress permissions, conflict
   checks, durable commits, or cache protection.
6. **Explicit upload** releases the hold and observes uploaded state separately.
7. **Independent remote mutation** conditionally updates that same owned identity
   through Google, outside the Engine; its request counters are separate.
8. **Remote discovery** starts at acknowledged remote commit and waits for the
   new public content revision through the real background scheduler, without
   requesting Browse/Sync now. Target: **30,000 ms**. It does not open the file or
   wait for transfer. Final mounted read separately verifies `0x52` bytes.
   Optional **bulk downloads** then verify all remaining ordinary files through
   FUSE, only when `--bulk-downloads` is explicitly supplied. They have their own
   timing/counters and cannot delay or contaminate earlier discovery targets.
9. **Unavailable/offline invalidation and restart** first injects a controlled
   adapter outage without changing system networking, retains known identity and
   requires an explained failed check; Work offline then refuses Sync now without
   advancing the successful check. Offline state and known entry survive isolated
   DB reopen.
10. Optional cleanup permanently deletes only benchmark-created ordinary files
    after current parent/type/revision validation. **All remote folders remain**,
    including empty folders, per ADR-0005.

## Conditions and measurements

The harness requires explicit declarations for online, idle, unthrottled, load,
network (link type, latency/bandwidth, VPN/proxy/rate limit) and storage/power
conditions. Unknown is invalid, never silently equivalent to idle/online.
`conditions.json` records those declarations, CPU model/count, RAM, kernel/OS,
architecture, Rust/Cargo/FUSE/Python versions, source revision and initial load
average. `summary.json` records final load average. Operator declarations are
not proof of physical network availability or absence of other host activity;
review host load/network observations before treating a timing as valid.

`events.jsonl` records every counted operation (name, success, elapsed, no provider
body), phase elapsed time and totals, target and explicit outcome. Targets apply
**only** to online, idle, unthrottled declared conditions with no provider errors
or out-of-fixture changes during the measured phase. Any observed transport
failure, 429, server failure, permission/authorization denial, quota/rate-limit
403, active-load declaration, outage or unknown condition invalidates that
sample. Background user-log events outside the fixture are counted and invalidate
the sample; filtering them from the isolated namespace does not hide their HTTP
traffic. Offline checking is explicitly recorded `invalid-conditions`.

The harness additionally samples `/proc/stat`, load average and CPU/memory/I/O
pressure every second into `host-samples.json`. CPU deltas explicitly cover
`interval_start_unix` to `interval_end_unix`; qualification uses strict interval
overlap, not a sample timestamp plus one-second padding. All overlapping intervals
must cover the entire target and have CPU busy fraction at most 25%, one-minute
load at most half the logical CPUs (minimum one), and CPU pressure `some avg10`
at most 1%. Load and pressure use the worse of each interval's two endpoints.
Missing coverage is invalid. The summary records selected interval boundaries,
specific `host_invalid_reasons`, and the raw timing verdict before qualification.
Operator/provider invalidations remain binding even on an idle host.

A bounded 2.2-second settle follows downloads and precedes the independent
remote mutation, outside measured target latency. There is no settle after
acknowledged remote commit: all subsequent scheduler latency is measured. This
allows transfer load to drain, but does not assert idle or mask concurrent load;
overlapping busy intervals and lingering pressure still invalidate the sample.
These thresholds do not certify WAN availability. Phase logs are raw observations;
the host-qualified summary is the final timing classification. Process duration
uses only monotonic timestamps and includes Cargo startup/compilation.

For retained `/tmp/sj-perf-micro-20261203-a` evidence, local discovery completed
in 34.028446 ms and remote discovery in 2,227.76589 ms, both raw `within-target`
but host-invalid. Local discovery overlaps the CPU interval
`1796286135.7622669–1796286136.763614`; CPU pressure at its endpoints was
2.77% and 2.26%, above 1%. Remote discovery also overlaps the final interval
`1796286137.7646701–1796286138.4809976`, with 44.8521% CPU busy and pressure
2.26%/2.03%. Thus corrected overlap handling does not turn this run into an idle
pass. Another ticket build ran concurrently (orchestrator observation); the
recorded host contention is legitimate invalidation, not evidence to discard.

Counters distinguish:

- logical Drive-adapter operations (refresh/list/changes/inspect/upload/etc.);
- actual HTTP Drive requests and token requests, including multiple requests per
  logical operation and attempts made by the adapter;
- known in-memory HTTP request-body payload bytes, number of streaming request
  bodies, and consumed HTTP response-body payload bytes;
- successfully completed ordinary upload/download content bytes.

These are **not TLS/IP wire bytes**. Conditional streaming upload body bytes are
not included in known request-body bytes; completed content bytes provide their
successful size separately. Early discarded responses/unconsumed error bodies,
headers, transport retransmission and partial streaming-upload progress are not
wire-accounted. HTTP instrumentation is task-scoped: the wrapper scopes every
Google operation, including Engine-spawned work, independently. Concurrent
phase-boundary operations are attributed when they complete; the JSON operation
records expose that limitation. No retries are added. Request failures preserve
evidence and invalidate outcomes, not turn into artificial successes.

`process.log` and identity/owned-ID journals are private account metadata. Never
publish them without review/redaction. Credentials remain in Secret Service or
process memory, not JSON or command arguments. No source/control-state telemetry
fields are added and normal runs allocate no counter storage.

## Commands: orchestrator reruns

From the ticket checkout, use the shared existing target directory:

The harness uses the optimized release profile for performance observations;
its first invocation may build release dependencies. Build before the final live
measurement and allow host load/pressure to settle. Debug observations above are
preserved with their original profile and are not retroactively release results.

```sh
export CARGO_TARGET_DIR=/home/arsalan/Projects/syncjetty/target
cargo test --locked --test discovery_performance -- --nocapture
cargo test --locked --test discovery -- --nocapture
SYNCJETTY_TEST_FUSE=1 cargo test --locked --test discovery \
  mounted_content_edits_refresh_bytes_and_metadata_only_rename_and_move_retain_cached_bytes -- --exact --nocapture
```

Deterministic CLI/summary and interval regressions (no Cargo/FUSE/provider):

```sh
python3 scripts/test_discovery_benchmark.py
```

Controlled micro (requires accessible `/dev/fuse` and `fusermount3`; no credentials):

```sh
python3 scripts/discovery_benchmark.py --run /tmp/sj-perf-micro-20261203-b \
  --provider controlled-adapter --size micro --online yes --idle yes \
  --unthrottled yes --load idle --network 'controlled in-process adapter; no WAN' \
  --storage 'RECORD device/filesystem and power mode' --cleanup-ordinary-files
```

A declared-invalid micro exercises reports without poisoning user networking:

```sh
python3 scripts/discovery_benchmark.py --run /tmp/sj-perf-invalid-20261203-b \
  --provider controlled-adapter --size micro --online unknown --idle no \
  --unthrottled unknown --load active --network 'controlled; conditions invalid' \
  --storage 'RECORD device/filesystem and power mode'
```

Use a new private run directory if either rerun path already exists. Run these
serially with other builds/transfers stopped; never reinterpret an exit 4 as
idle. Inspect `summary.json` host reasons and retained interval samples. The
deterministic regression uses fixture clocks and child events at the external
Cargo seam, exercising the real CLI, host sampling and summary classification;
it is correctness coverage, not measured Engine/provider performance evidence.

### Retained authorized real-provider workflow

Read [durable local workflow](publisher-oauth.md#durable-local-workflow) first.
Use existing retained publisher provisioning/authorization; do not request new
credentials when that workflow already supports it. The designated account is
`syncjetty@gmail.com`. Explicit authorization for a **new disposable benchmark
root** is required; the CLI flag records that decision, never grants it.

The retained daemon must be running for a read-only public IPC identity snapshot.
Pause retained accounts in the actual TUI first, to avoid concurrent production
load. The benchmark refuses an unpaused/online retained account, missing recorded
original-account/upload gates, reconnect requirement or wrong designated account.
It reuses the retained keyring helper and publisher build values but creates a
**new private Engine DB and mount rooted at the newly created benchmark folder**.
It never commands the retained daemon or edits its database/settings/mounts. The
separate benchmark CLI does not use `live_acceptance step`, whose general-purpose
remote-write prohibition remains intact.

After controlled micro/safety checks, a live micro can establish provider
compatibility. Choose new private run paths for every invocation:

```sh
python3 scripts/discovery_benchmark.py --run /tmp/sj-perf-live-micro-UNIQUE \
  --provider real-provider --size micro --authorize-new-disposable-root \
  --online yes --idle yes --unthrottled yes --load idle \
  --network 'RECORD actual link, RTT, bandwidth, VPN/proxy/rate limiting' \
  --storage 'RECORD device/filesystem and power mode' --cleanup-ordinary-files
```

Final full fixture, **once** (default retained profile/publisher paths are reused;
pass `--profile PATH --publisher PATH` only if already provisioned elsewhere):

```sh
python3 scripts/discovery_benchmark.py --run /tmp/sj-perf-live-full-UNIQUE \
  --provider real-provider --size full --authorize-new-disposable-root \
  --online yes --idle yes --unthrottled yes --load idle \
  --network 'RECORD actual link, RTT, bandwidth, VPN/proxy/rate limiting' \
  --storage 'RECORD device/filesystem and power mode' \
  --timeout 10800
```

The full example retains all remote files and folders. Add
`--cleanup-ordinary-files` only with separate explicit permanent-delete permission;
creating or reading a disposable fixture does not grant cleanup permission.

Resume a completed, authorized fixture without provisioning another remote root:

```sh
python3 scripts/discovery_benchmark.py --run /tmp/sj-perf-resumed-UNIQUE \
  --provider real-provider --size full \
  --resume-fixture /tmp/sj-perf-reconcile-full-20261203-h \
  --online yes --idle yes --unthrottled yes --load idle \
  --network 'RECORD actual conditions' --storage 'RECORD actual conditions' \
  --timeout 900
```

The source must be stopped, unmounted, owner-private and nonsymlinked. Its
completed provisioning/metadata phases, identity and ownership journal are
validated and locked read-only. A new isolated Engine rediscovers the same root
and verifies the exact journaled inventory and metadata before one-file edits.
No old database/cache is copied, source evidence is not overwritten, and resume
rejects cleanup. This path does not authorize adopting arbitrary folders or
recreating missing fixture entries. Previously completed provisioning/upload
measurements stay in the source run, rather than being reported as new work.

CLI result `0` means both target samples completed under qualified conditions;
inspect the recorded timing outcomes. A valid target miss returns `2`, missing
completion `3`, and an invalid target sample `4`. These are not live evidence
unless `provider` is `real-provider`.
Provider/unmount/assertion/timeouts return failure and preserve all evidence;
never rerun a failed full fixture automatically. Each provisioning identity is
journaled before upload; partial fixture roots remain retained on failure. Cleanup
is only at successful scenario end when requested, not in panic/finally handlers.
Interrupted work is not permission for broad cleanup. Review `root-intent.json`
and `owned-identities.jsonl` before any separately authorized recovery operation;
never delete by name/prefix, recursively delete folders, or touch unrelated data.

## Candidate paths and remaining acceptance evidence

Static inspection identified depth-times-inventory traversal in descendant scope
classification, per-entry hash-map reconstruction for one-file metadata merge,
and whole-namespace index rebuilding on empty changes pages. These are reduced
without removing uncertainty, conflict, permission or durability checks. Candidate
measurable phases: deep-scope classification safety regression, one-file remote
discovery, idle checks, and full metadata activation. No before/after speedup is
claimed without measurements. Per-folder change cursors still make whole-account
checks issue repeated user-log requests; this is intentionally visible rather
than coalesced by weakening root/scope verification or deletion authority.

Captured evidence above now includes targeted Rust checks, controlled micro
real-FUSE outcomes, explicit invalid-condition outcomes, retained authorized
live micro and qualified full-inventory timings/counters, with recorded host and
network conditions. The main release acceptance still owns actual TUI/GTK and
provider-uncertainty/conflict/permission/cache-protection coverage; neither this
benchmark nor its fake proves those full surfaces passed. No bulk-throughput or
native-versus-rclone result is established.
