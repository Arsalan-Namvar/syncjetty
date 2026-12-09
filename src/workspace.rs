//! Narrow graphical transport: the daemon remains the only state/lifecycle authority.
use crate::{Account, CacheUsage, Command, ContentState, Identity, MountState, PinState, Snapshot, UploadState, ipc::Client};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{os::unix::process::CommandExt, process::Stdio};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};

const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_ERRORS: usize = 20;
const MAX_ERROR_BYTES: usize = 1024;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Status,
    Pending { account_id: String, offset: usize, selected: Option<PendingTarget>, exception_offset: usize },
    Recover { account_id: String, target: PendingTarget, operation: Recovery, reviewed: Option<crate::Entry>, value: Option<String> },
    Legacy { account_id: Option<String>, problem: LegacyProblem },
    Quit,
}

// These are the explicit targets implemented by settings::run_targeted. Other
// notification kinds merely fall through to status; they are not deep links.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyProblem { Account, Authentication, Conflict, Scope, Name }

impl LegacyProblem {
    fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account", Self::Authentication => "authentication",
            Self::Conflict => "conflict", Self::Scope => "scope", Self::Name => "name",
        }
    }
}

#[derive(Serialize)]
struct Health<'a> {
    accounts: Vec<HealthAccount<'a>>,
    authorizing: bool,
    notice: &'a Option<String>,
}

#[derive(Serialize)]
struct HealthAccount<'a> {
    identity: &'a Identity,
    activated: bool,
    mount: &'a MountState,
    mount_path: &'a std::path::Path,
    needs_reconnect: bool,
    paused: bool,
    work_offline: bool,
    checking: bool,
    last_successful_check: Option<u64>,
    check_error: &'a Option<String>,
    pending_uploads: usize,
    pending_conflicts: usize,
    held_operations: usize,
    errors: Vec<String>,
    cache_usage: &'a CacheUsage,
}

impl<'a> Health<'a> {
    fn project(snapshot: &'a Snapshot) -> Self {
        Self {
            accounts: snapshot.accounts.iter().map(|account| HealthAccount::project(account, snapshot)).collect(),
            authorizing: snapshot.authorizing,
            notice: &snapshot.notice,
        }
    }
}

fn add_error(errors: &mut Vec<String>, prefix: &str, reason: &str) {
    if errors.len() == MAX_ERRORS { return; }
    let mut error = String::with_capacity((prefix.len() + reason.len()).min(MAX_ERROR_BYTES));
    for part in [prefix, reason] {
        let remaining = MAX_ERROR_BYTES - error.len();
        let mut end = part.len().min(remaining);
        while !part.is_char_boundary(end) { end -= 1; }
        error.push_str(&part[..end]);
        if end < part.len() { break; }
    }
    if !errors.contains(&error) { errors.push(error); }
}

impl<'a> HealthAccount<'a> {
    fn project(account: &'a Account, snapshot: &'a Snapshot) -> Self {
        let mut errors = Vec::new();
        if let MountState::Failed(reason) = &account.mount { add_error(&mut errors, "Mount: ", reason); }
        if let Some(reason) = snapshot.drive_unmount_errors.get(&account.identity.id) { add_error(&mut errors, "Safe unmount: ", reason); }
        if let Some(reason) = &account.check_error { add_error(&mut errors, "Metadata check: ", reason); }
        if let Some(reason) = &account.shared_drive_error { add_error(&mut errors, "Shared Drives: ", reason); }
        if let Some(reason) = &snapshot.drive_presentation_error { add_error(&mut errors, "Desktop devices: ", reason); }
        for conflict in &account.conflicts { add_error(&mut errors, "Conflict: ", &conflict.reason); }
        for upload in &account.uploads {
            if let UploadState::Failed(reason) = &upload.state { add_error(&mut errors, "Upload: ", reason); }
        }
        for change in &account.namespace_changes {
            if let Some(reason) = &change.error { add_error(&mut errors, "Pending operation: ", reason); }
        }
        // Hash-map iteration order is deliberately irrelevant to the count.
        for reason in account.discovery_holds.values() { add_error(&mut errors, "Discovery held: ", reason); }
        let mut unsafe_names = 0;
        for listing in &account.listings {
            for entry in &listing.entries {
                if let Some(reason) = account.entry_name_problem(listing, entry) {
                    unsafe_names += 1;
                    add_error(&mut errors, "", reason);
                }
            }
        }
        for download in &account.downloads {
            if let ContentState::Failed(reason) = &download.state { add_error(&mut errors, "Download: ", reason); }
        }
        for pin in &account.pins {
            if let PinState::Error(reason) = &pin.state { add_error(&mut errors, "Offline availability: ", reason); }
            if let Some(progress) = &pin.progress {
                for exception in &progress.exceptions { add_error(&mut errors, "Offline exception: ", &exception.reason); }
            }
        }
        for reason in account.shortcut_errors.values() { add_error(&mut errors, "Shortcut: ", reason); }
        Self {
            identity: &account.identity, activated: account.activated, mount: &account.mount,
            mount_path: &account.mount_path, needs_reconnect: account.needs_reconnect,
            paused: account.paused, work_offline: account.work_offline, checking: account.checking,
            last_successful_check: account.last_successful_check, check_error: &account.check_error,
            pending_uploads: account.uploads.iter().filter(|upload| upload.state != UploadState::Uploaded).count(),
            pending_conflicts: account.conflicts.len(),
            // Records, not distinct files: namespace intents, held scopes and
            // unsafe exposed names. A held scope does not count every child.
            held_operations: account.namespace_changes.len() + account.discovery_holds.len() + unsafe_names,
            errors, cache_usage: &account.cache_usage,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PendingTarget { kind: String, id: String }

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Recovery { Retry, Permissions, RefreshFolder, Rename, Inspect, RetryPin, Unpin }

enum Work<'a> {
    Conflict(&'a crate::PendingConflict),
    Upload(&'a crate::PendingUpload),
    Namespace(&'a crate::PendingNamespace),
    Name(&'a crate::Listing, &'a crate::Entry),
    Scope(&'a String, &'a String),
    Pin(&'a crate::FilePin),
}

impl Work<'_> {
    fn identity(&self) -> (&'static str, &str) {
        match self {
            Self::Conflict(item) => ("conflict", &item.entry_id),
            Self::Upload(item) => ("upload", &item.entry_id),
            Self::Namespace(item) => ("namespace", &item.entry_id),
            Self::Name(_, item) => ("name", &item.id),
            Self::Scope(id, _) => ("scope", id),
            Self::Pin(item) => ("pin", &item.entry_id),
        }
    }
    fn matches(&self, target: &PendingTarget) -> bool {
        let (kind, id) = self.identity();
        target.kind == kind && target.id == id
    }
}

fn pending_work(account: &Account) -> impl Iterator<Item = Work<'_>> {
    let mut scopes: Vec<_> = account.discovery_holds.iter().collect();
    scopes.sort_unstable_by(|left, right| left.0.cmp(right.0));
    account.conflicts.iter().map(Work::Conflict)
        .chain(account.uploads.iter().map(Work::Upload))
        .chain(account.namespace_changes.iter().map(Work::Namespace))
        .chain(account.listings.iter().flat_map(move |listing| listing.entries.iter()
            .filter(move |entry| account.entry_hold(listing, entry).is_some()).map(move |entry| Work::Name(listing, entry))))
        .chain(scopes.into_iter().map(|(id, reason)| Work::Scope(id, reason)))
        .chain(account.pins.iter().map(Work::Pin))
}

fn pending_entry<'a>(account: &'a Account, id: &str) -> Option<&'a crate::Entry> {
    account.uploads.iter().find(|item| item.entry_id == id).map(|item| &item.entry)
        .or_else(|| account.namespace_changes.iter().find(|item| item.entry_id == id).map(|item| &item.original))
        .or_else(|| account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.cached_entries)
            .chain(&account.shortcut_targets).chain(account.remote_files.iter().map(|file| &file.entry)).find(|item| item.id == id))
}

fn pending_path(account: &Account, entry: &crate::Entry) -> String {
    let mut names = vec![entry.name.as_str()];
    let mut parent = entry.parents.first().map(String::as_str);
    let mut visited = std::collections::HashSet::new();
    while let Some(id) = parent {
        if id == account.identity.root_id { names.push("My Drive"); break; }
        if !visited.insert(id) { names.push("[cyclic parent metadata]"); break; }
        let Some(item) = pending_entry(account, id) else { names.push(id); break; };
        names.push(&item.name); parent = item.parents.first().map(String::as_str);
    }
    names.reverse(); names.join(" / ")
}

#[derive(Serialize)]
struct PendingItem<'a> {
    target: PendingTarget,
    title: String,
    path: String,
    requested: String,
    state: String,
    retained: String,
    explanation: String,
    actions: Vec<&'static str>,
    entry: Option<&'a crate::Entry>,
    exceptions: Vec<&'a crate::PinException>,
    exception_count: usize,
}

fn pending_item<'a>(account: &'a Account, work: Work<'a>, exception_offset: usize) -> PendingItem<'a> {
    let (kind, id) = work.identity();
    let entry = match &work {
        Work::Name(_, entry) => Some(*entry),
        _ => pending_entry(account, id),
    };
    let mut item = PendingItem {
        target: PendingTarget { kind: kind.into(), id: id.into() },
        title: entry.map_or_else(|| id.to_owned(), |entry| entry.name.clone()),
        path: entry.map_or_else(|| "Metadata unavailable; retained identity is authoritative".into(), |entry| pending_path(account, entry)),
        requested: String::new(), state: "Held".into(), retained: String::new(), explanation: String::new(),
        actions: vec![], entry, exceptions: vec![], exception_count: 0,
    };
    match work {
        Work::Conflict(conflict) => {
            item.requested = "Explicit conflict review".into();
            item.state = "Conflict".into();
            item.retained = "Local pending contents and saved resolution journals remain protected. Inspect versions in the existing conflict controls; navigation applies no choice.".into();
            item.explanation = conflict.reason.clone(); item.actions.push("conflict");
        }
        Work::Upload(upload) => {
            item.requested = "Upload local contents".into();
            item.state = match &upload.state { UploadState::Pending => "Waiting", UploadState::Uploading => "Uploading", UploadState::Uploaded => "Completed", UploadState::Failed(_) => "Failed" }.into();
            item.retained = format!("Local generation {}; committed generation {}; remote identity: {}. Acknowledged saves are durable locally, not cloud completion.", upload.generation, upload.committed_generation, upload.remote_id.as_deref().unwrap_or("not yet assigned"));
            item.explanation = match &upload.state { UploadState::Failed(reason) => reason.clone(), UploadState::Uploaded => "The engine reports this upload completed. This does not imply other work completed.".into(), _ => "Waiting for engine-confirmed cloud completion. Pause and Work offline remain independent policies.".into() };
            if upload.state != UploadState::Uploaded && !account.conflicts.iter().any(|conflict| conflict.entry_id == upload.entry_id) { item.actions.push("retry"); }
        }
        Work::Namespace(change) => {
            item.requested = change.desired.as_ref().map_or_else(|| "Permanent deletion requested".into(), |entry| format!("Rename/move to {:?}; parents: {}", entry.name, entry.parents.join(", ")));
            item.retained = "Durable local namespace intent and original identity remain saved until engine-confirmed completion. This is not cache eviction.".into();
            item.explanation = change.error.clone().unwrap_or_else(|| "Awaiting synchronization; not cloud completion".into());
            let folder_hold = change.original.is_folder() && change.desired.is_none() && change.baseline.is_some();
            if folder_hold { item.explanation.push_str("\nRemote folder deletion is unsupported and remains held, even for an empty folder. A local-intent or conflict review cannot authorize deletion of unseen children. No bypass action is available."); }
            else if account.conflicts.iter().any(|conflict| conflict.entry_id == change.entry_id) { item.actions.push("conflict"); }
            else { item.actions.push("retry"); }
            if change.error.is_some() { item.state = "Failed / held".into(); }
        }
        Work::Name(listing, entry) => {
            item.requested = "Repair remote naming / inspect permitted contents".into();
            item.explanation = account.entry_hold(listing, entry).unwrap_or_default();
            item.retained = format!("Remote ID retained; version {}; parents: {}. No silent local name mapping. Rename revalidates owner permission and siblings and never overwrites. Inspection is a separate copy, not upload or naming repair.", entry.version.as_deref().unwrap_or("unknown"), entry.parents.join(", "));
            item.actions.extend(["permissions", "refresh_folder", "rename"]);
            if !entry.is_folder() && entry.native_kind().is_none() { item.actions.push("inspect"); }
        }
        Work::Scope(_, reason) => {
            item.requested = "Revalidate held discovery scope".into(); item.explanation = reason.clone();
            item.retained = "Last-known metadata and pending work remain retained. Unavailable discovery is not evidence of deletion.".into(); item.actions.push("retry");
        }
        Work::Pin(pin) => {
            item.requested = "Retain offline availability".into();
            item.state = match &pin.state { PinState::Queued => "Queued".into(), PinState::Downloading { bytes, total } => format!("Downloading {bytes}/{total} bytes"), PinState::Available { bytes } => format!("Available offline — {bytes} bytes"), PinState::Error(_) => "Failed / retained pin".into() };
            item.explanation = match &pin.state { PinState::Error(reason) => reason.clone(), _ => "Offline intent is distinct from upload completion. Folder intent includes future discovered ordinary-file descendants; incomplete discovery or exceptions prevent full availability.".into() };
            item.retained = "Retained pin identity remains manageable without current metadata or download permission. Removing offline intent permits eviction only; it never deletes cloud content or pending uploads. Shortcut recovery uses only this account, not another account's credentials.".into();
            if let Some(progress) = &pin.progress {
                item.exception_count = progress.exceptions.len();
                item.exceptions = progress.exceptions.iter().skip(exception_offset).take(40).collect();
                item.retained.push_str(&format!("\nDiscovery complete: {}; ordinary files retained in progress: {}; exceptions: {}.", progress.discovery_complete, progress.entries.len(), progress.exceptions.len()));
            }
            let discovered = account.listings.iter().flat_map(|listing| &listing.entries)
                .chain(&account.shortcut_targets).find(|entry| entry.id == pin.entry_id);
            let hidden = account.namespace_changes.iter().any(|change| change.entry_id == pin.entry_id && change.desired.is_none());
            if !hidden && discovered.is_some_and(|entry| {
                (entry.is_folder() || entry.is_shortcut() || !entry.mime_type.starts_with("application/vnd.google-apps."))
                    && (!account.pinned_shortcuts.contains(&pin.entry_id) || entry.is_shortcut())
            }) {
                item.actions.push("retry_pin");
            }
            item.actions.push("unpin");
        }
    }
    item
}

#[derive(Serialize)]
struct PendingPage<'a> { identity: &'a Identity, offline: bool, paused: bool, needs_reconnect: bool, total: usize, offset: usize, rows: Vec<PendingItem<'a>>, selected: Option<PendingItem<'a>>, notice: &'a Option<String> }

fn pending_page<'a>(account: &'a Account, snapshot: &'a Snapshot, offset: usize, selected: Option<&PendingTarget>, exception_offset: usize) -> PendingPage<'a> {
    let total = pending_work(account).count();
    let offset = offset.min(total.saturating_sub(1) / 40 * 40);
    let rows = pending_work(account).skip(offset).take(40).map(|work| pending_item(account, work, 0)).collect();
    let selected = selected.and_then(|target| pending_work(account).find(|work| work.matches(target))).map(|work| pending_item(account, work, exception_offset));
    PendingPage { identity: &account.identity, offline: account.work_offline, paused: account.paused, needs_reconnect: account.needs_reconnect, total, offset, rows, selected, notice: &snapshot.notice }
}

fn recovery_command(account: &Account, target: &PendingTarget, operation: Recovery, reviewed: Option<crate::Entry>, value: Option<String>) -> Result<Command> {
    let work = pending_work(account).find(|work| work.matches(target)).context("Pending item changed or is no longer present; refresh before acting")?;
    let supported = pending_item(account, work, 0);
    let action = match operation { Recovery::Retry => "retry", Recovery::Permissions => "permissions", Recovery::RefreshFolder => "refresh_folder", Recovery::Rename => "rename", Recovery::Inspect => "inspect", Recovery::RetryPin => "retry_pin", Recovery::Unpin => "unpin" };
    ensure!(supported.actions.contains(&action), "This action is not supported for the current pending state; review it again");
    let account_id = account.identity.id.clone(); let entry_id = target.id.clone();
    Ok(match operation {
        Recovery::Retry => Command::SyncNow { account_id },
        Recovery::Permissions => Command::ReviewName { account_id, entry_id },
        Recovery::RefreshFolder => {
            let listing = account.listings.iter().find(|listing| listing.entries.iter().any(|entry| entry.id == target.id)).context("Naming listing unavailable")?;
            Command::Browse { account_id, folder_id: listing.folder_id.clone(), more: listing.next_page.is_some() || listing.replay_pending }
        }
        Recovery::Rename => Command::RenameRemote { account_id, entry_id, reviewed: reviewed.context("Review the current remote metadata before renaming")?, name: value.context("Enter a new remote name")? },
        Recovery::Inspect => Command::InspectName { account_id, entry_id, reviewed: reviewed.context("Review the current remote metadata before inspection")?, destination: value.context("Enter a new absolute inspection-copy path")?.into() },
        Recovery::RetryPin | Recovery::Unpin => {
            let pinned = matches!(operation, Recovery::RetryPin);
            if account.pinned_shortcuts.contains(&target.id) { Command::PinShortcut { account_id, entry_id, pinned } }
            else { Command::PinFile { account_id, entry_id, pinned } }
        }
    })
}

#[derive(Serialize)]
struct Success<T> { ok: T }
#[derive(Serialize)]
struct Failure { error: String }

async fn dispatch(client: &Client, request: Request, startup_attempted: &mut bool) -> Result<Vec<u8>> {
    match request {
        Request::Pending { account_id, offset, selected, exception_offset } => {
            let snapshot = client.request(Command::Snapshot).await?;
            let account = snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Selected account is disconnected; retained view is stale")?;
            Ok(serde_json::to_vec(&Success { ok: pending_page(account, &snapshot, offset, selected.as_ref(), exception_offset) })?)
        }
        Request::Recover { account_id, target, operation, reviewed, value } => {
            let snapshot = client.request(Command::Snapshot).await?;
            let account = snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Selected account is disconnected; no action was taken")?;
            let command = recovery_command(account, &target, operation, reviewed, value)?;
            let snapshot = client.request(command).await?;
            Ok(serde_json::to_vec(&Success { ok: &snapshot.notice })?)
        }
        Request::Status => {
            let snapshot = if !*startup_attempted {
                *startup_attempted = true;
                client.ensure_running().await?
            } else {
                client.request(Command::Snapshot).await?
            };
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot) })?)
        }
        Request::Legacy { account_id, problem } => {
            ensure!(account_id.is_some() || matches!(problem, LegacyProblem::Account), "An account target is required for this legacy problem");
            if let Some(id) = &account_id {
                let snapshot = client.request(Command::Snapshot).await?;
                ensure!(snapshot.accounts.iter().any(|account| account.identity.id == *id), "Account is no longer connected; no account was changed");
            }
            let mut command = std::process::Command::new(std::env::current_exe()?);
            command.arg("settings");
            if let Some(id) = account_id { command.arg("--account").arg(id).arg("--problem").arg(problem.as_str()); }
            let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit())
                .process_group(0).spawn().context("Launch legacy graphical settings")?;
            // Settings is a separate lifetime owner, never a bridge-owned child.
            std::thread::spawn(move || { let _ = child.wait(); });
            Ok(serde_json::to_vec(&Success { ok: () })?)
        }
        Request::Quit => {
            // Lifecycle framing waits for the real safe-stop acknowledgement;
            // refusal is returned and leaves this bridge available for retry.
            client.request(Command::Quit).await?;
            Ok(serde_json::to_vec(&Success { ok: () })?)
        }
    }
}

enum Line { End, Request, TooLong }

async fn read_line(reader: &mut (impl AsyncBufRead + Unpin), line: &mut Vec<u8>) -> Result<Line> {
    line.clear();
    let mut oversized = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if oversized { Line::TooLong } else if line.is_empty() { Line::End } else { Line::Request });
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let bytes = newline.unwrap_or(available.len());
        if !oversized {
            if line.len() + bytes > MAX_REQUEST_BYTES { oversized = true; line.clear(); }
            else { line.extend_from_slice(&available[..bytes]); }
        }
        reader.consume(bytes + usize::from(newline.is_some()));
        if newline.is_some() { return Ok(if oversized { Line::TooLong } else { Line::Request }); }
    }
}

/// One allowlisted request and response per line; malformed/failed requests do
/// not terminate the session. Oversized lines are drained without buffering.
pub async fn bridge(client: Client) -> Result<()> {
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut output = tokio::io::stdout();
    let mut line = Vec::new();
    // Start-or-attach only once. Subsequent loss is a real connection error,
    // never an empty account list or a silently restarted daemon.
    let mut startup_attempted = false;
    loop {
        let result = match read_line(&mut reader, &mut line).await? {
            Line::End => return Ok(()),
            Line::TooLong => Err(anyhow::anyhow!("Workspace request exceeds {MAX_REQUEST_BYTES} bytes")),
            Line::Request => match serde_json::from_slice::<Request>(&line) {
                Ok(request) => dispatch(&client, request, &mut startup_attempted).await,
                Err(error) => Err(error).context("Invalid workspace request"),
            },
        };
        let response = match result {
            Ok(response) => response,
            Err(error) => serde_json::to_vec(&Failure { error: format!("{error:#}") })?,
        };
        output.write_all(&response).await?;
        output.write_all(b"\n").await?;
        output.flush().await?;
    }
}

/// Explicit staged graphical entry. Default settings/tray/notification routing
/// remains unchanged until the coordinated migration cutover.
pub fn launch() -> Result<()> {
    let engine = std::env::current_exe().context("Locate the Syncjetty engine")?;
    let bundle = engine.parent().context("Locate installed graphical bundle")?
        .join("syncjetty-workspace/syncjetty-workspace");
    let error = std::process::Command::new(&bundle).arg("--engine").arg(&engine).exec();
    Err(error).with_context(|| format!("Launch graphical workspace at {}. Install the graphical bundle alongside syncjetty; for source development follow README's explicit frontend launch command", bundle.display()))
}
