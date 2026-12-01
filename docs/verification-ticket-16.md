# Ticket #16 verification

## Scope

Drive shortcuts resolve in the originating account through the public engine controls, streamed mount, and TUI. Namespace changes retain the shortcut identity; file reads and offline availability use the target identity. Local symbolic links remain unsupported.

## Automated checks

Final source checks exited 0:

```sh
cargo check --all-targets --locked
cargo test --locked --lib
cargo test --locked --test shortcuts --test shortcut_deletion_conflicts -- --nocapture
cargo test --locked --test shared_drives --test shared_folders --test accounts --test authorization -- --nocapture
cargo test --locked --test namespace_mount --test streamed --test native_documents --test namespace --test uploads --test discovery --test engine --test tui --test name_conflicts --test conflicts -- --nocapture
cargo test --locked --test ipc --test acceptance_runner -- --nocapture
```

Results: 73 library/provider tests; 13 shortcut tests; 19 account/shared-storage tests; 103 affected caller tests; one IPC test and one acceptance-runner test passed. FUSE was available; these commands did not set `SYNCJETTY_SKIP_FUSE`. No full suite was run. Existing unused fixture-helper warnings remain.

The shortcut regressions exercise exact target bytes, two-account refusal, shared folders and nested Shared Drive targets, chain and ancestor cycles, target loss, local `symlink` and `cp -a` rejection, durable pinning and newly arriving descendants, offline edits/restart, latest uploaded bytes on offline reopening, and shortcut-only rename/move/delete effects. Deletion-conflict regressions cover stale reviews, weak validators, permission denial, ambiguous completion, interrupted restoration, and target preservation. Actual PTY checks cover folder navigation, pinning, native-document children, long Unicode breadcrumbs in a constrained viewport, both deletion choices, and disabled approval at 10×72 before restoring the complete review.

Local HTTP provider tests exercise production request paths, account-scoped resource keys, shortcut metadata preservation, strong v2 entity-tag preconditions, target drift, and namespace mutations that never operate on target content. These are controlled-provider evidence, not Google's server-side behavior.

Earlier checks exposed and corrected missing Shared Drive scope before membership discovery, an unprepared offline destination in a fixture, and a clipped deletion-confirmation warning. An IPC failure under concurrent verification passed in isolation and again in the final transport run. A Shared Drive conflict read returned `EIO` during concurrent checks; the isolated scenario and two subsequent file runs passed. Neither intermittent failure is claimed to have a diagnosed root cause.

## Authorized Google fixtures

Two retained personal accounts used 16 newly created, explicitly authorized disposable identities. Private evidence is retained under `~/.local/state/syncjetty-live/run/evidence/issue16-shortcuts/`, including `summary.json`, protocol observations, public IPC responses, fixture ledger, provenance, effect checks, and cleanup confirmation. Credentials and private provider identities are not committed.

Observed actions and results:

- Read each account's own mounted shortcut: exact 40-byte binary payload including NUL and FF; pin and offline reads succeeded in both accounts.
- Read a target accessible only in the other connected account: public resolution and mount access failed despite a successful owner-account read.
- Traverse a permitted shared-folder shortcut: child matched the exact 38-byte payload.
- Create an ancestor-folder shortcut cycle permitted by Google: public resolution and mounted traversal rejected it with `ELOOP`.
- Delete a previously cached target: public resolution and mounted read failed rather than serving stale contents.
- Attempt local `ln` and `cp -a`: unsupported symbolic-link creation was rejected; no copy destination appeared.
- Rename and move through the mount, request sync, and independently inspect Google: the same shortcut ID acquired the requested name and parent. Target bytes, name, and parent remained unchanged.
- Unlink through the mount, request sync, and independently inspect Google: shortcut eventually returned HTTP 404; the original target retained exact bytes, name, and parent.
- Open the actual TUI: shortcut-specific footer rendered.
- Rebuild the final checkout, restart, and read offline: durable pin and exact same-account target bytes survived.

The worker captured 39 public IPC exchanges. Initial tested binary SHA-256: `1ef709b2750cc749ebdf28ff5d4a6b47cb3bd2b2348ad1c2ed753e3e4990d491`. Final rebuilt/restarted smoke binary SHA-256: `5f704e71bff1b698242c088fdbec9eff92621ddfd15bf8603887b334d26a98f6`. Full provider mutation acceptance used the initial binary; final smoke included the subsequent compact warning and Shared Drive ancestry corrections.

The daemon was stopped before independent cleanup. Fourteen remaining fixture identities were removed; two had already been deleted by acceptance actions. Independent GETs confirmed all 16 absent (404), and no owned session processes remained. Disposable helpers were removed.

## Limits and review risks

- No Workspace account was available: live Shared Drive shortcut behavior remains untested. Controlled mounted and HTTP regressions cover Shared Drive handling; they do not substitute for Workspace acceptance.
- No live native-document/browser/default-application fixture was exercised. Controlled FUSE/PTY native-target checks passed.
- Live TUI Enter navigation rendering was inconclusive; only the shortcut footer is claimed as observed. Controlled PTY navigation passed.
- Retained inventory delayed namespace work beyond initial 25-second rename and 120-second unlink waits. Independent observations later established rename/move/delete completion on the first account. An extra second-account rename remained durably queued and unattempted before authorized fixture cleanup; its exact journal was preserved, not reported as uploaded.
- Initial harness readiness failed because its per-status subprocess cap was 0.2 seconds while a 1,021,561-byte status needed 0.372 seconds. Direct public IPC and both mounts worked; final startup passed. This was recorded as a harness anomaly, not hidden as provider success.

Standards and Spec were reviewed separately. No remaining evidence-backed blocking finding was identified in the final corrections. Repeated inventory lookup/publication remains a maintainability concern. Existing cancellation/account-isolation, concurrent discovery, conflict/durability, constrained-terminal, and large-inventory transport regressions were rerun as listed above. Provider validation distinguishes simulated precondition tests from the authorized live shortcut mutation observations.
