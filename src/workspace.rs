//! Narrow graphical transport: the daemon remains the only state/lifecycle authority.
use crate::{Account, AuthorizationOperation, AuthorizationOutcome, CacheUsage, Command, ContentState, Identity, MountState, PinState, Snapshot, UploadState, ipc::Client};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::process::Stdio;
use glib::{self, variant::ToVariant};
use std::{collections::HashMap, io::Write, path::PathBuf};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};

const MAX_REQUEST_BYTES: usize = 16 * 1024;
const MAX_ERRORS: usize = 20;
const MAX_ERROR_BYTES: usize = 1024;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Status,
    SetCacheBudget { account_id: String, cache_bytes: String },
    CleanCache { account_id: String },
    Pending { account_id: String, offset: usize, selected: Option<PendingTarget>, exception_offset: usize },
    Recover { account_id: String, target: PendingTarget, operation: Recovery, reviewed: Option<crate::Entry>, value: Option<String> },
    ReviewTypedConflict { account_id: String, entry_id: String },
    ResolveTypedConflict { account_id: String, entry_id: String, review: TypedReview, choice: String },
    ReviewConflict { account_id: String, entry_id: String },
    ResolveConflict { account_id: String, entry_id: String, review: crate::ConflictReview, choice: crate::ConflictChoice },
    ReviewDisconnect { account_id: String },
    ExportDisconnect { account_id: String, review: String, destination: std::path::PathBuf },
    Disconnect { account_id: String, review: String },
    ReserveSetup,
    Connect { operation_id: String },
    CancelSetup { operation_id: String },
    Activate { account_id: String, mount_path: std::path::PathBuf, cache_value: String, cache_unit: CacheUnit, accept_deletion: bool },
    Preferences,
    Startup,
    SetStartup { enabled: bool },
    SavePreferences { choices: Choices },
    SetPaused { account_id: String, paused: bool },
    SetOffline { account_id: String, offline: bool },
    SyncNow { account_id: String },
    Reconnect { account_id: String },
    CancelReconnect { account_id: String, operation_id: String },
    Mount { account_id: String },
    Unmount { account_id: String },
    OpenStorage { account_id: String },
    Files { account_id: String, folder_id: String, offset: usize, browse: bool, more: bool },
    Search { account_id: Option<String>, query: String, offset: usize },
    FileAction { account_id: String, entry_id: String, operation: FileOperation },
    Quit,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FileOperation { Open, Reveal, ResolveShortcut, Pin, Unpin }

const FILE_PAGE_SIZE: usize = 50;

#[derive(Serialize)]
struct SearchPage {
    accounts: Vec<SearchAccount>,
    entries: Vec<SearchItem>,
    offset: usize,
    total: usize,
    notice: Option<String>,
}

#[derive(Serialize)]
struct SearchAccount {
    account_id: String, email: String, status: String,
    discovery_scopes: Vec<SearchDiscovery>, total_scopes: usize,
}

#[derive(Serialize)]
struct SearchDiscovery {
    location: String, state: crate::Discovery, incomplete: bool,
    last_success: Option<u64>,
}

#[derive(Serialize)]
struct SearchItem {
    account_id: String, account_email: String, entry_id: String, name: String,
    location: String, kind: String, status: String,
    can_open: bool, can_reveal: bool, can_pin: bool, pinned: bool, shortcut: bool,
}

impl SearchPage {
    fn project(snapshot: &Snapshot, query: &str, offset: usize) -> Self {
        // Reuse the engine's case-insensitive discovered-filename semantics.
        // Only this bounded page crosses the helper/renderer boundary.
        let results = snapshot.search_filenames(query);
        let total = results.entries.len();
        let offset = offset.min(total.saturating_sub(1) / FILE_PAGE_SIZE * FILE_PAGE_SIZE);
        Self {
            accounts: results.accounts.into_iter().map(|coverage| {
                let account = snapshot.accounts.iter().find(|account| account.identity.id == coverage.account_id).expect("Search coverage belongs to snapshot account");
                SearchAccount {
                    account_id: coverage.account_id, email: coverage.email, status: coverage.status,
                    total_scopes: account.listings.len(),
                    discovery_scopes: account.listings.iter().take(MAX_ERRORS).map(|listing| SearchDiscovery {
                        location: folder_location(account, &listing.folder_id), state: listing.state.clone(),
                        incomplete: listing.incomplete || listing.replay_pending || listing.next_page.is_some(),
                        last_success: listing.last_success,
                    }).collect(),
                }
            }).collect(),
            entries: results.entries.into_iter().skip(offset).take(FILE_PAGE_SIZE).map(|item| SearchItem {
                account_id: item.account_id, account_email: item.account_email, entry_id: item.entry_id,
                name: item.name, location: item.location, kind: item.kind, status: item.status,
                can_open: item.can_open, can_reveal: item.can_reveal, can_pin: item.can_pin,
                pinned: item.pinned, shortcut: item.shortcut,
            }).collect(),
            offset, total, notice: snapshot.notice.clone(),
        }
    }
}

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
    pin: Option<OfflinePin>,
    hold: Option<String>,
    shortcut_error: Option<&'a str>,
}

#[derive(Serialize)]
struct OfflinePin {
    state: &'static str,
    reason: Option<String>,
    available_files: usize,
    total_files: usize,
    downloaded_bytes: u64,
    discovery_complete: bool,
    exception_count: usize,
}

impl OfflinePin {
    fn project(pin: &crate::FilePin, entry: &crate::Entry, held: bool) -> Self {
        let (mut available_files, mut total_files, mut downloaded_bytes) = (0, 0, 0u64);
        let tree = entry.is_folder() || entry.is_shortcut();
        let discovery_complete = pin.progress.as_ref().map_or(!tree, |progress| progress.discovery_complete) && !held;
        let mut count = |state: &PinState| {
            total_files += 1;
            match state {
                PinState::Available { bytes } => { available_files += 1; downloaded_bytes = downloaded_bytes.saturating_add(*bytes); }
                PinState::Downloading { bytes, .. } => downloaded_bytes = downloaded_bytes.saturating_add(*bytes),
                _ => {}
            }
        };
        if let Some(progress) = &pin.progress {
            for entry in &progress.entries { count(&entry.state); }
        } else if !tree { count(&pin.state); }
        Self {
            state: if held { "failed" } else { match &pin.state {
                PinState::Available { .. } if discovery_complete => "available",
                PinState::Available { .. } | PinState::Queued => "queued",
                PinState::Downloading { .. } => "downloading",
                PinState::Error(_) => "failed",
            } },
            reason: match &pin.state { PinState::Error(reason) => Some(reason.clone()), _ => None },
            available_files, total_files, downloaded_bytes, discovery_complete,
            exception_count: pin.progress.as_ref().map_or(0, |progress| progress.exceptions.len()),
        }
    }
}

fn folder_location(account: &Account, folder_id: &str) -> String {
    let mut current = folder_id;
    let mut parts = Vec::new();
    let mut visited = std::collections::HashSet::new();
    loop {
        if current == account.identity.root_id { parts.push("My Drive".to_owned()); break; }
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
            "Storage access or discovery is uncertain; last-known rows and local contents retained. Refresh discovery or restore permissions.".into())
    })
}

impl<'a> Files<'a> {
    fn project(snapshot: &'a Snapshot, account_id: &str, folder_id: &'a str, offset: usize) -> Result<Self> {
        let account = snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Account is no longer connected")?;
        let listing = account.listings.iter().find(|listing| listing.folder_id == folder_id);
        ensure!(folder_id == account.identity.root_id || account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).any(|entry| entry.id == folder_id && entry.is_folder()), "Folder not discovered in this account");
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
            // Detail exceptions use the existing bounded Pending projection;
            // never flatten an entire tree into every inventory row.
            let offline = if pending_upload { format!("{offline}; pending upload") } else { offline };
            FileItem { entry, location: format!("{location} / {}", entry.name),
                access: if entry_hold.is_some() { "Access held" } else { match &entry.access { Some(access) if access.can_edit => "Writable", Some(_) => "Read-only", None => "Access unknown" } },
                offline, pin: pin.map(|pin| OfflinePin::project(pin, entry, entry_hold.is_some())), hold: entry_hold,
                shortcut_error: account.shortcut_errors.get(&entry.id).map(String::as_str),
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

#[derive(Deserialize)]
enum CacheUnit { B, KiB, MiB, GiB, TiB }

impl CacheUnit {
    fn bytes(self, value: &str) -> Result<u64> {
        let multiplier = match self { Self::B => 1, Self::KiB => 1 << 10, Self::MiB => 1 << 20, Self::GiB => 1 << 30, Self::TiB => 1 << 40 };
        let bytes = value.trim().parse::<u64>().ok().and_then(|value| value.checked_mul(multiplier));
        bytes.filter(|value| *value > 0 && *value <= i64::MAX as u64)
            .context("Cache budget must be a positive whole number in B, KiB, MiB, GiB or TiB, within the supported byte range")
    }
}


pub(crate) fn health(snapshot: &Snapshot) -> Result<serde_json::Value> {
    let configured = option_env!("SYNCJETTY_GOOGLE_CLIENT_ID").is_some_and(|id| !id.trim().is_empty())
        && option_env!("SYNCJETTY_GOOGLE_CLIENT_SECRET").is_some_and(|secret| !secret.is_empty());
    Ok(serde_json::to_value(Health::project(snapshot, configured))?)
}

#[derive(Serialize)]
struct Health<'a> {
    accounts: Vec<HealthAccount<'a>>,
    authorizing: bool,
    authorization_operation: &'a Option<AuthorizationOperation>,
    authorization_outcomes: &'a [AuthorizationOutcome],
    notice: &'a Option<String>,
    notification_status: &'a str,
    publisher_configured: bool,
}

#[derive(Serialize)]
struct HealthAccount<'a> {
    identity: &'a Identity,
    activated: bool,
    mount: &'a MountState,
    mount_path: &'a std::path::Path,
    needs_reconnect: bool,
    credential_health: crate::CredentialHealth,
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
    cache_storage: CacheStorage,
}

#[derive(Serialize)]
struct CacheStorage {
    budget_bytes: String,
    evictable_bytes: String,
    protected_bytes: String,
    reclaimable_bytes: String,
    retained_in_use_bytes: String,
}

impl<'a> Health<'a> {
    fn project(snapshot: &'a Snapshot, publisher_configured: bool) -> Self {
        Self {
            accounts: snapshot.accounts.iter().map(|account| HealthAccount::project(account, snapshot)).collect(),
            authorizing: snapshot.authorizing,
            authorization_operation: &snapshot.authorization_operation,
            authorization_outcomes: &snapshot.authorization_outcomes,
            notice: &snapshot.notice,
            notification_status: &snapshot.notifications.status,
            // Compiled Google capability, never inferred from retained errors.
            publisher_configured,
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
        if let Some(reason) = &account.check_error { add_error(&mut errors, "Last metadata check report: ", reason); }
        if let Some(reason) = &snapshot.drive_presentation_error { add_error(&mut errors, "Desktop devices: ", reason); }
        for conflict in &account.conflicts { add_error(&mut errors, "Conflict: ", &conflict.reason); }
        for upload in &account.uploads {
            if let UploadState::Failed(reason) = &upload.state { add_error(&mut errors, "Upload: ", reason); }
        }
        for change in &account.namespace_changes {
            if let Some(reason) = &change.error { add_error(&mut errors, "Pending operation: ", reason); }
        }
        // Hash-map iteration order is deliberately irrelevant to the count.
        for reason in account.discovery_holds.values() { add_error(&mut errors, "Retained discovery report — revalidation required: ", reason); }
        let mut unsafe_names = 0;
        for listing in &account.listings {
            for entry in &listing.entries {
                if let Some(reason) = account.entry_name_problem(listing, entry) {
                    unsafe_names += 1;
                    add_error(&mut errors, "Retained namespace constraint — refresh to revalidate: ", reason);
                }
            }
        }
        for download in &account.downloads {
            if let ContentState::Failed(reason) = &download.state { add_error(&mut errors, "Retained download failure — retry required: ", reason); }
        }
        for pin in &account.pins {
            if let Some(progress) = &pin.progress {
                let affected = progress.exceptions.iter().map(|exception| &exception.entry_id).collect::<std::collections::HashSet<_>>().len();
                if affected > 0 {
                    add_error(&mut errors, "Offline availability incomplete: ", &format!("{} exception records affecting {affected} distinct items; inspect grouped causes in Pending work", progress.exceptions.len()));
                }
            } else if let PinState::Error(reason) = &pin.state {
                add_error(&mut errors, "Retained offline report — revalidation required: ", reason);
            }
        }
        for reason in account.shortcut_errors.values() { add_error(&mut errors, "Retained shortcut report — revalidation required: ", reason); }
        Self {
            identity: &account.identity, activated: account.activated, mount: &account.mount,
            mount_path: &account.mount_path, needs_reconnect: account.needs_reconnect,
            credential_health: account.credential_health,
            paused: account.paused, work_offline: account.work_offline, checking: account.checking,
            last_successful_check: account.last_successful_check, check_error: &account.check_error,
            pending_uploads: account.uploads.iter().filter(|upload| upload.state != UploadState::Uploaded).count(),
            pending_conflicts: account.conflicts.len(),
            // Records, not distinct files: namespace intents, held scopes and
            // unsafe exposed names. A held scope does not count every child.
            held_operations: account.namespace_changes.len() + account.discovery_holds.len() + unsafe_names,
            errors, cache_usage: &account.cache_usage,
            cache_storage: CacheStorage {
                budget_bytes: account.cache_bytes.to_string(),
                evictable_bytes: account.cache_usage.evictable_bytes.to_string(),
                protected_bytes: account.cache_usage.protected_bytes.to_string(),
                reclaimable_bytes: account.cache_usage.reclaimable_bytes.to_string(),
                retained_in_use_bytes: account.cache_usage.evictable_bytes.saturating_sub(account.cache_usage.reclaimable_bytes).to_string(),
            },
        }
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PendingTarget { kind: String, id: String }

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Recovery { Retry, Permissions, RefreshFolder, Rename, Inspect, RetryPin, Unpin }

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum TypedReview {
    Deletion { review: crate::DeletionReview, choice: Option<crate::DeletionChoice> },
    Namespace { local: crate::Entry, remote: crate::RemoteFile },
}

fn deletion_conflict(account: &Account, conflict: &crate::PendingConflict) -> bool {
    conflict.deletion_review.is_some() || conflict.deletion_journal.is_some()
        || account.namespace_changes.iter().any(|change| change.entry_id == conflict.entry_id && change.desired.is_none())
        || ["deletion versus", "move outside"].iter().any(|needle| conflict.reason.as_bytes().windows(needle.len()).any(|part| part.eq_ignore_ascii_case(needle.as_bytes())))
}

fn saved_typed_review(account: &Account, conflict: &crate::PendingConflict) -> Option<TypedReview> {
    if deletion_conflict(account, conflict) {
        conflict.deletion_review.as_ref().map(|review| TypedReview::Deletion { review: review.clone(), choice: conflict.deletion_journal.as_ref().map(|journal| journal.choice) })
    } else {
        let change = account.namespace_changes.iter().find(|change| change.entry_id == conflict.entry_id)?;
        Some(TypedReview::Namespace { local: change.desired.clone()?, remote: change.observed.clone()? })
    }
}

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
    conflict_review: Option<&'a crate::ConflictReview>,
    conflict_choices: Vec<crate::ConflictChoice>,
    exception_count: usize,
    exception_affected_count: usize,
    exception_page: ExceptionPage<'a>,
    offline_available_bytes: String,
    typed_review: Option<TypedReview>,
}

#[derive(Default, Serialize)]
struct ExceptionPage<'a> {
    offset: usize,
    total: usize,
    shown: usize,
    groups: Vec<ExceptionGroup<'a>>,
}

#[derive(Serialize)]
struct ExceptionGroup<'a> {
    cause: &'static str,
    guidance: &'static str,
    affected_count: usize,
    items: Vec<ExceptionItem<'a>>,
}

#[derive(Serialize)]
struct ExceptionItem<'a> {
    id: &'a str,
    title: &'a str,
    reasons: Vec<ExceptionReason<'a>>,
    target: Option<PendingTarget>,
}

#[derive(Serialize)]
struct ExceptionReason<'a> {
    text: &'a str,
    provenance: &'static str,
}

fn exception_groups<'a>(account: &'a Account, exceptions: &'a [crate::PinException], offset: usize) -> ExceptionPage<'a> {
    let mut groups = std::collections::BTreeMap::<_, std::collections::BTreeMap<&str, Vec<&crate::PinException>>>::new();
    for exception in exceptions {
        let reason = exception.reason.to_lowercase();
        let cause = if reason.contains("name held:") || reason.contains("duplicate sibling") || reason.contains("reserved streamed section name") { "Naming repair" }
            else if reason.contains("native google document") { "Browser-only documents" }
            else if reason.contains("keyring") || reason.contains("credential") || reason.contains("authorization") || reason.contains("sign-in") { "Authentication / keyring" }
            else if reason.contains("scope") || reason.contains("ancestry") || reason.contains("discovery") || reason.contains("storage or access") || reason.contains("inaccessible") { "Discovery / access" }
            else { "Download / offline availability" };
        let reasons = groups.entry(cause).or_default().entry(&exception.entry_id).or_default();
        if !reasons.iter().any(|known| known.reason == exception.reason) { reasons.push(exception); }
    }
    // One row is one affected identity within one cause, with all its reasons.
    let total = groups.values().map(|affected| affected.len()).sum::<usize>();
    let offset = offset.min(total.saturating_sub(1) / 40 * 40);
    let mut skip = offset;
    let mut remaining = 40;
    let groups = groups.into_iter().map(|(cause, affected)| {
        let (retained, guidance) = match cause {
            "Naming repair" => ("Retained namespace constraint — refresh to revalidate", "Refresh the containing folder to revalidate retained reports. For current naming blockers, use the TUI: browse the parent, select the item, press N to review naming, D for a permitted inspection copy, or R for an explicit remote rename. No sibling is silently renamed or overwritten."),
            "Browser-only documents" => ("Retained metadata constraint — refresh to revalidate", "Refresh metadata to revalidate retained reports. Current native Google documents open in the browser and cannot become ordinary offline files. Other descendants remain eligible; this pin stays incomplete."),
            "Authentication / keyring" => ("Retained failure — not a current credential or build diagnosis", "Unlock the desktop keyring and use Sync now on Overview to revalidate retained intent. Reconnect there only when current authorization requires it. Old missing-build text does not establish this installed build's capability."),
            "Discovery / access" => ("Retained hold — awaiting positive revalidation", "Restore access, turn off Work offline, then use Sync now on Overview. Retained recursive intent retries without reset or repinning; incomplete inventories remain held."),
            _ => ("Retained failure — awaiting successful retry", "Restore connectivity or free local space, then use Sync now on Overview. Verified descendants remain available; failed or partial bytes never count as available."),
        };
        let affected_count = affected.len();
        let skipped = skip.min(affected_count);
        skip -= skipped;
        let items: Vec<_> = affected.into_iter().skip(skipped).take(remaining).map(|(id, exceptions)| {
            let entry = pending_entry(account, id);
            let listed = account.listings.iter().find_map(|listing| listing.entries.iter().find(|entry| entry.id == id).map(|entry| (listing, entry)));
            let confirmed = listed.filter(|(listing, _)| listing.state == crate::Discovery::Complete
                && !listing.incomplete && !listing.replay_pending && listing.next_page.is_none() && listing.last_success.is_some()
                && !account.checking && account.check_error.is_none() && !crate::engine::discovery::scope_held(account, id));
            let kind = if account.discovery_holds.contains_key(id) { Some("scope") }
                else if listed.is_some_and(|(listing, entry)| account.entry_hold(listing, entry).is_some()) { Some("name") }
                else { None };
            let target = kind.map(|kind| PendingTarget { kind: kind.into(), id: id.into() });
            let reasons = exceptions.into_iter().map(|exception| {
                let current = confirmed.is_some_and(|(listing, entry)| match cause {
                    "Naming repair" => account.entry_name_problem(listing, entry) == Some(exception.reason.as_str()),
                    "Browser-only documents" => !entry.is_folder() && !entry.is_shortcut()
                        && entry.mime_type.starts_with("application/vnd.google-apps.")
                        && exception.reason == "Native Google document: browser only, not available offline",
                    _ => false,
                });
                ExceptionReason { text: &exception.reason, provenance: if current { "Current revalidated blocker" } else { retained } }
            }).collect();
            ExceptionItem { id, title: entry.map_or(id, |entry| entry.name.as_str()), reasons, target }
        }).collect();
        remaining -= items.len();
        ExceptionGroup { cause, guidance, affected_count, items }
    }).collect();
    ExceptionPage { offset, total, shown: 40 - remaining, groups }
}

#[cfg(test)]
#[test]
fn retained_pin_groups_distinguish_discovery_from_naming_and_count_identities() {
    let account: Account = serde_json::from_value(serde_json::json!({
        "identity": { "id": "account", "email": "account@example.test", "name": "Account", "root_id": "root" },
        "mount_path": "/unused", "cache_bytes": 1024, "activated": true, "needs_reconnect": false,
        "listings": [], "mount": MountState::Unmounted, "downloads": [], "uploads": [], "conflicts": [], "remote_files": []
    })).unwrap();
    let exceptions = [
        ("partial", "Name held until complete directory discovery rules out duplicates; retry discovery"),
        ("reserved", "Reserved streamed section name; remote rename needed"),
        ("duplicate", "Name held: duplicate sibling name; explicit remote rename required"),
        ("duplicate", "Name held: represented sibling names collide; explicit remote rename required"),
        ("duplicate", "Name held: duplicate sibling name; explicit remote rename required"),
        ("auth", "Google sign-in unavailable in this build"),
        ("native", "Native Google document: browser only, not available offline"),
    ].into_iter().map(|(entry_id, reason)| crate::PinException { entry_id: entry_id.into(), reason: reason.into() }).collect::<Vec<_>>();
    let groups = exception_groups(&account, &exceptions, 0);
    let naming = groups.groups.iter().find(|group| group.cause == "Naming repair").unwrap();
    assert_eq!(naming.affected_count, 2);
    assert_eq!(naming.items.iter().find(|item| item.id == "duplicate").unwrap().reasons.len(), 2);
    let discovery = groups.groups.iter().find(|group| group.cause == "Discovery / access").unwrap();
    assert_eq!(discovery.items[0].id, "partial");
    assert!(groups.groups.iter().flat_map(|group| &group.items).flat_map(|item| &item.reasons).all(|reason| reason.provenance.starts_with("Retained ")));
    let auth = groups.groups.iter().find(|group| group.cause == "Authentication / keyring").unwrap();
    assert!(auth.items[0].reasons[0].provenance.contains("not a current credential or build diagnosis"));
}

#[cfg(test)]
#[test]
fn pending_projection_pages_affected_cause_rows_without_splitting_reasons() {
    let mut account: Account = serde_json::from_value(serde_json::json!({
        "identity": { "id": "account", "email": "account@example.test", "name": "Account", "root_id": "root" },
        "mount_path": "/unused", "cache_bytes": 1024, "activated": true, "needs_reconnect": false,
        "listings": [], "mount": MountState::Unmounted, "downloads": [], "uploads": [], "conflicts": [], "remote_files": []
    })).unwrap();
    let mut exceptions = Vec::new();
    for i in 0..40 {
        exceptions.push(crate::PinException { entry_id: format!("auth-{i:02}"), reason: "Google sign-in unavailable in this build".into() });
        exceptions.push(crate::PinException { entry_id: if i == 39 { "auth-39".into() } else { format!("name-{i:02}") }, reason: "Name held: duplicate sibling name; explicit remote rename required".into() });
    }
    exceptions.push(crate::PinException { entry_id: "name-00".into(), reason: "Name held: represented sibling names collide; explicit remote rename required".into() });
    exceptions.push(crate::PinException { entry_id: "auth-39".into(), reason: "Desktop keyring locked".into() });
    exceptions.push(exceptions[1].clone());
    account.pins.push(crate::FilePin { entry_id: "folder".into(), state: PinState::Error("Incomplete".into()), progress: Some(crate::PinProgress { exceptions, ..Default::default() }) });
    let snapshot = Snapshot::default();
    let target = PendingTarget { kind: "pin".into(), id: "folder".into() };
    let project = |offset| serde_json::to_value(pending_page(&account, &snapshot, 0, Some(&target), offset)).unwrap()["selected"].clone();
    let first = project(0);
    let second = project(40);
    assert_eq!(first["exception_count"], 83);
    assert_eq!(first["exception_affected_count"], 79);
    for page in [&first, &second] {
        assert_eq!(page["exception_page"]["total"], 80);
        assert_eq!(page["exception_page"]["shown"], 40);
        assert!(page.get("exceptions").is_none());
        assert_eq!(page["exception_page"]["groups"].as_array().unwrap().iter().map(|group| group["affected_count"].as_u64().unwrap()).collect::<Vec<_>>(), [40, 40]);
    }
    let rows = |page: &serde_json::Value| page["exception_page"]["groups"].as_array().unwrap().iter().flat_map(|group| group["items"].as_array().unwrap().iter().map(move |item| (group["cause"].as_str().unwrap().to_owned(), item["id"].as_str().unwrap().to_owned()))).collect::<Vec<_>>();
    let first_rows = rows(&first);
    let second_rows = rows(&second);
    assert!(first_rows.iter().all(|(cause, _)| cause == "Authentication / keyring"));
    assert!(second_rows.iter().all(|(cause, _)| cause == "Naming repair"));
    let boundary = first["exception_page"]["groups"][0]["items"].as_array().unwrap().last().unwrap();
    assert_eq!(boundary["id"], "auth-39");
    assert_eq!(boundary["reasons"].as_array().unwrap().len(), 2);
    assert_eq!(second["exception_page"]["groups"][1]["items"][0]["id"], "auth-39");
    assert_eq!(first_rows.into_iter().chain(second_rows).collect::<std::collections::HashSet<_>>().len(), 80);
    let naming = second["exception_page"]["groups"].as_array().unwrap().iter().find(|group| group["cause"] == "Naming repair").unwrap();
    assert_eq!(naming["items"].as_array().unwrap().iter().find(|item| item["id"] == "name-00").unwrap()["reasons"].as_array().unwrap().len(), 2);
    assert_eq!(project(120)["exception_page"], second["exception_page"], "A shrinking projection must clamp to a real page");
}

#[cfg(test)]
#[test]
fn pending_projection_revalidates_exact_constraint_identity_and_reason() {
    let entry = |id: &str, name: &str, mime: &str| serde_json::json!({
        "id": id, "name": name, "mime_type": mime, "parents": ["root"]
    });
    let duplicate = "Name held: duplicate sibling name; explicit remote rename required";
    let old_reason = "Name held: previously reported unknown naming constraint";
    let browser = "Native Google document: browser only, not available offline";
    let mut account: Account = serde_json::from_value(serde_json::json!({
        "identity": { "id": "account", "email": "account@example.test", "name": "Account", "root_id": "root" },
        "mount_path": "/unused", "cache_bytes": 1024, "activated": true, "needs_reconnect": false,
        "mount": MountState::Unmounted, "downloads": [], "uploads": [], "conflicts": [], "remote_files": [],
        "last_successful_check": 1,
        "discovery_holds": { "duplicate-b": "Retained uncertainty for this identity" },
        "listings": [{ "folder_id": "root", "entries": [
            entry("duplicate-a", "collision.bin", "application/octet-stream"),
            entry("duplicate-b", "collision.bin", "application/octet-stream"),
            entry("native", "Document", "application/vnd.google-apps.document"),
            entry("ordinary", "file.bin", "application/octet-stream")
        ], "state": "Complete", "last_success": 1, "duplicate_names": ["collision.bin"] }],
        "pins": [{ "entry_id": "root", "state": { "Error": "Incomplete" }, "progress": {
            "entries": [], "discovery_complete": true, "exceptions": [
                { "entry_id": "duplicate-a", "reason": duplicate },
                { "entry_id": "duplicate-a", "reason": old_reason },
                { "entry_id": "duplicate-b", "reason": duplicate },
                { "entry_id": "unknown", "reason": duplicate },
                { "entry_id": "native", "reason": browser },
                { "entry_id": "ordinary", "reason": browser }
            ]
        }}]
    })).unwrap();
    let snapshot = Snapshot::default();
    let target = PendingTarget { kind: "pin".into(), id: "root".into() };
    let project = |account: &Account| serde_json::to_value(pending_page(account, &snapshot, 0, Some(&target), 0)).unwrap()["selected"]["exception_page"].clone();
    let provenance = |page: &serde_json::Value, id: &str, text: &str| page["groups"].as_array().unwrap().iter()
        .flat_map(|group| group["items"].as_array().unwrap()).find(|item| item["id"] == id).unwrap()["reasons"].as_array().unwrap().iter()
        .find(|reason| reason["text"] == text).unwrap()["provenance"].as_str().unwrap().to_owned();
    let current = project(&account);
    assert_eq!(provenance(&current, "duplicate-a", duplicate), "Current revalidated blocker");
    assert_eq!(provenance(&current, "native", browser), "Current revalidated blocker");
    for (id, text) in [("duplicate-a", old_reason), ("duplicate-b", duplicate), ("unknown", duplicate), ("ordinary", browser)] {
        assert!(provenance(&current, id, text).starts_with("Retained "), "Unconfirmed report for {id} became current");
    }
    account.listings[0].replay_pending = true;
    let replaying = project(&account);
    assert!(provenance(&replaying, "duplicate-a", duplicate).starts_with("Retained "));
    assert!(provenance(&replaying, "native", browser).starts_with("Retained "));
    account.listings[0].replay_pending = false;
    account.listings[0].last_success = None;
    let retained = project(&account);
    assert!(provenance(&retained, "duplicate-a", duplicate).starts_with("Retained "));
    assert!(provenance(&retained, "native", browser).starts_with("Retained "));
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
        actions: vec![], entry, conflict_review: None, conflict_choices: vec![], exception_count: 0,
        exception_affected_count: 0, exception_page: ExceptionPage::default(), offline_available_bytes: "0".into(), typed_review: None,
    };
    match work {
        Work::Conflict(conflict) => {
            item.requested = "Explicit conflict review".into();
            item.state = "Conflict".into();
            item.retained = "Local pending contents and saved resolution journals remain protected. Review compares engine-reviewed states; navigation applies no choice.".into();
            item.explanation = conflict.reason.clone();
            item.typed_review = saved_typed_review(account, conflict);
            if deletion_conflict(account, conflict) || account.namespace_changes.iter().any(|change| change.entry_id == conflict.entry_id) {
                item.actions.push("typed_conflict");
            } else if content_conflict(account, conflict) {
                item.actions.push("content_review");
                item.conflict_review = conflict.review.as_ref();
                if let Some(review) = &conflict.review {
                    item.conflict_choices = [crate::ConflictChoice::KeepLocal, crate::ConflictChoice::KeepDrive, crate::ConflictChoice::KeepBoth].into_iter()
                        .filter(|choice| (*choice == crate::ConflictChoice::KeepDrive || review.remote.can_edit)
                            && conflict.journal.as_ref().is_none_or(|journal| journal.choice == *choice)).collect();
                }
            } else {
                item.explanation.push_str("\nNo supported resolution is available for this retained state. Refresh pending work after reconnecting or retrying discovery; local work remains protected and no choice has been applied.");
            }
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
            else if let Some(conflict) = account.conflicts.iter().find(|conflict| conflict.entry_id == change.entry_id) { item.typed_review = saved_typed_review(account, conflict); item.actions.push("typed_conflict"); }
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
            item.requested = "Revalidate held discovery scope".into(); item.explanation = format!("Retained hold — awaiting positive revalidation: {reason}. This report does not diagnose the current installed sign-in build.");
            item.retained = "Last-known metadata and pending work remain retained. Unavailable discovery is not evidence of deletion.".into(); item.actions.push("retry");
        }
        Work::Pin(pin) => {
            item.requested = "Retain offline availability".into();
            if let PinState::Available { bytes } = pin.state { item.offline_available_bytes = bytes.to_string(); }
            item.state = match &pin.state { PinState::Queued => "Queued".into(), PinState::Downloading { bytes, total } => format!("Downloading {bytes}/{total} bytes"), PinState::Available { bytes } => format!("Available offline — {bytes} bytes"), PinState::Error(_) => "Failed / retained pin".into() };
            item.explanation = match &pin.state { PinState::Error(reason) => reason.clone(), _ => "Offline intent is distinct from upload completion. Folder intent includes future discovered ordinary-file descendants; incomplete discovery or exceptions prevent full availability.".into() };
            item.retained = "Retained pin identity remains manageable without current metadata or download permission. Removing offline intent permits eviction only; it never deletes cloud content or pending uploads. Shortcut recovery uses only this account, not another account's credentials.".into();
            if let Some(progress) = &pin.progress {
                item.exception_count = progress.exceptions.len();
                item.exception_affected_count = progress.exceptions.iter().map(|exception| &exception.entry_id).collect::<std::collections::HashSet<_>>().len();
                item.exception_page = exception_groups(account, &progress.exceptions, exception_offset);
                item.offline_available_bytes = progress.entries.iter().fold(0u64, |total, entry| total.saturating_add(match entry.state { PinState::Available { bytes } => bytes, _ => 0 })).to_string();
                item.retained.push_str(&format!("\nDiscovery complete: {}; ordinary files retained in progress: {}; exception records: {}; distinct affected items: {}.", progress.discovery_complete, progress.entries.len(), progress.exceptions.len(), item.exception_affected_count));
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

fn content_conflict(account: &Account, conflict: &crate::PendingConflict) -> bool {
    conflict.deletion_review.is_none() && conflict.deletion_journal.is_none()
        && !conflict.reason.to_lowercase().contains("deletion versus") && !conflict.reason.contains("move outside")
        && !account.namespace_changes.iter().any(|change| change.entry_id == conflict.entry_id)
        && account.uploads.iter().any(|upload| upload.entry_id == conflict.entry_id
            && upload.remote_id.is_some() && upload.baseline.is_some()
            && !upload.entry.mime_type.starts_with("application/vnd.google-apps."))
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

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Appearance { System, Light, Dark }

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Accent { Indigo, Blue, Teal, Green, Rose, Amber }

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum AccentSource { System, Manual }

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Choices { appearance: Appearance, accent: AccentSource, last_manual_accent: Accent }

impl Default for Choices {
    fn default() -> Self {
        Self { appearance: Appearance::System, accent: AccentSource::System, last_manual_accent: Accent::Indigo }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PreferenceFile { version: u32, choices: Choices }

struct Preferences { choices: Choices, load_error: Option<String> }

#[derive(Default)]
struct Desktop { dark: Option<bool>, accent: Option<Accent> }

#[derive(Serialize)]
struct PreferenceView {
    choices: Choices,
    dark: bool,
    effective_accent: Accent,
    appearance_label: String,
    accent_label: String,
    load_error: Option<String>,
}

impl Accent {
    fn name(self) -> &'static str {
        match self { Self::Indigo => "Indigo", Self::Blue => "Blue", Self::Teal => "Teal", Self::Green => "Green", Self::Rose => "Rose", Self::Amber => "Amber" }
    }
}

// Oklab Euclidean distance, in a fixed order for deterministic ties. Both the
// light and dark approved tones represent each name, so either desktop tone
// maps to its name without lightness overwhelming perceptual hue distance.
fn oklab(rgb: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = rgb.map(|v| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) });
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    [0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
     1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
     0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s]
}

fn nearest_accent(rgb: [f64; 3]) -> Option<Accent> {
    if rgb.iter().any(|v| !v.is_finite() || !(0.0..=1.0).contains(v)) { return None; }
    let input = oklab(rgb);
    let tones = [
        (Accent::Indigo, [0x4f, 0x46, 0xa5], [0xc6, 0xbf, 0xff]),
        (Accent::Blue, [0x18, 0x5b, 0x9d], [0xa0, 0xca, 0xff]),
        (Accent::Teal, [0x00, 0x6b, 0x60], [0x82, 0xd5, 0xc6]),
        (Accent::Green, [0x38, 0x68, 0x3d], [0xa0, 0xd4, 0xa0]),
        (Accent::Rose, [0x98, 0x41, 0x67], [0xff, 0xb0, 0xd1]),
        (Accent::Amber, [0x7c, 0x57, 0x00], [0xf4, 0xc4, 0x59]),
    ];
    let mut best = (f64::INFINITY, Accent::Indigo);
    for (name, light, dark) in tones {
        for tone in [light, dark] {
            let lab = oklab(tone.map(|v| f64::from(v) / 255.0));
            let distance = input.iter().zip(lab).map(|(a, b)| (a - b).powi(2)).sum::<f64>();
            if distance < best.0 { best = (distance, name); }
        }
    }
    Some(best.1)
}

fn desktop_preferences() -> Desktop {
    // ReadAll is the read-only portal boundary. Do not autostart a missing
    // provider, write desktop configuration, or reuse colors after owner loss.
    let read = || -> Option<Desktop> {
        let bus = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>).ok()?;
        let reply = bus.call_sync(Some("org.freedesktop.portal.Desktop"), "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings", "ReadAll", Some(&(vec!["org.freedesktop.appearance"],).to_variant()),
            None, gio::DBusCallFlags::NO_AUTO_START, 500, None::<&gio::Cancellable>).ok()?;
        let (namespaces,) = reply.get::<(HashMap<String, HashMap<String, glib::Variant>>,)>()?;
        let appearance = namespaces.get("org.freedesktop.appearance")?;
        let dark = match appearance.get("color-scheme").and_then(|v| v.get::<u32>()) {
            Some(1) => Some(true), Some(2) => Some(false), _ => None,
        };
        let accent = appearance.get("accent-color").and_then(|v| v.get::<(f64, f64, f64)>())
            .and_then(|(r, g, b)| nearest_accent([r, g, b]));
        Some(Desktop { dark, accent })
    };
    read().unwrap_or_default()
}

fn preference_path() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(value) => { let path = PathBuf::from(value); ensure!(path.is_absolute(), "XDG_CONFIG_HOME must be absolute"); path }
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is unavailable")?).join(".config"),
    };
    Ok(base.join("syncjetty/appearance.json"))
}

impl Preferences {
    fn load() -> Self {
        let load = || -> Result<Choices> {
            let path = preference_path()?;
            let file = match std::fs::File::open(path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Choices::default()),
                Err(error) => return Err(error.into()),
            };
            let stored: PreferenceFile = serde_json::from_reader(file)?;
            ensure!(stored.version == 1, "Unsupported appearance preference version {}", stored.version);
            Ok(stored.choices)
        };
        match load() {
            Ok(choices) => Self { choices, load_error: None },
            Err(error) => Self { choices: Choices::default(), load_error: Some(format!("Could not load preferences: {error:#}. Using System choices until you explicitly save.")) },
        }
    }

    fn save(&mut self, choices: Choices) -> Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let failure = "Could not save preferences. Previous saved preferences remain; changes were reverted. Check configuration directory permissions and retry";
        let path = preference_path().context(failure)?;
        let directory = path.parent().context("Preference directory unavailable").context(failure)?;
        std::fs::create_dir_all(directory).context(failure)?;
        let directory_handle = std::fs::File::open(directory).context(failure)?;
        let temporary = directory.join(format!(".appearance-{}-{:016x}.tmp", std::process::id(), rand::random::<u64>()));
        let result = (|| -> Result<()> {
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
            serde_json::to_writer(&mut file, &PreferenceFile { version: 1, choices })?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            std::fs::rename(&temporary, &path)?;
            Ok(())
        })();
        if result.is_err() { let _ = std::fs::remove_file(&temporary); }
        result.context("Could not save preferences. Previous saved preferences remain; changes were reverted. Check configuration directory permissions and retry")?;
        self.choices = choices;
        // A post-rename sync failure cannot truthfully claim rollback. Keep the
        // committed choice and explicitly qualify crash durability instead.
        self.load_error = directory_handle.sync_all().err().map(|error|
            format!("Preferences were written, but directory durability could not be confirmed: {error}. These choices are active; storage failure may affect recovery after a crash."));
        Ok(())
    }

    async fn view(&self) -> Result<PreferenceView> {
        let desktop = tokio::task::spawn_blocking(desktop_preferences).await?;
        let (dark, appearance_label) = match self.choices.appearance {
            Appearance::Light => (false, "Light — manual"),
            Appearance::Dark => (true, "Dark — manual"),
            Appearance::System => match desktop.dark {
                Some(true) => (true, "Dark — following system"), Some(false) => (false, "Light — following system"),
                None => (false, "Light — app fallback; system appearance unavailable"),
            },
        };
        let (effective_accent, accent_label) = match self.choices.accent {
            AccentSource::Manual => (self.choices.last_manual_accent, format!("{} — manual", self.choices.last_manual_accent.name())),
            AccentSource::System => match desktop.accent {
                Some(accent) => (accent, format!("System accent mapped to {}", accent.name())),
                None => (Accent::Indigo, "System accent unavailable; using Indigo — app default.".into()),
            },
        };
        Ok(PreferenceView { choices: self.choices, dark, effective_accent, appearance_label: appearance_label.into(), accent_label, load_error: self.load_error.clone() })
    }
}

#[derive(Serialize)]
struct Startup {
    enabled: bool,
    unit_state: String,
    active_state: String,
}

async fn user_service(arguments: &[&str]) -> Result<String> {
    let mut command = tokio::process::Command::new("systemctl");
    command.arg("--user").args(arguments).stdin(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(8), command.output()).await
        .context("User-service manager timed out; retry after restoring the user session")?
        .context("Could not run systemctl; install systemd and the supported syncjetty.service user unit")?;
    ensure!(output.status.success(), "User-service request failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    Ok(String::from_utf8(output.stdout).context("Invalid user-service response")?)
}

async fn startup() -> Result<Startup> {
    let output = user_service(&["show", "syncjetty.service", "--property=LoadState,UnitFileState,ActiveState,FragmentPath"]).await?;
    let properties: HashMap<_, _> = output.lines().filter_map(|line| line.split_once('=')).collect();
    ensure!(properties.get("LoadState") == Some(&"loaded") && properties.get("FragmentPath").is_some_and(|path| !path.is_empty()),
        "Login startup unavailable: install the supported syncjetty.service user unit, then reload the user-service manager and retry. The engine was not started or stopped");
    let unit_state = *properties.get("UnitFileState").context("User-service manager did not report login-startup state")?;
    ensure!(matches!(unit_state, "enabled" | "disabled"), "Login startup is {unit_state}; restore the supported installable user unit before changing startup");
    Ok(Startup { enabled: unit_state == "enabled", unit_state: unit_state.into(),
        active_state: properties.get("ActiveState").context("User-service manager did not report running state")?.to_string() })
}

async fn dispatch(client: &Client, request: Request, startup_attempted: &mut bool, preferences: &mut Preferences, publisher_configured: bool) -> Result<Vec<u8>> {
    match request {
        Request::ReviewTypedConflict { account_id, entry_id } => {
            let snapshot = client.request(Command::Snapshot).await?;
            let account = snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Account disconnected")?;
            let conflict = account.conflicts.iter().find(|conflict| conflict.entry_id == entry_id).context("Conflict no longer pending")?;
            let deletion = deletion_conflict(account, conflict);
            let snapshot = if deletion { client.request(Command::ReviewDeletionConflict { account_id: account_id.clone(), entry_id: entry_id.clone() }).await? } else { snapshot };
            let account = snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Account disconnected")?;
            let conflict = account.conflicts.iter().find(|conflict| conflict.entry_id == entry_id).context("Conflict no longer pending")?;
            let review = if let Some(review) = &conflict.deletion_review {
                TypedReview::Deletion { review: review.clone(), choice: conflict.deletion_journal.as_ref().map(|journal| journal.choice) }
            } else {
                let change = account.namespace_changes.iter().find(|change| change.entry_id == entry_id).context("Use content conflict review")?;
                TypedReview::Namespace { local: change.desired.clone().context("Deletion review unavailable")?, remote: change.observed.clone().context("Drive state uncertain")? }
            };
            Ok(serde_json::to_vec(&Success { ok: review })?)
        }
        Request::ResolveTypedConflict { account_id, entry_id, review, choice } => {
            let command = match review {
                TypedReview::Deletion { review, choice: saved } => {
                    let choice = match choice.as_str() { "KeepEdited" => crate::DeletionChoice::KeepEdited, "DeleteBoth" => crate::DeletionChoice::DeleteBoth, _ => anyhow::bail!("Unsupported deletion choice") };
                    ensure!(saved.is_none_or(|saved| saved == choice), "Saved resolution requires the same choice");
                    Command::ResolveDeletionConflict { account_id, entry_id, review, choice }
                }
                TypedReview::Namespace { local, remote } => {
                    ensure!(choice == "KeepLocal" || choice == "KeepDrive", "Unsupported namespace choice");
                    Command::ResolveNamespace { account_id, entry_id, local, remote, keep_local: choice == "KeepLocal" }
                }
            };
            let snapshot = client.request(command).await?;
            Ok(serde_json::to_vec(&Success { ok: snapshot.notice })?)
        }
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
        Request::Startup => Ok(serde_json::to_vec(&Success { ok: startup().await? })?),
        Request::SetStartup { enabled } => {
            // Startup opt-in is the user service's durable enablement, not a
            // second preference bit that can disagree with systemd. Never --now.
            startup().await?;
            user_service(&[if enabled { "enable" } else { "disable" }, "syncjetty.service"]).await?;
            let state = startup().await?;
            ensure!(state.enabled == enabled, "Login-startup change was not confirmed by the user-service manager; refresh and retry. No engine start/stop was requested");
            Ok(serde_json::to_vec(&Success { ok: state })?)
        }
        Request::ReviewConflict { account_id, entry_id } => {
            let snapshot = client.request(Command::Snapshot).await?;
            let account = snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Selected account is disconnected")?;
            ensure!(account.conflicts.iter().any(|conflict| conflict.entry_id == entry_id && content_conflict(account, conflict)), "Only two surviving ordinary content versions can be reviewed here; namespace and deletion conflicts remain held");
            let snapshot = client.request(Command::ReviewConflict { account_id: account_id.clone(), entry_id: entry_id.clone() }).await?;
            let review = snapshot.accounts.iter().find(|account| account.identity.id == account_id)
                .and_then(|account| account.conflicts.iter().find(|conflict| conflict.entry_id == entry_id))
                .and_then(|conflict| conflict.review.as_ref()).context("Conflict review unavailable; no choice was applied")?;
            Ok(serde_json::to_vec(&Success { ok: review })?)
        }
        Request::ResolveConflict { account_id, entry_id, review, choice } => {
            let snapshot = client.request(Command::Snapshot).await?;
            let account = snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Selected account is disconnected; no resolution was applied")?;
            let conflict = account.conflicts.iter().find(|conflict| conflict.entry_id == entry_id).context("Review expired: conflict changed or is no longer pending")?;
            ensure!(content_conflict(account, conflict), "This pending state does not support content resolution");
            ensure!(conflict.review.as_ref() == Some(&review), "Review expired: local or Drive state changed; refresh and make a new choice");
            let snapshot = client.request(Command::ResolveConflict { account_id, entry_id, review, choice }).await?;
            Ok(serde_json::to_vec(&Success { ok: &snapshot.notice })?)
        }
        Request::Preferences => Ok(serde_json::to_vec(&Success { ok: preferences.view().await? })?),
        Request::SavePreferences { choices } => {
            preferences.save(choices)?;
            Ok(serde_json::to_vec(&Success { ok: preferences.view().await? })?)
        }
        Request::Status => {
            let health = client.health().await;
            let first = !*startup_attempted;
            *startup_attempted = true;
            let health = match health {
                Err(error) if first && error.downcast_ref::<std::io::Error>().is_some_and(|error|
                    matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused)) => {
                    client.ensure_running().await?;
                    client.health().await?
                }
                result => result?,
            };
            let mut health = health;
            health["publisher_configured"] = publisher_configured.into();
            Ok(serde_json::to_vec(&Success { ok: health })?)
        }
        Request::SetCacheBudget { account_id, cache_bytes } => {
            ensure!(!cache_bytes.is_empty() && cache_bytes.bytes().all(|byte| byte.is_ascii_digit()), "Enter a whole positive byte count");
            let cache_bytes = cache_bytes.parse::<u64>().context("Cache budget is too large; maximum is 9223372036854775807 bytes")?;
            ensure!(cache_bytes > 0 && cache_bytes <= i64::MAX as u64, "Cache budget must be between 1 and 9223372036854775807 bytes");
            client.request(Command::SetCacheBudget { account_id, cache_bytes }).await?;
            Ok(serde_json::to_vec(&Success { ok: () })?)
        }
        Request::CleanCache { account_id } => {
            let snapshot = client.request(Command::CleanCache { account_id }).await?;
            Ok(serde_json::to_vec(&Success { ok: snapshot.notice })?)
        }
        Request::Search { account_id, query, offset } => {
            ensure!(offset % FILE_PAGE_SIZE == 0, "Invalid search page offset");
            ensure!(query.len() <= 4096, "Filename query is too long");
            // Snapshot is local durable metadata; never Browse/Sync/Resolve or
            // any other command which can start provider/content work.
            let mut snapshot = client.request(Command::Snapshot).await?;
            if let Some(account_id) = account_id {
                ensure!(snapshot.accounts.iter().any(|account| account.identity.id == account_id), "Selected account is disconnected; search is unavailable");
                snapshot.accounts.retain(|account| account.identity.id == account_id);
            }
            Ok(serde_json::to_vec(&Success { ok: SearchPage::project(&snapshot, &query, offset) })?)
        }
        Request::Files { account_id, folder_id, offset, browse, more } => {
            ensure!(offset % FILE_PAGE_SIZE == 0, "Invalid inventory page offset");
            let snapshot = client.request(if browse { Command::Browse { account_id: account_id.clone(), folder_id: folder_id.clone(), more } } else { Command::Snapshot }).await?;
            Ok(serde_json::to_vec(&Success { ok: Files::project(&snapshot, &account_id, &folder_id, offset)? })?)
        }
        Request::FileAction { account_id, entry_id, operation } => {
            let snapshot = client.request(Command::Snapshot).await?;
            let account = snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Account is no longer connected")?;
            let entry = account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).find(|entry| entry.id == entry_id).context("Item not discovered in this account")?;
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
        Request::ReserveSetup => {
            // Reservation starts no browser work. The host retains this receipt
            // before a separate Connect can be accepted by the daemon.
            let snapshot = client.request(Command::ReserveAuthorization { reconnect: None }).await?;
            let operation = snapshot.authorization_reservation.as_ref().context("Engine did not reserve Google sign-in; no connection was started")?;
            #[derive(Serialize)]
            struct Reservation<'a> { operation_id: &'a str }
            Ok(serde_json::to_vec(&Success { ok: Reservation { operation_id: &operation.id } })?)
        }
        Request::Connect { operation_id } => {
            let snapshot = client.request(Command::ConnectAuthorization { operation_id, reconnect: None }).await?;
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot, publisher_configured) })?)
        }
        Request::CancelSetup { operation_id } => {
            // The exact receipt fences delayed Connect and waits for publication
            // even when a prior helper lost the acceptance response.
            let snapshot = client.request(Command::CancelAuthorizationAttempt { operation_id, reconnect: None }).await?;
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot, publisher_configured) })?)
        }
        Request::Activate { account_id, mount_path, cache_value, cache_unit, accept_deletion } => {
            let snapshot = client.request(Command::Snapshot).await?;
            let account = snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Account is no longer connected; setup has not activated another identity")?;
            ensure!(!matches!(account.mount, MountState::Mounted | MountState::Mounting), "Safely unmount this account before reviewing its location again");
            let snapshot = client.request(Command::Activate { account_id, mount_path, cache_bytes: cache_unit.bytes(&cache_value)?, accept_deletion }).await?;
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot, publisher_configured) })?)
        }
        Request::Reconnect { account_id } => {
            let snapshot = client.request(Command::Connect { reconnect: Some(account_id) }).await?;
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot, publisher_configured) })?)
        }
        Request::CancelReconnect { account_id, operation_id } => {
            let snapshot = client.request(Command::CancelAuthorization { operation_id, reconnect: Some(account_id) }).await?;
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot, publisher_configured) })?)
        }
        request @ (Request::SetPaused { .. } | Request::SetOffline { .. } | Request::SyncNow { .. }
            | Request::Mount { .. } | Request::Unmount { .. } | Request::OpenStorage { .. }) => {
            let command = match request {
                Request::SetPaused { account_id, paused } => Command::SetPaused { account_id, paused },
                Request::SetOffline { account_id, offline } => Command::SetOffline { account_id, offline },
                Request::SyncNow { account_id } => Command::SyncNow { account_id },
                Request::Mount { account_id } => Command::Mount { account_id },
                Request::Unmount { account_id } => Command::Unmount { account_id },
                Request::OpenStorage { account_id } => Command::OpenStorage { account_id },
                _ => unreachable!(),
            };
            let snapshot = client.request(command).await?;
            Ok(serde_json::to_vec(&Success { ok: Health::project(&snapshot, publisher_configured) })?)
        }
        Request::ReviewDisconnect { account_id } => {
            let snapshot = client.request(Command::ReviewDisconnect { account_id: account_id.clone() }).await?;
            let review = snapshot.disconnect_reviews.iter().find(|review| review.identity.id == account_id).context("Disconnect review unavailable; no account was removed")?;
            Ok(serde_json::to_vec(&Success { ok: review })?)
        }
        Request::ExportDisconnect { account_id, review, destination } => {
            let snapshot = client.request(Command::ExportDisconnect { account_id: account_id.clone(), review, destination }).await?;
            let review = snapshot.disconnect_reviews.iter().find(|review| review.identity.id == account_id).context("Disconnect review unavailable; no account was removed")?;
            Ok(serde_json::to_vec(&Success { ok: review })?)
        }
        Request::Disconnect { account_id, review } => {
            client.request(Command::Disconnect { account_id, review }).await?;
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
    let mut preferences = Preferences::load();
    let publisher_configured = crate::google::Google::new()?.publisher_configured();
    loop {
        let result = match read_line(&mut reader, &mut line).await? {
            Line::End => return Ok(()),
            Line::TooLong => Err(anyhow::anyhow!("Workspace request exceeds {MAX_REQUEST_BYTES} bytes")),
            Line::Request => match serde_json::from_slice::<Request>(&line) {
                Ok(request) => dispatch(&client, request, &mut startup_attempted, &mut preferences, publisher_configured).await,
                Err(error) => Err(error).context("Invalid workspace request"),
            },
        };
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                let message = format!("{error:#}");
                let timeout = message.to_ascii_lowercase();
                let message = if timeout.contains("timed out") || timeout.contains("deadline has elapsed") {
                    "The daemon did not respond in time. Retry connection using Refresh health or Refresh pending work. Saved details remain read-only; current account state is unknown. No work was discarded.".into()
                } else { message };
                serde_json::to_vec(&Failure { error: message })?
            }
        };
        output.write_all(&response).await?;
        output.write_all(b"\n").await?;
        output.flush().await?;
    }
}


pub fn launch_targeted(account: Option<String>, problem: String, entry: Option<String>) -> Result<()> {
    use std::{io::Read, os::unix::{fs::MetadataExt, net::UnixListener}, time::{Duration, Instant}};
    let engine = std::env::current_exe().context("Locate the Syncjetty engine")?;
    let bundle = engine.parent().context("Locate installed graphical bundle")?
        .join("syncjetty-workspace/syncjetty-workspace");
    let root = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("A private login runtime is required to acknowledge workspace navigation")?);
    let metadata = std::fs::symlink_metadata(&root)?;
    ensure!(root.is_absolute() && metadata.is_dir() && metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0,
        "Workspace navigation requires a private runtime directory owned by this user");
    let receipt = root.join(format!("syncjetty-route-{:016x}.sock", rand::random::<u64>()));
    let listener = UnixListener::bind(&receipt)?;
    listener.set_nonblocking(true)?;
    let result = (|| -> Result<()> {
        // The workspace outlives its launcher; inherited PTYs return EIO once
        // their terminal closes. Keep diagnostics in the systemd user journal.
        let mut command = std::process::Command::new("systemd-cat");
        command.args(["--identifier=syncjetty-workspace", "--"]).arg(&bundle)
            .stdin(Stdio::null());
        // Ozone initializes before the JavaScript host runs. Selecting it in
        // main.cjs alone can leave X11 with an accessibility tree but no window.
        if let Some(backend) = std::env::var_os("SYNCJETTY_WORKSPACE_BACKEND") {
            ensure!(backend == "wayland" || backend == "x11",
                "Unsupported SYNCJETTY_WORKSPACE_BACKEND. Choose wayland or x11, or unset it for automatic desktop selection.");
            command.arg(format!("--ozone-platform={}", backend.to_string_lossy()));
        }
        command.arg("--engine").arg(&engine).arg("--route-receipt").arg(&receipt).arg("--problem").arg(&problem);
        if let Some(account) = account { command.arg("--account").arg(account); }
        if let Some(entry) = entry { command.arg("--entry").arg(entry); }
        let mut child = command.spawn().with_context(|| format!("Launch graphical workspace at {}; install the graphical bundle alongside syncjetty", bundle.display()))?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let result = loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                    let mut response = String::new();
                    stream.take(16384).read_to_string(&mut response)?;
                    break if response == "ok" { Ok(()) } else { Err(anyhow::anyhow!("Workspace navigation refused: {response}. Open All accounts, refresh connection and select the affected account; no recovery choice was executed")) };
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => break Err(error.into()),
            }
            if let Some(status) = child.try_wait()? { if !status.success() { break Err(anyhow::anyhow!("Workspace launcher failed: {status}; install the graphical bundle and check display access")); } }
            if Instant::now() >= deadline { break Err(anyhow::anyhow!("Workspace did not acknowledge the selected review; check display/connection and open Syncjetty workspace manually")); }
            std::thread::sleep(Duration::from_millis(40));
        };
        std::thread::spawn(move || { let _ = child.wait(); });
        result
    })();
    let _ = std::fs::remove_file(receipt);
    result
}
