# Publisher OAuth provisioning

Streamed storage exposes only each connected account's My Drive: its root and items whose real parent ancestry reaches that root, regardless of ownership or sharing permissions. Actual capabilities govern writes; read-only ordinary contents remain readable and pinnable. Workspace Shared Drives and the separate Shared with you section are unsupported, not deferred features. Supported same-account shortcuts require proven My Drive placement at every target in a chain; confirmed external shortcuts are omitted, while unresolved ancestry withholds target access and reports an incomplete scope check rather than evidence of deletion. Native Google documents remain browser links, not offline-editable documents. See the [current capabilities and controls](../README.md) and [My Drive-only decision](adr/0006-my-drive-only-storage-scope.md).

## Publisher prerequisites (not end-user setup)

1. Use a publisher-controlled Google Cloud project. Enable Drive API. Configure the application's branding, support contact, verified domains, privacy policy, and terms as required by Google.
2. Create an OAuth client of type **Desktop app**, with loopback IP redirects. Do not create a web-client secret flow or use the deprecated out-of-band redirect.
3. Request `https://www.googleapis.com/auth/drive` for metadata, ordinary-file reads, file/folder creates and updates, and explicit remote renaming. Existing metadata-only or `drive.readonly` authorizations must explicitly reconnect and consent to the broader scope; refresh cannot upgrade an old grant. Existing metadata and cached contents are retained on authorization failure. Review the current [Drive scope classifications and verification requirements](https://developers.google.com/workspace/drive/api/guides/api-specific-auth). This is not the narrow per-file `drive.file` scope. Complete applicable restricted-scope verification/security assessment and production publishing before distributing an unattended release. Do not represent a Testing-mode authorization as production verification.
4. Build the distributed binary with the publisher's desktop client configuration:

   ```sh
   SYNCJETTY_GOOGLE_CLIENT_ID='publisher-client-id.apps.googleusercontent.com' \
   SYNCJETTY_GOOGLE_CLIENT_SECRET='publisher-desktop-client-secret' \
   cargo build --release --locked
   ```

   These are build-time values, not user configuration files. Desktop clients are public clients: the embedded client secret is not confidential. PKCE S256, fresh state, a random loopback port, and a system browser protect the authorization flow. Never embed user refresh tokens in a build.
5. For Arch installation, `makepkg -si` also accepts those two build variables or automatically loads your existing owner-private `${XDG_CONFIG_HOME:-~/.config}/syncjetty/publisher.json` from the durable local workflow below. Explicit variables take precedence and must include both values. Missing or invalid provisioning stops the package build before compiling the engine. A direct `cargo build` without these values still produces a runnable development binary that cannot authorize. There is no fake client ID or plaintext credential fallback. Distribute only the provisioned binary and user service, never private provisioning files or user tokens.

Google documents desktop authorization in [OAuth for native applications](https://developers.google.com/identity/protocols/oauth2/native-app), and refresh-token limitations in [OAuth expiration](https://developers.google.com/identity/protocols/oauth2#expiration). External projects in Testing commonly issue seven-day refresh tokens for scopes beyond basic identity. Production status does not promise tokens never expire: users and administrators can revoke access, quotas and inactivity can invalidate tokens, and reconnect must remain available.

## End-user runtime

Install `fuse3` (provides `fusermount3`), a Secret Service provider (for example GNOME Keyring or KeePassXC with Secret Service enabled), `libsecret` (`secret-tool`), and `xdg-utils`. The current user needs access to `/dev/fuse`. The desktop login must provide a session bus, unlocked keyring, and `XDG_RUNTIME_DIR`. Syncjetty sends refresh tokens to Secret Service through standard input, never process arguments, SQLite, control responses, or logs. Keyring failure blocks account completion rather than falling back to plaintext.

Run `syncjetty` or `syncjetty tui`. The TUI starts the background engine if necessary. Closing the TUI leaves the engine running. Optionally install `packaging/syncjetty.service` into the user's systemd unit directory and run:

```sh
systemctl --user daemon-reload
systemctl --user enable --now syncjetty.service
```

The engine uses a private runtime directory/socket and a private state directory under `$XDG_STATE_HOME/syncjetty` (default `~/.local/state/syncjetty`). Metadata, mount approval, and download status are stored in SQLite with FULL synchronous WAL commits; private content storage sits beside the database. Credentials belong to the desktop keyring. `syncjetty status` reads the same public control/state interface as the TUI. `U` requests safe unmount. Stop the engine with `systemctl --user stop syncjetty.service` when systemd-managed, or SIGTERM when manually launched; busy-file unmount refusal keeps the daemon running rather than forcing it.

## Activation and discovery

Authorize in the system browser, then review account identity, a dedicated empty absolute directory, streamed My Drive, per-account evictable cache budget (default 10 GiB), and the permanent-deletion warning. The engine creates a missing dedicated directory; it never adopts populated storage. Populated paths, symlink paths, overlapping account locations, and missing acknowledgement are rejected. Mounting revalidates the approved directory identity. Each of up to four accounts retains independent credentials and storage. Real My Drive folders named Shared Drives or Shared with you follow ordinary naming rules, not synthetic-root reservations.

Browse folder children by stable Drive ID; names are labels, not identities. TUI pagination remains explicit; filesystem listing completes pagination before exposing safe names. Loading, partial, failed, and complete discovery are distinct from an empty successful listing. Partial pages and last-known entries persist across restart. Uncertain disappearance or unresolved ancestry never authorizes deletion. Discovery, change processing, search and its open/reveal/pin actions, native-document opening, downloads, uploads and recursive pins obey the same My Drive boundary; inspected ancestors do not become browsable roots. Opening an ordinary file verifies its Drive version and complete bytes before publishing a reusable cached copy; failed partial downloads are never served. Native Google documents open as validated browser links rather than exported contents. Supported shortcut management changes the shortcut, never its target; cycles remain explicit and another account's credentials are never borrowed.

Ordinary refresh and background checks resume durable changes cursors instead of relisting completed folders. Initial discovery captures its cursor before enumeration and replays concurrent changes. Metadata-only renames and moves retain reusable contents when Drive supplies a content checksum. The TUI shows the last fully successful check and durable pause reasons; incomplete/failed checks do not advance freshness. Confirmed remote trash removes clean streamed entries permanently, while bare removal events, inaccessible roots, and missing permissions preserve local data. Permanent remote disappearance returning only 404 remains ambiguous. A local pending upload versus a remote edit or confirmed deletion stays a persistent pending conflict; unrelated safe work continues.

### Durable saves and upload holds

Create ordinary files and folders and edit ordinary files using normal filesystem applications in the approved mount. Known Drive permission denial rejects a create or write rather than pretending it succeeded. An acknowledged save persists local contents and pending upload metadata before returning success; it does not wait for Google or establish cloud completion. Keep the private state directory intact: it may contain the only copy of pending work. Clean unpinned downloads are evictable within the configured cache budget; pinned contents, pending uploads and conflicts are protected outside it. Later unresolved placement or an item leaving My Drive does not discard accepted work or authorize remote deletion.

The TUI and `syncjetty status` distinguish pending, uploading, uploaded, and failed work from downloads. Only confirmed remote completion establishes uploaded state; a newer local save remains pending. Network interruption, expired authorization, and permission loss after an acknowledged save leave that work preserved across daemon restarts. Reconnect explicitly when the authorization needs the broader Drive scope.

If the remote version, placement, identity, or permissions cannot safely match the saved baseline, the item is held instead of overwriting remote data. Local contents remain preserved, and unrelated safe uploads may continue. Review conflicts in the TUI with `C`; a hold or failed upload never means the local change reached Drive. Do not delete retained state to clear a hold, and do not assume a held item will automatically overwrite or rename the remote item. Settings offers read-only pending status; use the TUI for conflict recovery.

### Work offline and recover

Press `o` in the TUI to toggle Work offline for the selected account; shared status exposes the durable `work_offline` setting. Last-known verified directories remain visible, downloaded ordinary files remain readable/editable, and local file/folder creates queue with Pending upload state when prior permissions permit. Unknown permissions do not authorize writes. Uncached ordinary-file opens fail promptly with `ENETDOWN` (network unavailable), never fake empty contents. Google documents still require online browser access.

Work offline prevents subsequent provider requests; a request already started when the setting changes may finish. Turn online before browser reconnection. The setting is account-local and does not change system networking.

Returning online resumes discovery and reconciles pending work with current remote identities and validators rather than blindly replaying saved intentions. Concurrent incompatible edits remain durable pending conflicts. Interrupted downloads are not completed cache entries; unfinished uploads retain their reserved identity and acknowledged local bytes across restart. Authorization failure pauses affected network work and shows browser reconnection (`r`) without resetting the account. Offline mode and authorization pauses do not discard pending work.

For authorized acceptance, cache a disposable ordinary file, press `o`, verify its exact bytes through the real mount, edit/save it and observe Pending upload in the TUI; opening a different uncached file must promptly report network unavailable. Restart the owned daemon and verify the setting, directories and exact pending bytes. Return online and compare uploaded bytes independently; with separately authorized concurrent remote edits, verify a persistent conflict rather than overwrite. Revocation testing requires its separate permission gate. Controlled fault/PTY results are not live Google or desktop acceptance.

Browse folder children by stable Drive ID; names are labels, not identities. TUI pagination remains explicit; filesystem listing completes pagination before exposing safe names. Loading, partial, failed, and complete discovery are distinct from an empty successful listing. Duplicate sibling names and Linux-incompatible names remain visible as held entries. Press N for the selected item's name-resolution panel and current owner permissions, R to enter an explicit remote name, or D for an absolute inspection-copy destination. Enter confirms the input; Escape cancels. Inspection copies never overwrite existing files or symlinks and are published only after complete verified download and durable synchronization. Rename revalidates current item identity, revision, permission and sibling names, uses a conditional update, then rediscovers siblings before exposure. Failed or uncertain updates retain the previous durable hold until refresh. No local escaped/suffixed mapping chooses a duplicate winner. Remote writes require explicitly authorized disposable storage for live acceptance.

## Authorized live acceptance (human-controlled prerequisite)

Use only an explicitly authorized dedicated test account/storage. Do not borrow unrelated personal/shared data or create a developer project for the end user. Record the production project status without recording client secrets, authorization codes, access tokens, or refresh tokens.

- Launch the actual TUI in the supported desktop session and select Connect (or reconnect an existing read-only grant). Confirm the system browser displays the publisher identity and expected full Drive scope. Broader consent requires explicit authorization.
- Cancel in the browser and from the TUI; verify no new account activates. Repeat and approve consent.
- Review the returned account identity. Attempt activation using a populated directory and verify its exact contents remain intact. Then approve an empty dedicated directory and a chosen cache budget. Confirm the TUI reports a mounted drive, or an actionable mount failure.
- Browse a real paginated and nested folder. Confirm names/IDs against authorized Drive metadata, with no content downloads merely from listing and no remote mutations. Open one authorized ordinary test file through Enter and through normal filesystem reads; compare exact bytes to an independently known fixture. Observe the actual default application, not just an opener exit status. Repeat after restart to verify cache reuse. Never grant fixture upload/delete permission implicitly.
- Close/reopen the TUI, restart the daemon, and verify account, review settings, and known metadata remain. Confirm a subsequent browse refreshes unattended via the keyring.
- Revoke the application's access in Google account settings. Browse again: authorization failure must retain metadata and offer reconnection. Attempt reconnection using a different account; it must not replace the existing account's identity/state.
- Repeat after network interruption and interrupted enumeration. An error/incomplete state is not a successfully empty account. Do not infer deletion from absence.
- Only after separately authorizing uploads to a named disposable fixture, create a nested folder and ordinary file through the mount, then edit the file with independently known bytes. Record local save acknowledgement separately from pending/uploading/confirmed uploaded state. Compare bytes, account, parent and remote identity independently in Drive after confirmed completion. Reopen locally and restart the owned daemon to check retained bytes and pending state; use authorized network interruption to observe upload failure/recovery without discarding pending contents. Do not use real documents or infer write permission from read-only acceptance.
- With explicit permission to change that same disposable remote fixture concurrently, retain a local pending edit, independently edit the remote file, and attempt synchronization. Verify a visible persistent conflict hold, preserved local bytes, and unchanged independently edited remote bytes rather than a silent overwrite. Check that a separate safe disposable item can still upload. Conflict resolution requires separately reviewed explicit confirmation in the TUI. If permission-denial testing is separately authorized, verify known denial rejects new writes and later denial preserves already acknowledged pending work. Record each actual outcome; these instructions are not live verification or permission to mutate any account.

A controlled adapter/PTY test does not prove Google sign-in, Secret Service behavior on the user's desktop, production verification, or Wayland/X11 browser integration. Record these checks separately; do not mark them passed without running them.

### Fail-fast capture/assert/action runner

Use `python3 scripts/acceptance_step.py` for each next action in an already
authorized acceptance session. The runner does not launch a session, authorize an
account, or create remote fixtures. It captures the existing public `syncjetty
status` JSON, rejects authorization/discovery still in progress, compares the
entire snapshot to a reviewed checkpoint, and **only then** executes the explicit
next command. A named capture, assertion, or action failure exits nonzero;
subprocess stderr and failed-capture stdout are preserved. A checkpoint mismatch
prints the expected/current JSON diff. `Partial` and `Failed` are settled states,
not successful discovery: the checkpoint must explicitly expect the intended
condition. There is no polling, retry, ignored-field comparison, or automatic
checkpoint update. Investigate differences before continuing.

For example, with the actual TUI already running in a dedicated, explicitly
selected tmux pane, the following **Bash** sequence gates `n` on exact retained
state. Set `SYNCJETTY_BINARY` to the existing binary, `ACCEPTANCE_PANE` to that
test TUI's pane ID, and `CHECKPOINT` to a previously captured and independently
reviewed status JSON file. Do not target an unrelated terminal. To establish a
checkpoint, use `"$SYNCJETTY_BINARY" status > "$CHECKPOINT"` only at an intentional
settled checkpoint and review it before running the next action; never replace a
checkpoint merely to bypass a failed comparison.

```bash
set -euo pipefail
: "${SYNCJETTY_BINARY:?Select the existing test binary}"
: "${ACCEPTANCE_PANE:?Select the authorized test TUI pane}"
: "${CHECKPOINT:?Select the reviewed settled checkpoint JSON}"
python3 scripts/acceptance_step.py \
  --name 'retained pagination checkpoint before n' \
  --syncjetty "$SYNCJETTY_BINARY" --checkpoint "$CHECKPOINT" \
  -- tmux send-keys -t "$ACCEPTANCE_PANE" n
```

Keep capture, assertion, and action inside the runner; do not append an ungated
keystroke after a separate Python assertion. For multiple steps, use the same
fail-fast Bash handling and one named runner invocation per checkpoint/action.
The command after `--` is executed directly, not through a shell; if an action
itself needs Bash, it must also use `bash -euo pipefail`. A successful final shell
command alone is not evidence that earlier stages passed. Concurrent controllers
can invalidate a captured state; keep the acceptance TUI/session under one
controller while asserting and acting.

Exact focused verification command (from the repository root):

```bash
set -euo pipefail
cargo test --locked --test acceptance_runner -- --nocapture
```

This runs deterministic Python standard-library regressions for a changed
pagination token blocking a later `n`, a successful ordered sequence, unsettled
discovery rejection, and injected capture/action subprocess failures. It also
uses an isolated real daemon/public status control and the actual TUI in a PTY:
a failed checkpoint cannot send `q`; a matching checkpoint closes the TUI while
the daemon remains usable. No Google consent, credentials, user keyring, real
desktop, or live action is needed. This tooling does not prove live authorization
or discovery. All dedicated-account permission gates above apply to this slice;
the full `drive` scope does not itself grant permission for remote fixture
writes/deletes or additional authorization.

### Durable local workflow

Use `scripts/dev_live.py` for repeated local live tests with the designated
`syncjetty@gmail.com` account. This address identifies the expected test account;
it grants neither browser-consent permission nor remote write/delete permission.
The explicit permission gates and checkpoint rules in the canonical
[isolated-session commands](#isolated-resumable-live-sessions-37) below still apply.

The CLI is `python scripts/dev_live.py [--profile PATH] [--publisher PATH] COMMAND`.
Defaults are `${XDG_STATE_HOME:-~/.local/state}/syncjetty-live` for the profile and
`${XDG_CONFIG_HOME:-~/.config}/syncjetty/publisher.json` for publisher configuration.
The retained session is `PROFILE/run`; the published binary is
`PROFILE/bin/syncjetty`. Publisher configuration stays outside the session.

Provision once from an existing owner-private regular, nonsymlink env file:

```sh
python scripts/dev_live.py provision --from-env /private/path/publisher.env
python scripts/dev_live.py prepare
```

The importer accepts only literal shell assignments for
`SYNCJETTY_GOOGLE_CLIENT_ID` and `SYNCJETTY_GOOGLE_CLIENT_SECRET`, parsed with
`shlex`, never executed. It writes private JSON containing exactly those two keys.
Keep values in private files; never copy them into chat or enable shell tracing.
`prepare` builds the current checkout with the retained publisher configuration
in `PROFILE/target/<checkout-id>`, where the ID hashes the canonical checkout path.
It publishes the binary and private `PROFILE/bin/provenance.json`, recording that
checkout, its revision and dirty state at build start, and the binary's SHA-256.
Keep the checkout unchanged during preparation. The same provenance is retained
in the session and subsequent acceptance evidence. Start, capture, and action
commands reject a changed prepared binary; run `prepare` again before testing it.
Subsequent prepares retain session identity, isolated keyring namespace, gates,
evidence, and SQLite state without starting a daemon, requesting consent, or
granting permissions.

The My Drive-only change targets fresh local state, not migration of old development snapshots. Retained-session reuse and adoption below preserve session data but do not establish compatibility of an old database with the current product. Do not use them to silently repurpose old shared-scope state. For current-scope acceptance, explicitly initialize a separate new session as described below, leaving existing databases, cache contents, pending work and evidence intact. No automatic reset or cleanup is authorized. Scope removal does not mutate remote contents, permissions or Shared Drive memberships.

To retain an older isolated real-provider session instead of initializing a new
one, stop its owned processes with the existing harness, then adopt it once:

```sh
python scripts/live_acceptance.py --session /path/to/old-session stop --timeout 15
python scripts/dev_live.py adopt --session /path/to/old-session
python scripts/dev_live.py prepare
```

Adoption requires an absent destination and rejects running owned processes or
mounts beneath the source session. It moves, rather than copies, the session into
`PROFILE/run`, preserving its identity, keyring namespace, approvals, evidence,
and database while rewriting session paths and the keyring helper. Migration may
retain previously approved mount paths. If a path is missing or replaced, use the
TUI's `U` / `m` / `y` flow to reapprove the durable location shown by `prepare`;
mount errors call for mount review, not OAuth setup.

After prepare or adoption, forward existing harness operations through `run`:

```sh
python scripts/dev_live.py run show
python scripts/dev_live.py run start --timeout 15
python scripts/dev_live.py run capture --name retained
python scripts/dev_live.py run stop --timeout 15
```

`run` forwards the remaining arguments to `live_acceptance.py` with the retained
session path; use the canonical commands below for gates, reviewed checkpoints,
TUI navigation, and result recording, replacing
`python3 scripts/live_acceptance.py --session "$RUN"` with
`python scripts/dev_live.py run`. It requires prepare/adoption first and
never implicitly replaces retained state with a fresh session. Normal reuse
retains authorization; actual token expiry, revocation, or new scopes may still
require human consent. `prepare` links the actual existing relative
`WAYLAND_DISPLAY` socket into the private runtime so desktop access survives
isolation; it preserves the desktop session environment without Desktop settings
changes.

Startup failures report a safe category and the private evidence directory.
`evidence/startup.json` distinguishes schema rejection, nonzero status, transport
unavailability, and daemon exit. `evidence/daemon.log` retains at most 64 KiB of
redacted diagnostic categories from the latest daemon start; arbitrary text,
provider responses, and credential values are discarded. It is not a raw log.

For an intentionally fresh isolated session, explicitly use
`python scripts/live_acceptance.py --session /new/path init --binary /path/to/provisioned/syncjetty --kind real-provider`
as described below. This is separate from the default retained workflow.

### Isolated, resumable live sessions (#37)

`scripts/live_acceptance.py` is opt-in bookkeeping around the same fail-fast
runner, not a second stage executor. It never signs in, uploads, deletes, revokes,
changes network configuration, or controls the normal user service. Use an
existing publisher-provisioned binary and an explicitly authorized test account.
The commands below are entry points, **not a record of completed live acceptance**.

Create a short, new directory outside the checkout (Unix socket paths are bounded):

```bash
set -euo pipefail
: "${SYNCJETTY_BINARY:?Select the existing provisioned binary}"
RUN="/tmp/sj-acceptance-$(id -u)-$(date +%s)"
python3 scripts/live_acceptance.py --session "$RUN" init \
  --binary "$SYNCJETTY_BINARY" --kind real-provider
python3 scripts/live_acceptance.py --session "$RUN" start --timeout 15
CHECKPOINT=$(python3 scripts/live_acceptance.py --session "$RUN" capture --name initial)
python3 -m json.tool "$CHECKPOINT"
```

`init` exclusively creates a 0700 run directory, isolated XDG runtime/state roots,
private evidence, process bookkeeping, and a keyring helper. The helper forwards
only Syncjetty `secret-tool` lookup/store operations to the installed helper using
a unique `application=syncjetty-acceptance-<session-id>` attribute. Tokens stay in
Secret Service through standard input; the normal `application=syncjetty` records
are not replaced. A missing real helper still fails closed. No plaintext fallback,
new OAuth scope, service installation, or desktop-wide fault injection is added.
Choose `--kind controlled-adapter` only for controlled executable observations;
provenance is declared, not inferred from account count.

Before interacting with the actual TUI, explicitly record permission (approval is
not a passed test). Only do this after obtaining the person's actual authorization:

```bash
python3 scripts/live_acceptance.py --session "$RUN" gate original-account approved
python3 scripts/live_acceptance.py --session "$RUN" gate browser-consent approved
python3 scripts/live_acceptance.py --session "$RUN" tui --name original-consent \
  --checkpoint "$CHECKPOINT" --timeout 300
```

This opens the **actual TUI in the current terminal** after an exact checkpoint
assertion. Navigate it, observe browser identity/scope, cancellation, account review,
and browsing, then use `q` to return before the deadline. There is no saved terminal
transcript: browser URLs, codes, and credentials must not enter artifacts. Record
the observed result separately. Before second-account consent, revocation, manual
upload, or cleanup, record the corresponding gate: `second-account`, `revocation`,
`upload`, or `cleanup`. Use `--requires second-account` (or another gate, repeatable)
on `tui`/`step` for that case. Human navigation is not permission enforcement:
do not perform a gated operation merely because the terminal is open. Decline with
`gate second-account declined`, or record `untested`; retained metadata survives.

Capture and independently review a new checkpoint after each intentional settled
state. `capture --name LABEL` retains raw public JSON even when its settled-state
assertion fails. To await a **specific reviewed** public state, use a finite wait:

```bash
python3 scripts/live_acceptance.py --session "$RUN" wait --name expected-discovery \
  --checkpoint "$CHECKPOINT" --timeout 15
python3 scripts/live_acceptance.py --session "$RUN" restart --name retained-after-restart \
  --checkpoint "$CHECKPOINT" --timeout 15
```

`wait` captures timestamped observations until the reviewed stable snapshot matches,
or fails within the deadline; it does not equate `Partial`/`Failed` with success.
`restart` requires a recorded owned daemon. The existing runner captures immediately
before the stop/start and immediately after readiness, comparing against both the
reviewed checkpoint and the adjacent pre-restart observation. Stable comparison
sorts accounts/listings/entries by ID and ignores only transient top-level `notice`
and listing `last_success`; identity, review settings, entries, states, continuation
tokens, changes baseline (`change_cursor`), `incomplete`, and `replay_pending` remain
significant. This is a public-state restart comparison, **not a SQLite inspection**.

For explicit control commands, `step --name LABEL --checkpoint FILE --timeout 15
-- COMMAND ARG...` reuses capture/assert/action with an exact comparison. It is
not a shell: select only the authorized test TUI pane/control yourself. Actions
inherit isolated XDG/keyring settings; existing external processes do not. Do not
use this interface to automate remote upload/deletion or consent. Only one
controller may operate a session; a session lock rejects simultaneous commands.
The interactive TUI holds that lock, so close it before another harness command.

Every failure blocks later start/capture/wait/TUI/action/restart commands across
CLI invocations. `show`, permission/result recording, and `stop` remain available:

```bash
python3 scripts/live_acceptance.py --session "$RUN" show
# Inspect the failed comparison and original raw evidence before choosing:
python3 scripts/live_acceptance.py --session "$RUN" handle --disposition investigated
# Or explicitly classify it: --disposition harness-anomaly / untested
python3 scripts/live_acceptance.py --session "$RUN" stop --timeout 15
```

Handling never overwrites a checkpoint or deletes a failed observation. Do not
replace a checkpoint just to pass a comparison. Record observed results with
`record --name LABEL --kind real-provider --outcome passed` (or `failed`/`untested`).
Use `controlled-adapter`, `user-reported`, and `harness-anomaly` for those distinct
evidence types. Labels must be short non-secret identifiers, never URLs/codes/tokens.
Process exit or a permission approval alone does not establish a live result.

Resume by reusing **the same `--session "$RUN"` path**, not by running `init` again.
`show` retains run identity, binary path, permission decisions, evidence paths,
failure handling, and PID/start-time handles. `stop` checks ownership, start time,
and the session marker and signals only recorded owned processes through Linux
pidfds. It does not kill by executable name, stop systemd services, or erase
metadata. After `stop`, `start` resumes retained metadata; restart checks need an
already running recorded daemon. Keep the binary and checkout paths available.
On an interactive timeout the harness restores terminal settings and leaves the
alternate screen. Noninteractive action timeouts kill the owned process group,
including ordinary shell descendants; do not daemonize/detach commands from it.


#### Disposable fixture inventory

After approving the `upload` gate, generate local empty files in a new path:

```bash
python3 scripts/live_acceptance.py --session "$RUN" gate upload approved
python3 scripts/acceptance_fixture.py create --directory "$RUN/fixture"
```

The manifest describes exactly 1,001 direct files (`file-0001.txt` through
`file-1001.txt`) plus `nested/nested.txt` and `nested/deeper/deep.txt`. The root has
1,002 children including `nested`; nested has two, deeper has one. There are 1,003
files and three folders including the root. **The human uploads `fixture/files/`
to an authorized disposable Drive folder**, preserving that tree; no harness
command uploads anything. Browse root and nested folders in the actual TUI.
Google may return short pages: continue `n` only while observed state/token says
more remains, not based on page length. Capture the final reviewed public state:

```bash
SNAPSHOT=$(python3 scripts/live_acceptance.py --session "$RUN" capture --name fixture-complete)
python3 scripts/live_acceptance.py --session "$RUN" step --name verify-fixture \
  --checkpoint "$SNAPSHOT" --requires upload --timeout 15 \
  -- python3 scripts/acceptance_fixture.py verify --directory "$RUN/fixture" \
     --snapshot "$SNAPSHOT" --account "$ACCOUNT_ID" --folder "$FIXTURE_FOLDER_ID"
```

Use this session-gated command, not a standalone verifier, during live acceptance:
a failed inventory comparison is retained as a failed action and blocks later
session actions until explicitly handled. The standalone fixture CLI is useful
for deterministic/offline checks but cannot latch a session on its own.

Verification requires exact expected names/counts/types/parents, globally distinct
Drive IDs, and complete root/nested listings with no continuation token,
incompleteness, or pending replay. Retained stale entries fail exact verification;
absence is not permission to delete. A fixture check alone does not prove TUI
navigation: record the actual navigation observation separately.

#### Evidence, cleanup, and verification limits

Keep the private run directory outside Git. Default artifacts contain public
metadata (including Drive IDs, listing tokens and changes baselines, **not OAuth
tokens**), stage labels, timestamps, and result metadata. Treat them as private
account data; review/redact before sharing. Arbitrary subprocess output, malformed
status output, action arguments, authorization URLs/codes/tokens, and credential
files are not logged in evidence mode. The original runner's no-evidence mode
still inherits stdout/stderr for backward compatibility; do not use it for secret
bearing actions. Do not enable shell tracing around credentials.

Fixtures, metadata, failure evidence, and test authorization are retained until
explicit cleanup permission. Stop the owned processes first. With the `cleanup`
gate approved, the human may delete only the disposable remote fixture in Drive,
revoke only the authorized test grant in Google settings, remove this session's
keyring records using its recorded `keyring_application` and account IDs, and remove
the local run directory after deciding what private evidence to retain. A Google
grant can span sessions/accounts; verify its identity before revocation. Never
clear all Syncjetty/keyring records. Declined cleanup stays untested and retained.
No cleanup runs automatically, including after failure or resume.

Exact deterministic verification (no Google credentials, keyring, desktop service,
or consent required):

```bash
set -euo pipefail
cargo test --locked --test acceptance_runner -- --nocapture
```

This includes the runner's real isolated-daemon/actual-TUI PTY checks plus CLI
regressions for finite failure, private resume, owned restart/stop, keyring
namespacing, exact fixture identities, and a failed checkpoint blocking later
actions. It is not authorized live acceptance. The retrospective evidence for
#2 remains uncertain: an earlier stale-checkpoint comparison differed; a later
immediately adjacent public-snapshot/SQLite/restart comparison passed, and tool
output anomalies complicated interpretation. Neither observation is erased or
promoted to proof of a product defect by this harness.
