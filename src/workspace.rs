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
    Legacy { account_id: Option<String>, problem: LegacyProblem },
    Files { account_id: String, folder_id: String, offset: usize, browse: bool, more: bool },
    FileAction { account_id: String, entry_id: String, operation: FileOperation },
    Quit,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FileOperation { Open, Reveal, ResolveShortcut, Pin, Unpin }

const FILE_PAGE_SIZE: usize = 50;

#[derive(Serialize)]
struct Files<'a> {
    identity: &'a Identity,
    folder_id: &'a str,
    location: String,
    state: crate::Discovery,
    incomplete: bool,
    has_provider_page: bool,
    replay_pending: bool,
    last_success: Option<u64>,
    offset: usize,
    total_discovered: usize,
    entries: Vec<FileItem<'a>>,
    work_offline: bool,
    needs_reconnect: bool,
    mounted: bool,
    hold: Option<String>,
    notice: Option<&'a str>,
}

#[derive(Serialize)]
struct FileItem<'a> {
    entry: &'a crate::Entry,
    location: String,
    access: &'static str,
    offline: String,
    hold: Option<String>,
    shortcut_error: Option<&'a str>,
    membership_available: Option<bool>,
}

fn folder_location(account: &Account, folder_id: &str) -> String {
    let mut current = folder_id;
    let mut parts = Vec::new();
    let mut visited = std::collections::HashSet::new();
    loop {
        if current == account.identity.root_id { parts.push("My Drive".to_owned()); break; }
        if current == crate::SHARED_FOLDER_ID { parts.push("Shared with you".to_owned()); break; }
        if current == crate::SHARED_DRIVES_ROOT { parts.push("Shared Drives".to_owned()); break; }
        if let Some(drive) = account.shared_drives.iter().find(|drive| drive.id == current) {
            parts.push(drive.name.clone()); parts.push("Shared Drives".to_owned()); break;
        }
        if !visited.insert(current) { parts.push("Unknown location (metadata cycle)".to_owned()); break; }
        let parent = account.listings.iter().find_map(|listing| listing.entries.iter().find(|entry| entry.id == current).map(|entry| (listing, entry)));
        let Some((listing, entry)) = parent else { parts.push(format!("Undiscovered folder [{current}]")); break; };
        parts.push(entry.name.clone()); current = &listing.folder_id;
    }
    parts.reverse(); parts.join(" / ")
}

fn storage_hold(account: &Account, entry_id: &str) -> Option<String> {
    crate::engine::discovery::scope_held(account, entry_id).then(|| {
        account.discovery_holds.get(entry_id).cloned().unwrap_or_else(||
            "Storage access or discovery is uncertain; last-known rows and local contents retained. Refresh discovery or restore permissions/membership.".into())
    })
}

impl<'a> Files<'a> {
    fn project(snapshot: &'a Snapshot, account_id: &str, folder_id: &'a str, offset: usize) -> Result<Self> {
        let account = snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Account is no longer connected")?;
        let listing = account.listings.iter().find(|listing| listing.folder_id == folder_id);
        ensure!(folder_id == account.identity.root_id || folder_id == crate::SHARED_FOLDER_ID || folder_id == crate::SHARED_DRIVES_ROOT || account.shared_drives.iter().any(|drive| drive.id == folder_id) || account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).any(|entry| entry.id == folder_id && entry.is_folder()), "Folder not discovered in this account");
        let location = folder_location(account, folder_id);
        let hold = storage_hold(account, folder_id);
        let total_discovered = listing.map_or(0, |listing| listing.entries.len());
        let offset = offset.min(total_discovered.saturating_sub(1) / FILE_PAGE_SIZE * FILE_PAGE_SIZE);
        let entries = listing.into_iter().flat_map(|listing| &listing.entries).skip(offset).take(FILE_PAGE_SIZE).map(|entry| {
            let inherited_hold = hold.clone().or_else(|| storage_hold(account, &entry.id));
            let name_hold = listing.and_then(|listing| account.entry_hold(listing, entry));
            let entry_hold = match (inherited_hold, name_hold) {
                (Some(storage), Some(name)) => Some(format!("{storage}; {name}")),
                (storage, name) => storage.or(name),
            };
            let pin = account.pins.iter().find(|pin| pin.entry_id == entry.id);
            let download = account.downloads.iter().find(|download| download.entry_id == entry.id && download.version == entry.version);
            let pending_upload = account.uploads.iter().any(|upload| upload.entry_id == entry.id && upload.state != UploadState::Uploaded);
            let offline = if entry_hold.is_some() { "Access held; retained local contents do not prove current offline availability".into() }
                else if entry.native_kind().is_some() { "Browser-only; no offline document editing".into() }
                else if entry.mime_type.starts_with("application/vnd.google-apps.") && !entry.is_folder() && !entry.is_shortcut() { "Unsupported Google-native contents".into() }
                else if let Some(pin) = pin { match &pin.state {
                    PinState::Available { .. } => "Pinned: available offline".into(),
                    PinState::Queued => "Pin queued; not yet available offline".into(),
                    PinState::Downloading { bytes, total } => format!("Pin downloading: {bytes} / {total} bytes; not yet fully available offline"),
                    PinState::Error(reason) => format!("Pin exception: {reason}"),
                } } else if pending_upload { "Durable local save; available offline".into() }
                else if let Some(download) = download { match &download.state {
                    ContentState::Cached { .. } => "Downloaded; available offline until evicted".into(),
                    ContentState::Downloading => "Downloading; not yet available offline".into(),
                    ContentState::Failed(reason) => format!("Download failed: {reason}"),
                    _ => "Cloud-only; online on-demand access required".into(),
                } } else if entry.is_folder() { "Folder metadata only; contents not guaranteed offline".into() }
                else if entry.is_shortcut() { "Shortcut target availability is account-scoped; resolve before pinning".into() }
                else { "Cloud-only; online on-demand access required".into() };
            let offline = if let Some(progress) = pin.and_then(|pin| pin.progress.as_ref()).filter(|_| entry_hold.is_none()) {
                format!("{offline}; {} tracked descendants; discovery {}; exceptions: {}", progress.entries.len(), if progress.discovery_complete { "complete" } else { "partial" }, progress.exceptions.iter().map(|exception| format!("{}: {}", exception.entry_id, exception.reason)).take(20).collect::<Vec<_>>().join("; "))
            } else { offline };
            let offline = if pending_upload { format!("{offline}; pending upload") } else { offline };
            FileItem { entry, location: format!("{location} / {}", entry.name),
                access: if entry_hold.is_some() { "Access held" } else { match &entry.access { Some(access) if access.can_edit => "Writable", Some(_) => "Read-only", None => "Access unknown" } },
                offline, hold: entry_hold,
                shortcut_error: account.shortcut_errors.get(&entry.id).map(String::as_str),
                membership_available: crate::engine::shared_drives::containing_drive(account, &entry.id).map(|drive| drive.available && account.shared_drive_error.is_none()),
            }
        }).collect();
        let state = match (listing.map_or(crate::Discovery::NotStarted, |listing| listing.state.clone()), &hold) {
            (crate::Discovery::Complete, Some(reason)) => crate::Discovery::Failed(reason.clone()),
            (state, _) => state,
        };
        Ok(Self { identity: &account.identity, folder_id, location, state,
            incomplete: hold.is_some() || listing.is_some_and(|listing| listing.incomplete), has_provider_page: listing.is_some_and(|listing| listing.next_page.is_some()),
            replay_pending: listing.is_some_and(|listing| listing.replay_pending), last_success: listing.and_then(|listing| listing.last_success),
            offset, total_discovered, entries,
            work_offline: account.work_offline, needs_reconnect: account.needs_reconnect, mounted: matches!(account.mount, MountState::Mounted),
            hold,
            notice: snapshot.notice.as_deref().filter(|notice| notice.contains(&format!("account {account_id}"))),
        })
    }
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

#[derive(Serialize)]
struct Success<T> { ok: T }
#[derive(Serialize)]
struct Failure { error: String }

async fn dispatch(client: &Client, request: Request, startup_attempted: &mut bool) -> Result<Vec<u8>> {
    match request {
        Request::Status => {
            let snapshot = if !*startup_attempted {
                *startup_attempted = true;
                client.ensure_running().await?
            } else {
                client.request(Command::Snapshot).await?
            };
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot) })?)
        }
        Request::Files { account_id, folder_id, offset, browse, more } => {
            ensure!(offset % FILE_PAGE_SIZE == 0, "Invalid inventory page offset");
            let snapshot = client.request(if browse { Command::Browse { account_id: account_id.clone(), folder_id: folder_id.clone(), more } } else { Command::Snapshot }).await?;
            Ok(serde_json::to_vec(&Success { ok: Files::project(&snapshot, &account_id, &folder_id, offset)? })?)
        }
        Request::FileAction { account_id, entry_id, operation } => {
            let snapshot = client.request(Command::Snapshot).await?;
            let account = snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Account is no longer connected")?;
            let entry = account.listings.iter().flat_map(|listing| &listing.entries).find(|entry| entry.id == entry_id).context("Item not discovered in this account")?;
            let acknowledgement = match operation {
                FileOperation::Pin => Some(format!("Pin intent accepted for {} [{entry_id}] in account {} [{account_id}]; offline availability is reported separately.", entry.name, account.identity.email)),
                FileOperation::Unpin => Some(format!("Unpin accepted for {} [{entry_id}] in account {} [{account_id}]; cloud contents and pending local work retained; cached contents may remain.", entry.name, account.identity.email)),
                _ => None,
            };
            let command = match operation {
                FileOperation::Open => Command::Open { account_id, entry_id },
                FileOperation::Reveal => Command::Reveal { account_id, entry_id },
                FileOperation::ResolveShortcut => { ensure!(entry.is_shortcut(), "Not a Drive shortcut"); Command::ResolveShortcut { account_id, entry_id } },
                FileOperation::Pin | FileOperation::Unpin => {
                    let pinned = matches!(operation, FileOperation::Pin);
                    if entry.is_shortcut() { Command::PinShortcut { account_id, entry_id, pinned } } else { Command::PinFile { account_id, entry_id, pinned } }
                }
            };
            let snapshot = client.request(command).await?;
            Ok(serde_json::to_vec(&Success { ok: acknowledgement.or(snapshot.notice) })?)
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
