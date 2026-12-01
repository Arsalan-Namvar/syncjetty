# Ticket #12 verification

## Observable contract

`P` opens Pending work in the TUI. It includes accepted uploads and namespace intents, including locally hidden permanent deletions; each operation retains account/item identity, exact requested action, local state, error, and recovery instructions across restart. Up/Down selects and PgUp/PgDn scrolls. `s` uses the existing account SyncNow control; `r` reconnects account authorization, not item permissions; `C` opens conflicts; `o` toggles offline mode.

Known read-only saves fail before truncation or acceptance. Already-accepted work remains pending and locally durable when permission or visibility disappears. Permission-only validator changes can recover after current-state revalidation; changed bytes or incompatible placement remain conflicts. Retry uses the newly inspected strong validator, not a stale one. Missing identity is not proof of deletion or an invented two-version conflict. No Trash/access-removal substitute is used. Remote folder deletion remains held under ADR-0005, including after permission restoration; ordinary-file deletion remains automatic and permanent when authorized and nonconflicting.

## Deterministic acceptance

Commands, with `/dev/fuse` accessible and `fusermount3` installed:

```sh
cargo check --all-targets --locked
SYNCJETTY_TEST_FUSE=1 cargo test --locked \
  --test permissions --test namespace --test namespace_mount \
  --test conflicts --test discovery --test shared_folders --test tui
SYNCJETTY_TEST_FUSE=1 cargo test --locked --test uploads --test shared_drives
```

The permission tests drive public Engine commands and snapshots, a simulated external Drive adapter, and real mounted ordinary-file saves. My Drive, shared folders, and Shared Drives cover read-only rejection/restoration, accepted-save permission failure/reopen/recovery, denied rename/move/delete recovery, incompatible content/placement changes, destination add-permission restoration, and unrelated work progress. Accepted upload visibility loss is retained across reopen without inventing a conflict; account authorization loss instead requests reconnection. Remote-folder deletion retains a concurrently arriving child. Assertions compare exact binary local/remote contents, identities, durable requested intent, and absence of destructive remote effects.

The actual PTY/FUSE pending-work scenario covers write and permanent-delete failures, keyboard retry while blocked, restart retention, selection/scrolling at an 8×60 viewport, restored permissions, confirmed remote bytes/deletion effects, and cleared pending state. Existing conflict PTY coverage remains separate; the permission scenario does not itself navigate a newly created concurrent-edit conflict through resolution. Long Unicode names in the new panel are not newly exercised. Reopen cases in `permissions` use orderly shutdown; existing upload tests separately cover acknowledged saves and active uploads across process death.

Before correction, the new read-only restoration case failed its next writable open with EACCES because an older inspected denial remained cached. Online writes now re-inspect that cached capability after discovery permits the action. The existing mounted namespace test also used a changed tag with unchanged checksum metadata to represent edited bytes; its external adapter now publishes the changed checksum/size. Folder expectations follow ADR-0005 rather than simulated recursive deletion.

## Authorized live shared-folder acceptance

The user explicitly authorized a new disposable folder owned by the second retained personal account, shared with the Syncjetty test account, role changes, and fixture cleanup. No Workspace Shared Drive was available. A private temporary probe used retained Secret Service credentials without printing tokens, the live provider API, public Unix-socket Engine controls, and the real mounted filesystem. It was removed after execution; evidence remains under the retained live session's `evidence/issue12-permissions/` directory, not in this checkout.

Observed actions/results:

- Editor → offline accepted binary save → Reader → online: upload failed visibly, exact accepted local bytes survived, and Drive retained its original bytes (`blocked.json`).
- Stop/rebuild/start the owned daemon, read the pending file while offline, restore Editor, SyncNow: exact bytes survived restart and were confirmed on Drive (`recovered.json`).
- Discover a Reader-only ordinary file and open with truncation: EACCES, original bytes retained, no accepted upload.
- Queue rename while writable/offline, change to Reader, resume: exact rename intent stayed pending and remote name stayed unchanged; restore Editor and sync: requested rename completed (`rename-blocked.json`).
- Editor attempts permanent deletion of the owner's ordinary file: pending permission failure; owner observed `trashed=false` and the original parent retained (`delete-blocked.json`). No Trash or access-removal fallback.
- Accept another save, downgrade to Reader, observe failed upload, independently edit the remote bytes, restore Editor and sync: persistent conflict retained exact local bytes and exact independently edited Drive bytes (`concurrent.json`).
- Delete only the newly authorized disposable fixture with its owner; stop the owned daemon (`cleanup.json`). Retained pending/conflict records are not silently discarded after fixture cleanup.

Probe execution used create, recover, namespace, concurrent, and cleanup phases. The first browsing attempts encountered retained TUI discovery activity; after stopping the owned TUI, bounded polling/SyncNow reached the required public state. Those harness attempts are not claimed as acceptance passes.

## Review and limitations

Standards and Spec were reviewed independently; neither found an actionable patch-introduced defect. The checklist's credential-publication cancellation and large-response framing paths are unchanged. Mutation routes retain existing conditional provider semantics; these live results do not prove universal provider guarantees.

A pre-existing intermittent Shared Drive conflict-resolution read failure was observed at `tests/shared_drives.rs:436` (EIO after KeepLocal). It reproduced in an independently built pristine HEAD archive: 8 passed, 1 failed. Later scoped runs passed all 9 Shared Drive tests. This is not a ticket #12 regression, and passing reruns do not establish that the existing race is fixed. One parallel upload run also observed a shutdown-timeout assertion; a later scoped upload run passed all 26 tests. Existing shared-fixture dead-code warnings remain.

Live Workspace Shared Drive acceptance is unavailable, not passed. Live account authorization/visibility revocation and live cross-folder move recovery were not rerun here; deterministic cases exercise those distinctions and moves. No full repository suite, desktop tray/settings acceptance, or benchmark was run; verification is scoped to the changed behavior and its callers.
