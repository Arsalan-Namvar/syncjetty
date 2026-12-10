mod engine;
mod filesystem;
pub mod google;
pub mod ipc;
pub mod notifications;
pub mod drives;
pub mod settings;
pub mod tray;
pub mod tui;
pub mod workspace;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{collections::{HashMap, HashSet}, path::PathBuf, sync::Arc};
use tokio_util::sync::CancellationToken;
use zeroize::{Zeroize, ZeroizeOnDrop};

pub use engine::Engine;

pub const DEFAULT_CACHE_BYTES: u64 = 10 * 1024 * 1024 * 1024;
pub const SHARED_DRIVES_ROOT: &str = "syncjetty-shared-drives";

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct SharedDrive {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub last_success: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct SharedDrivesPage {
    pub drives: Vec<SharedDrive>,
    pub next_page: Option<String>,
}
pub const SHARED_FOLDER_ID: &str = "syncjetty:shared-with-you";
pub const DELETION_WARNING: &str = "Confirmed nonconflicting deletions will be permanent and automatic, including large batches, without another approval threshold. Syncjetty keeps no recovery copy and does not use Drive Trash. Shared-content deletion can affect others. Cache eviction is never deletion. Saves are durable locally before upload; local disk failure can still lose pending work. Uncertain disappearance, lost roots/access, concurrent edits, and missing permanent-delete permission hold pending work instead of deleting content.";

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct Identity {
    pub id: String,
    pub email: String,
    pub name: String,
    pub root_id: String,
}

// Never serialize secrets into control responses or include them in Debug output.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Credentials {
    pub access_token: String,
    pub refresh_token: String,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct EntryAccess {
    pub shared_with_me: bool,
    pub owners: Vec<String>,
    pub can_edit: bool,
    pub can_add_children: bool,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutDetails {
    pub target_id: String,
    pub target_mime_type: String,
    pub target_resource_key: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub parents: Vec<String>,
    pub modified_time: Option<String>,
    pub size: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    /// Provider checksum of ordinary-file contents, independent of metadata versions.
    #[serde(default)]
    pub content_revision: Option<String>,
    #[serde(default)]
    pub access: Option<EntryAccess>,
    #[serde(default)]
    pub shortcut: Option<ShortcutDetails>,
}
impl Entry {
    pub fn is_folder(&self) -> bool {
        self.mime_type == "application/vnd.google-apps.folder"
    }
    pub fn is_shortcut(&self) -> bool {
        self.mime_type == "application/vnd.google-apps.shortcut"
    }
    pub fn is_shared_root(&self) -> bool {
        self.is_folder() && self.access.as_ref().is_some_and(|access| access.shared_with_me)
    }
    pub fn native_kind(&self) -> Option<(&'static str, &'static str, &'static str)> {
        match self.mime_type.as_str() {
            "application/vnd.google-apps.document" => Some(("gdoc", "document", "Google Docs browser link")),
            "application/vnd.google-apps.spreadsheet" => Some(("gsheet", "spreadsheets", "Google Sheets browser link")),
            "application/vnd.google-apps.presentation" => Some(("gslides", "presentation", "Google Slides browser link")),
            _ => None,
        }
    }
    pub fn mount_name(&self) -> std::borrow::Cow<'_, str> {
        match self.native_kind() { Some((suffix, _, _)) => std::borrow::Cow::Owned(format!("{}.{}", self.name, suffix)), None => std::borrow::Cow::Borrowed(&self.name) }
    }
    pub fn native_url(&self) -> Option<String> {
        let (_, route, _) = self.native_kind()?;
        let mut url = url::Url::parse(&format!("https://docs.google.com/{route}/d/")).ok()?;
        url.path_segments_mut().ok()?.pop_if_empty().push(&self.id).push("edit");
        Some(url.into())
    }
    pub fn browser_link(&self, account_id: &str) -> Option<Vec<u8>> {
        let (_, _, kind) = self.native_kind()?;
        serde_json::to_vec(&serde_json::json!({"version":1,"kind":kind,"account_id":account_id,"entry_id":self.id,"url":self.native_url()?,"offline_editing":false})).ok()
    }
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Page {
    pub entries: Vec<Entry>,
    pub next_page: Option<String>,
    pub incomplete: bool,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct MetadataChange {
    pub id: String,
    /// With `removed`, present metadata positively confirms current trash. Absent
    /// metadata is access uncertainty; a provider 404 never confirms deletion.
    pub entry: Option<Entry>,
    pub removed: bool,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct ChangesPage {
    pub changes: Vec<MetadataChange>,
    pub next_page: Option<String>,
    pub new_start: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub enum Discovery {
    NotStarted,
    Loading,
    Partial,
    Complete,
    Failed(String),
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Listing {
    pub folder_id: String,
    pub entries: Vec<Entry>,
    pub state: Discovery,
    pub next_page: Option<String>,
    pub last_success: Option<u64>,
    #[serde(default)]
    pub incomplete: bool,
    #[serde(default)]
    pub change_cursor: Option<String>,
    /// Start of a changes check retained while uncertain observations need replay.
    #[serde(default)]
    pub retry_cursor: Option<String>,
    #[serde(default)]
    pub replay_pending: bool,
    #[serde(default)]
    pub namespace_verified: bool,
    #[serde(default)]
    pub duplicate_names: HashSet<String>,
    #[serde(default)]
    pub verified_names: HashMap<String, String>,
    #[serde(default)]
    pub represented_collisions: HashSet<String>,
}

impl Listing {
    pub fn namespace_available(&self) -> bool {
        self.namespace_verified || self.state == Discovery::Complete
    }

    pub fn hold_reason(&self, entry: &Entry) -> Option<String> {
        self.name_problem_reason(entry).map(str::to_owned).or_else(|| {
            (!self.namespace_available()
                || (self.state != Discovery::Complete && self.verified_names.get(&entry.id) != Some(&entry.name)))
                .then(|| "Name held until complete directory discovery rules out duplicates; retry discovery".into())
        })
    }

    fn name_problem_reason(&self, entry: &Entry) -> Option<&'static str> {
        let represented = entry.mount_name();
        if entry.name.is_empty() || entry.name == "." || entry.name == ".." || entry.name.len() > 255 || entry.name.as_bytes().contains(&b'/') || entry.name.as_bytes().contains(&0) {
            Some("Name held: Linux-incompatible name; explicit remote rename required")
        } else if self.duplicate_names.contains(&entry.name) {
            Some("Name held: duplicate sibling name; explicit remote rename required")
        } else if represented.len() > 255 {
            Some("Name held: browser-link basename exceeds Linux limit; explicit remote rename required")
        } else if self.represented_collisions.contains(represented.as_ref()) {
            Some("Name held: represented sibling names collide; explicit remote rename required")
        } else { None }
    }

    pub(crate) fn refresh_namespace(&mut self) {
        let mut names = HashSet::with_capacity(self.entries.len());
        let mut represented = HashSet::with_capacity(self.entries.len());
        self.represented_collisions.clear();
        for entry in &self.entries {
            let name = entry.mount_name();
            if !represented.insert(name.clone()) { self.represented_collisions.insert(name.into_owned()); }
        }
        self.duplicate_names.clear();
        for entry in &self.entries {
            if !names.insert(entry.name.as_str()) {
                self.duplicate_names.insert(entry.name.clone());
            }
        }
        if self.state == Discovery::Complete {
            self.namespace_verified = true;
            self.verified_names = self.entries.iter()
                .filter(|entry| !self.duplicate_names.contains(&entry.name))
                .map(|entry| (entry.id.clone(), entry.name.clone())).collect();
        }
    }
}

#[derive(Clone, Serialize, Deserialize, Debug, Default, PartialEq, Eq)]
pub enum MountState {
    #[default]
    Unmounted,
    Mounting,
    Mounted,
    Failed(String),
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub enum PinState {
    Queued,
    Downloading { bytes: u64, total: u64 },
    Available { bytes: u64 },
    Error(String),
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct FilePin {
    pub entry_id: String,
    pub state: PinState,
    #[serde(default)]
    pub progress: Option<PinProgress>,
}

#[derive(Clone, Serialize, Deserialize, Debug, Default, PartialEq, Eq)]
pub struct PinProgress {
    pub entries: Vec<PinEntry>,
    pub exceptions: Vec<PinException>,
    pub discovery_complete: bool,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct PinEntry {
    pub entry_id: String,
    pub state: PinState,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct PinException {
    pub entry_id: String,
    pub reason: String,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub enum ContentState {
    Downloading,
    Cached { bytes: u64 },
    Evicted,
    Failed(String),
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct Download {
    pub entry_id: String,
    pub version: Option<String>,
    pub state: ContentState,
    #[serde(default)]
    pub completed_entry: Option<Entry>,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct RemoteFile {
    pub entry: Entry,
    pub revision: String,
    pub can_edit: bool,
    pub can_add_children: bool,
}

#[derive(Clone, Debug)]
pub struct UploadRequest {
    pub entry: Entry,
    pub expected_revision: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub enum UploadState { Pending, Uploading, Uploaded, Failed(String) }

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct PendingUpload {
    pub entry_id: String,
    pub remote_id: Option<String>,
    pub parent_id: String,
    pub generation: u64,
    pub state: UploadState,
    pub baseline: Option<RemoteFile>,
    pub entry: Entry,
    pub committed_generation: u64,
    #[serde(default)]
    pub attempt_generation: Option<u64>,
    #[serde(default)]
    pub write_denied: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub enum ConflictChoice { KeepLocal, KeepDrive, KeepBoth }

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct ConflictReview {
    pub local: Entry,
    pub local_generation: u64,
    pub local_digest: String,
    pub remote: RemoteFile,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct DeletionRemote {
    pub file: RemoteFile,
    pub trashed: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub enum DeletionChoice { DeleteBoth, KeepEdited }

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct DeletionReview {
    pub account_id: String,
    pub local: Entry,
    pub local_generation: u64,
    pub local_digest: Option<String>,
    pub remote: DeletionRemote,
    #[serde(default)]
    pub restored: Option<RemoteFile>,
    pub local_deleted: bool,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct DeletionJournal {
    pub choice: DeletionChoice,
    pub original: DeletionReview,
    pub source: String,
    pub digest: String,
    pub destination: Entry,
    pub attempted: bool,
    pub result: Option<RemoteFile>,
    pub deleted: bool,
}

/// Durable intent and immutable sources survive uncertain provider completion.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct ConflictJournal {
    pub choice: ConflictChoice,
    pub original: ConflictReview,
    pub local_source: String,
    pub copies: Vec<ConflictCopy>,
    pub drive_source: Option<String>,
    pub drive_digest: Option<String>,
    pub drive_remote: Option<RemoteFile>,
    #[serde(default)]
    pub rename_from: Option<RemoteFile>,
    #[serde(default)]
    pub rename_result: Option<RemoteFile>,
    pub original_attempt: Option<RemoteFile>,
    pub original_result: Option<RemoteFile>,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct ConflictCopy {
    pub source: String,
    pub digest: String,
    pub remote: RemoteFile,
    pub entry: Entry,
    pub attempted: bool,
    pub completed: Option<RemoteFile>,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct PendingConflict {
    pub entry_id: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ConflictReview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal: Option<ConflictJournal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_review: Option<DeletionReview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion_journal: Option<DeletionJournal>,
}

/// Acknowledged local namespace intent, distinct from cache eviction.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct PendingNamespace {
    pub entry_id: String,
    pub original: Entry,
    pub baseline: Option<RemoteFile>,
    pub desired: Option<Entry>,
    pub error: Option<String>,
    pub attempted: bool,
    #[serde(default)]
    pub observed: Option<RemoteFile>,
}

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct CacheUsage {
    pub evictable_bytes: u64,
    pub protected_bytes: u64,
    pub reclaimable_bytes: u64,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Account {
    pub identity: Identity,
    pub mount_path: PathBuf,
    pub cache_bytes: u64,
    #[serde(default)]
    pub cache_usage: CacheUsage,
    /// Persistent logical recency, keyed by private cache filename.
    #[serde(default)]
    pub cache_access: HashMap<String, u64>,
    pub activated: bool,
    pub needs_reconnect: bool,
    #[serde(default)]
    pub work_offline: bool,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub checking: bool,
    #[serde(default)]
    pub last_successful_check: Option<u64>,
    #[serde(default)]
    pub check_error: Option<String>,
    pub listings: Vec<Listing>,
    #[serde(default)]
    pub mount: MountState,
    #[serde(default)]
    pub downloads: Vec<Download>,
    #[serde(default)]
    pub mount_identity: Option<(u64, u64)>,
    #[serde(default)]
    pub uploads: Vec<PendingUpload>,
    #[serde(default)]
    pub conflicts: Vec<PendingConflict>,
    #[serde(default)]
    pub remote_files: Vec<RemoteFile>,
    #[serde(default)]
    pub discovery_holds: HashMap<String, String>,
    #[serde(default)]
    pub pending_deletions: Vec<Entry>,
    #[serde(default)]
    pub cached_entries: Vec<Entry>,
    #[serde(default)]
    pub shared_drives: Vec<SharedDrive>,
    #[serde(default)]
    pub shared_drive_check: Option<u64>,
    #[serde(default)]
    pub shared_drive_error: Option<String>,
    /// Folder identity to change-log scope; an empty scope denotes the user log.
    #[serde(default)]
    pub change_scopes: HashMap<String, String>,
    #[serde(default)]
    pub namespace_changes: Vec<PendingNamespace>,
    #[serde(default)]
    pub shortcut_targets: Vec<Entry>,
    #[serde(default)]
    pub shortcut_errors: HashMap<String, String>,
    #[serde(default)]
    pub pinned_shortcuts: Vec<String>,
    #[serde(default)]
    pub pins: Vec<FilePin>,
}

impl Account {
    pub(crate) fn entry_hold(&self, listing: &Listing, entry: &Entry) -> Option<String> {
        if listing.folder_id == self.identity.root_id && matches!(entry.mount_name().as_ref(), "Shared with you" | ".syncjetty-targets") {
            Some("Reserved streamed section name; remote rename needed".into())
        } else { listing.hold_reason(entry) }
    }

    pub(crate) fn entry_name_problem(&self, listing: &Listing, entry: &Entry) -> Option<&'static str> {
        if listing.folder_id == self.identity.root_id && matches!(entry.mount_name().as_ref(), "Shared with you" | ".syncjetty-targets") {
            Some("Reserved streamed section name; remote rename needed")
        } else { listing.name_problem_reason(entry) }
    }
}

/// A review token covers pending state and the exact recoverable local bytes.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct DisconnectReview {
    pub identity: Identity,
    pub mount_path: PathBuf,
    pub mount: MountState,
    pub pending_uploads: usize,
    pub conflicts: usize,
    pub namespace_changes: usize,
    pub revision: String,
    pub export: Option<DisconnectExport>,
    pub removing: bool,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct DisconnectExport {
    pub destination: PathBuf,
    pub manifest_digest: String,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct DisconnectContent {
    pub entry: Entry,
    pub role: String,
    pub file: String,
    pub bytes: u64,
    pub sha256: String,
}

/// Recovery instructions and real content files, never a claim of cloud completion.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct DisconnectManifest {
    pub identity: Identity,
    pub revision: String,
    pub contents: Vec<DisconnectContent>,
    pub uploads: Vec<PendingUpload>,
    pub conflicts: Vec<PendingConflict>,
    pub namespace_changes: Vec<PendingNamespace>,
    pub pending_deletions: Vec<Entry>,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct DisconnectRemoval {
    pub identity: Identity,
    pub revision: String,
    pub export: Option<DisconnectExport>,
    pub cache_files: Vec<String>,
    pub credentials_removed: bool,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct AuthorizationOperation {
    pub id: String,
    pub reconnect: Option<String>,
}

/// A settled attempt's own committed identity; absence means failure or cancellation.
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct AuthorizationOutcome {
    pub operation_id: String,
    pub account_id: Option<String>,
    #[serde(default)]
    pub notice: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct Snapshot {
    pub accounts: Vec<Account>,
    pub authorizing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_operation: Option<AuthorizationOperation>,
    /// One-use receipt returned only by ReserveAuthorization; never starts consent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_reservation: Option<AuthorizationOperation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authorization_outcomes: Vec<AuthorizationOutcome>,
    pub notice: Option<String>,
    #[serde(default)]
    pub notifications: notifications::DeliveryState,
    #[serde(default)]
    pub disconnect_reviews: Vec<DisconnectReview>,
    #[serde(default)]
    pub disconnect_removals: Vec<DisconnectRemoval>,
    /// Desktop publication is independent of whether the filesystem is usable.
    #[serde(default)]
    pub drive_presentation_error: Option<String>,
    #[serde(default)]
    pub drive_unmount_errors: HashMap<String, String>,
}

/// A metadata-only projection of the durable engine state; never contacts Drive.
#[derive(Clone, Debug)]
pub struct SearchResults {
    pub entries: Vec<SearchResult>,
    pub accounts: Vec<SearchAccount>,
}

#[derive(Clone, Debug)]
pub struct SearchAccount {
    pub account_id: String,
    pub email: String,
    pub status: String,
}

#[derive(Clone, Debug)]
pub struct SearchResult {
    pub account_id: String,
    pub account_email: String,
    pub entry_id: String,
    pub name: String,
    pub location: String,
    pub kind: String,
    pub status: String,
    pub can_open: bool,
    pub can_reveal: bool,
    pub can_pin: bool,
    pub pinned: bool,
    pub shortcut: bool,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub enum Command {
    Connect { reconnect: Option<String> },
    ReserveAuthorization { reconnect: Option<String> },
    ConnectAuthorization { operation_id: String, reconnect: Option<String> },
    CancelAuthorization { operation_id: String, reconnect: Option<String> },
    CancelAuthorizationAttempt { operation_id: String, reconnect: Option<String> },
    Cancel,
    Activate { account_id: String, mount_path: PathBuf, cache_bytes: u64, accept_deletion: bool },
    Browse { account_id: String, folder_id: String, more: bool },
    Mount { account_id: String },
    Unmount { account_id: String },
    ReviewDisconnect { account_id: String },
    ExportDisconnect { account_id: String, review: String, destination: PathBuf },
    Disconnect { account_id: String, review: String },
    OpenStorage { account_id: String },
    Open { account_id: String, entry_id: String },
    Reveal { account_id: String, entry_id: String },
    RenameRemote { account_id: String, entry_id: String, reviewed: Entry, name: String },
    InspectName { account_id: String, entry_id: String, reviewed: Entry, destination: PathBuf },
    ReviewName { account_id: String, entry_id: String },
    SyncNow { account_id: String },
    ReviewConflict { account_id: String, entry_id: String },
    ResolveConflict { account_id: String, entry_id: String, review: ConflictReview, choice: ConflictChoice },
    ReviewDeletionConflict { account_id: String, entry_id: String },
    ResolveDeletionConflict { account_id: String, entry_id: String, review: DeletionReview, choice: DeletionChoice },
    RenameLocal { account_id: String, entry_id: String, parent_id: String, name: String, replace: bool },
    DeleteLocal { account_id: String, entry_id: String },
    ResolveNamespace { account_id: String, entry_id: String, local: Entry, remote: RemoteFile, keep_local: bool },
    SetOffline { account_id: String, offline: bool },
    SetPaused { account_id: String, paused: bool },
    SetCacheBudget { account_id: String, cache_bytes: u64 },
    CleanCache { account_id: String },
    OpenNativePath { path: PathBuf },
    ResolveShortcut { account_id: String, entry_id: String },
    PinShortcut { account_id: String, entry_id: String, pinned: bool },
    PinFile { account_id: String, entry_id: String, pinned: bool },
    Snapshot,
    Quit,
}

#[derive(Clone, Debug)]
pub enum ProviderError {
    Cancelled,
    Unauthorized,
    Unavailable,
    InvalidResponse,
    Configuration(String),
    PermissionDenied(String),
    Conflict,
    NotFound,
}
impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "Authorization cancelled"),
            Self::Unauthorized => write!(f, "Authorization expired, revoked, or lacks Drive read-only permission; reconnect this account"),
            Self::Unavailable => write!(f, "Google is unavailable; retry when online"),
            Self::InvalidResponse => write!(f, "Google returned incomplete or invalid metadata or file contents"),
            Self::Configuration(message) => write!(f, "{message}"),
            Self::PermissionDenied(message) => write!(f, "Permission denied: {message}"),
            Self::Conflict => write!(f, "Remote state changed; pending conflict requires review"),
            Self::NotFound => write!(f, "Remote entry is unavailable or missing"),
        }
    }
}
impl std::error::Error for ProviderError {}

#[derive(Clone, Debug)]
pub struct NameMetadata {
    pub entry: Entry,
    pub can_rename: bool,
    pub can_download: bool,
    /// Strong provider-issued entity tag for the same metadata representation;
    /// never a Drive version number. Missing validators permit inspection only.
    pub revision: Option<String>,
}

/// External Google adapter. Content is published by the caller only after download succeeds.
#[async_trait]
pub trait Drive: Send + Sync {
    async fn authorize(&self, cancel: CancellationToken) -> Result<(Identity, Credentials), ProviderError>;
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError>;
    /// Positively verify the selected folder's current identity and access.
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError>;
    async fn list(&self, credentials: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError>;
    async fn list_shared(&self, _credentials: &Credentials, _page: Option<&str>) -> Result<Page, ProviderError> {
        Err(ProviderError::Configuration("Shared-folder discovery is unavailable for this provider".into()))
    }
    async fn start_changes(&self, credentials: &Credentials) -> Result<String, ProviderError>;
    async fn changes(&self, credentials: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError>;
    async fn shared_drives(&self, _: &Credentials, _: Option<&str>) -> Result<SharedDrivesPage, ProviderError> {
        Ok(SharedDrivesPage { drives: vec![], next_page: None })
    }
    async fn list_in_drive(&self, credentials: &Credentials, folder: &str, page: Option<&str>, drive_id: Option<&str>) -> Result<Page, ProviderError> {
        if drive_id.is_some() { return Err(ProviderError::Configuration("Shared Drive inventories unavailable for this provider".into())); }
        self.list(credentials, folder, page).await
    }
    async fn start_drive_changes(&self, credentials: &Credentials, drive_id: Option<&str>) -> Result<String, ProviderError> {
        if drive_id.is_some() { return Err(ProviderError::Configuration("Shared Drive change tracking unavailable for this provider".into())); }
        self.start_changes(credentials).await
    }
    async fn drive_changes(&self, credentials: &Credentials, cursor: &str, drive_id: Option<&str>) -> Result<ChangesPage, ProviderError> {
        if drive_id.is_some() { return Err(ProviderError::Configuration("Shared Drive change tracking unavailable for this provider".into())); }
        self.changes(credentials, cursor).await
    }
    async fn name_metadata(&self, _: &Credentials, _: &str) -> Result<NameMetadata, ProviderError> {
        Err(ProviderError::Configuration("Remote name permissions are unavailable for this provider".into()))
    }
    async fn rename(&self, _: &Credentials, _: &NameMetadata, _: &str) -> Result<Entry, ProviderError> {
        Err(ProviderError::Configuration("Remote renaming is unavailable for this provider".into()))
    }
    /// Revalidate access and current type by remote identity; never export document contents.
    async fn native_document(&self, _credentials: &Credentials, _id: &str) -> Result<Entry, ProviderError> {
        Err(ProviderError::Configuration("Native-document access validation is unavailable for this provider".into()))
    }
    /// Resolve one shortcut hop using only this account's credentials.
    async fn shortcut_target(&self, _credentials: &Credentials, _shortcut: &Entry) -> Result<Entry, ProviderError> {
        Err(ProviderError::Configuration("Shortcut target resolution is unavailable for this provider".into()))
    }
    /// Writes verified, complete contents to a new private partial path. On error,
    async fn download(&self, _credentials: &Credentials, _entry: &Entry, _destination: &std::path::Path) -> Result<(), ProviderError> {
        Err(ProviderError::Configuration("This provider supports metadata only; file downloads are unavailable.".into()))
    }
    async fn inspect(&self, _credentials: &Credentials, _entry_id: &str) -> Result<RemoteFile, ProviderError> {
        Err(ProviderError::Configuration("Provider write inspection unavailable".into()))
    }
    /// Inspect a present or positively trashed identity; 404 remains uncertainty.
    async fn inspect_deletion(&self, credentials: &Credentials, id: &str) -> Result<DeletionRemote, ProviderError> {
        Ok(DeletionRemote { file: self.inspect(credentials, id).await?, trashed: false })
    }
    async fn delete_conflict_file(&self, credentials: &Credentials, expected: &DeletionRemote) -> Result<(), ProviderError> {
        if expected.trashed { return Err(ProviderError::Configuration("Trashed-file permanent deletion unavailable for this provider".into())); }
        if self.mutate_namespace(credentials, &expected.file, None).await?.is_some() { return Err(ProviderError::InvalidResponse); }
        Ok(())
    }
    async fn reserve_id(&self, _credentials: &Credentials) -> Result<String, ProviderError> {
        Err(ProviderError::Configuration("Provider identity reservation unavailable".into()))
    }
    async fn upload(&self, _credentials: &Credentials, _request: &UploadRequest, _source: &std::path::Path) -> Result<RemoteFile, ProviderError> {
        Err(ProviderError::Configuration("Provider uploads unavailable".into()))
    }
    /// Conditional identity-preserving rename/move, or permanent deletion when desired is None.
    /// Folder deletion additionally requires atomic rejection of nonempty folders;
    /// a preflight listing is insufficient. Providers without that guarantee must hold it.
    async fn mutate_namespace(&self, _: &Credentials, _: &RemoteFile, _: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        Err(ProviderError::Configuration("Provider namespace mutations unavailable".into()))
    }
}

/// Secret Service in production; isolated credential storage in acceptance tests.
pub trait CredentialStore: Send + Sync {
    fn load(&self, account: &str) -> anyhow::Result<Credentials>;
    fn save(&self, account: &str, credentials: &Credentials) -> anyhow::Result<()>;
    /// Idempotently remove only this account. Errors must not remove other identities.
    fn remove(&self, account: &str) -> anyhow::Result<()>;
}

pub struct Dependencies {
    pub drive: Arc<dyn Drive>,
    pub credentials: Arc<dyn CredentialStore>,
}

/// Available local storage, independent of provider connectivity.
pub trait DiskSpace: Send + Sync {
    fn available_bytes(&self, path: &std::path::Path) -> std::io::Result<u64>;
}
