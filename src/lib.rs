mod engine;
mod filesystem;
pub mod google;
pub mod ipc;
pub mod tui;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::{collections::{HashMap, HashSet}, path::PathBuf, sync::Arc};
use tokio_util::sync::CancellationToken;
use zeroize::{Zeroize, ZeroizeOnDrop};

pub use engine::Engine;

pub const DEFAULT_CACHE_BYTES: u64 = 10 * 1024 * 1024 * 1024;
pub const DELETION_WARNING: &str = "Confirmed nonconflicting deletions will be permanent and automatic. Syncjetty keeps no recovery copy. Shared-content deletion can affect others. Cache eviction is never deletion. This read-only streamed drive cannot change or delete cloud files.";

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
pub struct Entry {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub parents: Vec<String>,
    pub modified_time: Option<String>,
    pub size: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
}
impl Entry {
    pub fn is_folder(&self) -> bool {
        self.mime_type == "application/vnd.google-apps.folder"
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
    #[serde(default)]
    pub replay_pending: bool,
    #[serde(default)]
    pub namespace_verified: bool,
    #[serde(default)]
    pub duplicate_names: HashSet<String>,
    #[serde(default)]
    pub verified_names: HashMap<String, String>,
}

impl Listing {
    pub fn namespace_available(&self) -> bool {
        self.namespace_verified || self.state == Discovery::Complete
    }

    pub fn hold_reason(&self, entry: &Entry) -> Option<String> {
        if entry.name.is_empty() || entry.name == "." || entry.name == ".." || entry.name.len() > 255 || entry.name.contains(['/', '\0']) {
            Some("Name held: Linux-incompatible name; explicit remote rename required".into())
        } else if self.duplicate_names.contains(&entry.name) {
            Some("Name held: duplicate sibling name; explicit remote rename required".into())
        } else if !self.namespace_available()
            || (self.state != Discovery::Complete && self.verified_names.get(&entry.id) != Some(&entry.name))
        {
            Some("Name held until complete directory discovery rules out duplicates; retry discovery".into())
        } else { None }
    }

    pub(crate) fn refresh_namespace(&mut self) {
        let mut names = HashSet::with_capacity(self.entries.len());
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
pub enum ContentState {
    Downloading,
    Cached { bytes: u64 },
    Failed(String),
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
pub struct Download {
    pub entry_id: String,
    pub version: Option<String>,
    pub state: ContentState,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Account {
    pub identity: Identity,
    pub mount_path: PathBuf,
    pub cache_bytes: u64,
    pub activated: bool,
    pub needs_reconnect: bool,
    pub listings: Vec<Listing>,
    #[serde(default)]
    pub mount: MountState,
    #[serde(default)]
    pub downloads: Vec<Download>,
    #[serde(default)]
    pub mount_identity: Option<(u64, u64)>,
}

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct Snapshot {
    pub accounts: Vec<Account>,
    pub authorizing: bool,
    pub notice: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub enum Command {
    Connect { reconnect: Option<String> },
    Cancel,
    Activate { account_id: String, mount_path: PathBuf, cache_bytes: u64, accept_deletion: bool },
    Browse { account_id: String, folder_id: String, more: bool },
    Mount { account_id: String },
    Unmount { account_id: String },
    Open { account_id: String, entry_id: String },
    RenameRemote { account_id: String, entry_id: String, name: String },
    InspectName { account_id: String, entry_id: String, destination: PathBuf },
    ReviewName { account_id: String, entry_id: String },
    Snapshot,
}

#[derive(Clone, Debug)]
pub enum ProviderError {
    Cancelled,
    Unauthorized,
    Unavailable,
    InvalidResponse,
    Configuration(String),
}
impl std::fmt::Display for ProviderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => write!(f, "Authorization cancelled"),
            Self::Unauthorized => write!(f, "Authorization expired, revoked, or lacks Drive read-only permission; reconnect this account"),
            Self::Unavailable => write!(f, "Google is unavailable; retry when online"),
            Self::InvalidResponse => write!(f, "Google returned incomplete or invalid metadata or file contents"),
            Self::Configuration(message) => write!(f, "{message}"),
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
    async fn list(&self, credentials: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError>;
    async fn start_changes(&self, credentials: &Credentials) -> Result<String, ProviderError>;
    async fn changes(&self, credentials: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError>;
    async fn name_metadata(&self, _: &Credentials, _: &str) -> Result<NameMetadata, ProviderError> {
        Err(ProviderError::Configuration("Remote name permissions are unavailable for this provider".into()))
    }
    async fn rename(&self, _: &Credentials, _: &NameMetadata, _: &str) -> Result<Entry, ProviderError> {
        Err(ProviderError::Configuration("Remote renaming is unavailable for this provider".into()))
    }
    /// Writes verified, complete contents to a new private partial path. On error,
    /// the caller must discard any partial file; it must never publish its contents.
    async fn download(&self, _credentials: &Credentials, _entry: &Entry, _destination: &std::path::Path) -> Result<(), ProviderError> {
        Err(ProviderError::Configuration("This provider supports metadata only; file downloads are unavailable.".into()))
    }
}

/// Secret Service in production; isolated credential storage in acceptance tests.
pub trait CredentialStore: Send + Sync {
    fn load(&self, account: &str) -> anyhow::Result<Credentials>;
    fn save(&self, account: &str, credentials: &Credentials) -> anyhow::Result<()>;
}

pub struct Dependencies {
    pub drive: Arc<dyn Drive>,
    pub credentials: Arc<dyn CredentialStore>,
}
