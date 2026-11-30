# Ticket #10 verification

## Observable contract

Shared folders have a separate TUI section (`h`) and a synthetic `Shared with you/` mount directory. Entries retain account-scoped Drive identities and real parents, including inaccessible owner parents. Enumeration does not add folders to My Drive or download ordinary contents. The mount-root section name is reserved; colliding My Drive entries are held for explicit rename.

Owners and current capabilities appear for the selected TUI entry. Known read-only ordinary files remain readable and reject writes/creates; writable ordinary files use existing durable local saves and conditional uploads. Pin controls remain a later workflow. Missing visibility is ambiguous, not confirmed deletion: cached bytes and pending work survive. Concurrent remote/local edits retain the existing persistent conflict hold.

## Regression corrections

- Live Google changes requests with `includeItemsFromAllDrives=true` but no `supportsAllDrives=true` returned HTTP 403, reason `supportsTeamDrivesRequired`. The otherwise identical read-only request with support enabled returned HTTP 200. The adapter now sends both parameters.
- V3 listing carries owner/access metadata while V2 validator inspection does not. Downloaded write baselines now compare identity/content metadata, exact version and exact content revision without requiring presentation metadata equality. The mounted regression strips inspection access and disables subsequent inspections before saving.
- Connectivity-only discovery holds pause remote reconciliation, not durable local editing of cached files. The mounted regression induces failed discovery, saves and rereads exact local bytes, verifies unchanged remote bytes, then recovers and verifies uploaded contents. Explicit permission denials and conflict holds still reject writes.
- Actual PTY coverage includes nested shared navigation, per-account breadcrumbs, owners, read-only advice and selected entries at 10×80. Shortened advice fits that compact viewport. Account connection waits for public discovery to settle rather than sending controls during loading.

## Verification commands

```sh
cargo check --all-targets --locked
SYNCJETTY_TEST_FUSE=1 cargo test --locked --lib --test shared_folders --test discovery --test streamed --test uploads --test name_conflicts --test native_documents --test tui --test engine --test ipc --test authorization --test acceptance_runner -- --test-threads=1
```

The selected targets exercise changed provider requests, public engine state, real FUSE file operations, actual PTY controls, IPC and strict acceptance-evidence decoding. They are scoped checks, not the whole repository suite. Controlled adapters do not establish live Google sharing or revocation.

## Review boundaries

Standards and Spec were reviewed independently against the ticket, relevant ADRs and reviewer checklist. Both reviewers identified the baseline mismatch; Spec also identified overbroad offline local-write rejection. Both corrections received static follow-up with no outstanding findings. Execution evidence remains separate from that source review.

Credential publication/cancellation ordering is unchanged. Existing large-inventory IPC coverage remains applicable, but owner-rich shared inventories have not received a separate scale test. No new provider mutation protocol is introduced; conditional validators and commit routes are reused. Desktop browser consent is human-driven in Zen, not automated Chrome acceptance.

## Observed results

- Final scoped command: **94 Rust tests passed, 0 failed**, including the acceptance-runner wrapper. Real FUSE and both PTY scenarios ran with `SYNCJETTY_TEST_FUSE=1`; none of those scenarios was skipped. `cargo check --all-targets --locked` passed. The shared fixture emits an unused `Cloud::add` warning.
- Authorized read-only Google probes: minimal file listing, shared-folder listing and root metadata returned HTTP 200. The exact changes request returned HTTP 403 before `supportsAllDrives=true` and HTTP 200 with it. These probes establish request compatibility, not writable/read-only/revoked shared-fixture acceptance.
- Real authorized shared fixtures passed with `arsalan.na.bs@gmail.com` as owner and the mounted `syncjetty@gmail.com` account as recipient. The owner remained unactivated/unmounted. Explicit authorization covered creating two disposable folders, sharing as Reader/Editor, editing fixture bytes, revoking only the Editor share, and permanently deleting only those folders.
- Shared enumeration exposed both folder IDs, owners and distinct capabilities without downloading fixture contents or adding them to recipient My Drive. Reader mounted reads matched independently known binary bytes; writes raised permission denial and independently fetched remote bytes remained unchanged. Editor mounted saves reached `Uploaded` and independently fetched Google bytes matched exactly.
- Revoking the Editor folder permission and saving through the known mounted path retained exact acknowledged local bytes. Refresh preserved pending upload state, did not queue fixture deletion, and independent owner-side reads still returned the previously uploaded bytes. Both newly created remote folders were permanently deleted afterward; unrelated contents were untouched. Pending local work and metadata remain retained, not discarded by fixture cleanup.
- Executed a temporary Python probe against public IPC, the real FUSE mount and authorized Drive API calls. Final private evidence: `issue10-live-1796038974081175597/{fixture-results.json,revoked-status.json}` under the retained session's `evidence/`. All five assertions passed: listing without download, Reader exact bytes/denied write, Editor exact remote bytes, revoked-access pending/remote preservation, and remote fixture cleanup. The throwaway probe was removed after execution; both isolated services were stopped.
- Earlier live attempts are retained as failures, not overwritten: one Editor save exceeded the initial 25-second observation deadline; another run passed Reader checks but could not enter Editor browsing before a discovery deadline. A cleanup timeout was resolved against its exact recorded disposable folder (deleted or already absent). The final run used explicit public `SyncNow` and bounded 90-second observations; no application code changed between these runs. Automatic upload latency under a large retained discovery inventory was not measured.
- Consent: direct public `Connect` opened Zen (user-confirmed). Google initially denied the second account with `403 access_denied`; after the publisher added the test user, authorization succeeded and persisted the second identity. Prior separate-terminal timeouts did not establish that Connect was triggered. This is Testing-mode authorization, not production OAuth verification or release readiness.
- GitHub's initial Rust check failed in the shared PTY test immediately after enlarging the terminal: My Drive navigation was not observed. The test now waits for the enlarged shared-root breadcrumb before sending the toggle key, so resize output and prior Backspace processing are observed before the next action. This changes the test's synchronization, not application navigation or its expected result.
