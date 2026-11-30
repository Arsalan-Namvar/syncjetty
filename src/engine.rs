use crate::*;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, params};
use std::{collections::HashMap, fs, os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt}, path::{Path, Component}, sync::{Weak, Mutex as StdMutex}, time::{SystemTime, UNIX_EPOCH}};
use tokio::sync::Mutex;
#[path = "stream.rs"]
mod stream;
#[path = "uploads.rs"]
mod uploads;
#[path = "discovery.rs"]
mod discovery;
#[path = "shared_drives.rs"]
mod shared_drives;
use discovery::{apply_observations, reconcile_observed_entry};

#[derive(Clone)]
pub struct Engine(Arc<Shared>);
pub(crate) struct EngineRef(Weak<Shared>);
impl EngineRef {
    pub(crate) fn upgrade(&self) -> Option<Engine> { self.0.upgrade().map(Engine) }
}
struct Shared {
    state: Mutex<State>,
    publication: Mutex<()>,
    dependencies: Dependencies,
    mounts: StdMutex<HashMap<String, MountedSession>>,
    lifecycle: Mutex<()>,
    content: StdMutex<HashMap<(String, String), Arc<Mutex<()>>>>,
    stopping: std::sync::atomic::AtomicBool,
    cache: PathBuf,
    sync: Mutex<()>,
    sync_worker_started: std::sync::atomic::AtomicBool,
}
struct MountedSession {
    session: fuser::BackgroundSession,
    namespace: Arc<StdMutex<crate::filesystem::Namespace>>,
}

struct State {
    database: Connection,
    snapshot: Snapshot,
    authorization: CancellationToken,
    generation: u64,
}
impl State {
    fn persist(&mut self) -> Result<()> {
        let json = serde_json::to_string(&self.snapshot)?;
        if let Err(error) = self.database.execute("INSERT INTO state(id, snapshot) VALUES(1, ?1) ON CONFLICT(id) DO UPDATE SET snapshot=excluded.snapshot", params![json]) {
            // Never expose approval or completed discovery that was not committed.
            let durable: Option<String> = self.database.query_row("SELECT snapshot FROM state WHERE id=1", [], |row| row.get(0)).ok();
            if let Some(durable) = durable {
                self.snapshot = serde_json::from_str(&durable)?;
            } else {
                self.snapshot = Snapshot::default();
            }
            self.authorization.cancel();
            self.generation += 1;
            self.snapshot.authorizing = false;
            for listing in self.snapshot.accounts.iter_mut().flat_map(|a| &mut a.listings) {
                if listing.state == Discovery::Loading {
                    listing.state = Discovery::Failed("Local storage commit failed; last durable entries retained. Retry after fixing storage.".into());
                }
            }
            return Err(error.into());
        }
        Ok(())
    }
}

impl Engine {
    /// The daemon owns the exclusive state-directory lock. No network work during open.
    pub fn open(path: &Path, dependencies: Dependencies) -> Result<Self> {
        if !path.exists() {
            fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(path)?;
        }
        let metadata = fs::symlink_metadata(path)?;
        anyhow::ensure!(metadata.is_file() && !metadata.file_type().is_symlink(), "State database must be a regular file");
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let database = Connection::open(path)?;
        database.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; CREATE TABLE IF NOT EXISTS state (id INTEGER PRIMARY KEY CHECK(id=1), snapshot TEXT NOT NULL);")?;
        let mut snapshot: Snapshot = {
            let mut statement = database.prepare("SELECT snapshot FROM state WHERE id=1")?;
            let mut rows = statement.query([])?;
            match rows.next()? {
                Some(row) => serde_json::from_str(&row.get::<_, String>(0)?).context("State cannot be decoded; preserved without resetting")?,
                None => Snapshot::default(),
            }
        };
        snapshot.authorizing = false;
        for account in &mut snapshot.accounts {
            account.mount = MountState::Unmounted;
            for upload in &mut account.uploads {
                if matches!(upload.state, UploadState::Uploading) { upload.state = UploadState::Pending; }
            }
            for download in &mut account.downloads {
                if matches!(download.state, ContentState::Downloading) {
                    download.state = ContentState::Failed("Download interrupted; open again to retry. No partial content is valid.".into());
                }
            }
        }
        for listing in snapshot.accounts.iter_mut().flat_map(|a| &mut a.listings) {
            listing.refresh_namespace();
            if listing.state == Discovery::Loading {
                listing.state = Discovery::Failed("Discovery interrupted; retry. Last-known entries are retained.".into());
            }
        }
        let mut state = State { database, snapshot, authorization: CancellationToken::new(), generation: 0 };
        state.persist()?;
        let cache = path.with_extension("cache");
        fs::create_dir_all(&cache)?;
        let metadata = fs::symlink_metadata(&cache)?;
        anyhow::ensure!(metadata.is_dir() && !metadata.file_type().is_symlink() && metadata.uid() == unsafe { libc::geteuid() }, "Cache must be a private directory owned by this user");
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o700))?;
        Ok(Self(Arc::new(Shared { state: Mutex::new(state), publication: Mutex::new(()), dependencies, mounts: StdMutex::new(HashMap::new()), lifecycle: Mutex::new(()), content: StdMutex::new(HashMap::new()), stopping: std::sync::atomic::AtomicBool::new(false), cache, sync: Mutex::new(()), sync_worker_started: std::sync::atomic::AtomicBool::new(false) })))
    }

    /// Connect and Browse enqueue bounded work; consumers poll Snapshot for progress.
    pub async fn command(&self, command: Command) -> Result<Snapshot> {
        let _publication = if matches!(command, Command::Cancel | Command::Connect { .. }) {
            Some(self.0.publication.lock().await)
        } else { None };
        let mut state = self.0.state.lock().await;
        match command {
            Command::OpenNativePath { path } => {
                drop(state);
                let engine = self.clone();
                tokio::spawn(async move {
                    let result = engine.open_native_path(&path).await;
                    if let Err(error) = &result {
                        let mut state = engine.0.state.lock().await;
                        state.snapshot.notice = Some(format!("Cannot open Google document: {error:#}")); state.persist()?;
                    }
                    result
                }).await??;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::Snapshot => {},
            Command::ReviewName { account_id, entry_id } => {
                drop(state); self.resolve_name_owned(account_id, entry_id, None, None).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::RenameRemote { account_id, entry_id, name } => {
                drop(state); self.resolve_name_owned(account_id, entry_id, Some(name), None).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::InspectName { account_id, entry_id, destination } => {
                drop(state); self.resolve_name_owned(account_id, entry_id, None, Some(destination)).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::SyncNow { account_id } => {
                anyhow::ensure!(state.snapshot.accounts.iter().any(|account| account.identity.id == account_id && account.activated), "Unknown activated account");
                self.enqueue_sync(account_id);
            },
            Command::Mount { account_id } => {
                anyhow::ensure!(!self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine shutdown in progress");
                let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Unknown account")?;
                anyhow::ensure!(account.activated, "Review and activate the account first");
                if !matches!(account.mount, MountState::Mounted | MountState::Mounting) {
                    account.mount = MountState::Mounting;
                    state.persist()?;
                    self.enqueue_mount(account_id);
                }
            },
            Command::Unmount { account_id } => {
                anyhow::ensure!(state.snapshot.accounts.iter().any(|a| a.identity.id == account_id), "Unknown account");
                let engine = self.clone();
                tokio::spawn(async move { engine.unmount_account(&account_id).await; });
            },
            Command::Open { account_id, entry_id } => {
                anyhow::ensure!(!self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine shutdown in progress");
                anyhow::ensure!(state.snapshot.accounts.iter().any(|a| a.identity.id == account_id && matches!(a.mount, MountState::Mounted)), "Mount this account before opening files (M)");
                let engine = self.clone();
                tokio::spawn(async move {
                    if let Err(error) = engine.open_default(&account_id, &entry_id).await {
                        let mut state = engine.0.state.lock().await;
                        state.snapshot.notice = Some(format!("Cannot open file: {error:#}"));
                        let _ = state.persist();
                    }
                });
            },
            Command::Cancel => {
                if !state.snapshot.authorizing {
                    state.snapshot.notice = Some("No authorization is pending; any completed account connection is retained".into());
                    state.persist()?;
                    return Ok(state.snapshot.clone());
                }
                state.authorization.cancel();
                state.generation += 1;
                state.snapshot.authorizing = false;
                state.snapshot.notice = Some("Authorization cancelled; existing accounts are unchanged".into());
                state.persist()?;
            },
            Command::Connect { reconnect } => {
                anyhow::ensure!(!state.snapshot.accounts.iter().flat_map(|a| &a.listings).any(|l| l.state == Discovery::Loading), "Wait for metadata discovery to finish before connecting");
                anyhow::ensure!(!state.snapshot.authorizing, "Authorization already in progress; Esc cancels");
                if let Some(id) = &reconnect {
                    anyhow::ensure!(state.snapshot.accounts.iter().any(|a| &a.identity.id == id), "Unknown account");
                } else {
                    anyhow::ensure!(state.snapshot.accounts.len() < 4, "At most four accounts can be connected");
                }
                state.authorization = CancellationToken::new();
                state.generation += 1;
                let generation = state.generation;
                let cancel = state.authorization.clone();
                state.snapshot.authorizing = true;
                state.snapshot.notice = Some("Complete authorization in the system browser; Esc cancels".into());
                state.persist()?;
                let engine = self.clone();
                tokio::spawn(async move { engine.authorize(generation, cancel, reconnect).await; });
            },
            Command::Activate { account_id, mount_path, cache_bytes, accept_deletion } => {
                anyhow::ensure!(!self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine shutdown in progress");
                anyhow::ensure!(accept_deletion, "Explicit permanent-deletion acknowledgement required");
                anyhow::ensure!(cache_bytes > 0 && cache_bytes <= i64::MAX as u64, "Cache budget must be a positive byte count");
                let index = state.snapshot.accounts.iter().position(|a| a.identity.id == account_id).context("Unknown account")?;
                anyhow::ensure!(!matches!(state.snapshot.accounts[index].mount, MountState::Mounted | MountState::Mounting), "Safely unmount this account before reapproving its location (U)");
                let mount_path = empty_mount(&mount_path)?;
                anyhow::ensure!(!state.snapshot.accounts.iter().any(|a| a.identity.id != account_id && a.activated && (a.mount_path.starts_with(&mount_path) || mount_path.starts_with(&a.mount_path))), "Mount locations must be separate dedicated directories");
                let account = &mut state.snapshot.accounts[index];
                let metadata = fs::metadata(&mount_path)?;
                account.mount_identity = Some((metadata.dev(), metadata.ino()));
                account.mount = MountState::Mounting;
                account.mount_path = mount_path;
                account.cache_bytes = cache_bytes;
                account.activated = true;
                state.snapshot.notice = Some("Activation approved. Local saves are durable pending uploads; cloud completion is separate. Local disk failure can lose work before upload.".into());
                state.persist()?;
                self.enqueue_mount(account_id);
                self.start_sync_worker();
            },
            Command::Browse { account_id, folder_id, more } => {
                anyhow::ensure!(!state.snapshot.authorizing, "Finish or cancel authorization before browsing");
                let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Unknown account")?;
                anyhow::ensure!(account.activated, "Review and activate the account first");
                anyhow::ensure!(!account.needs_reconnect, "Reconnect this account before retrying");
                anyhow::ensure!(!account.listings.iter().any(|l| l.state == Discovery::Loading), "Account discovery is already loading; wait before browsing another folder");
                anyhow::ensure!(folder_id == SHARED_DRIVES_ROOT || folder_id == account.identity.root_id || account.shared_drives.iter().any(|drive| drive.id == folder_id) || account.listings.iter().flat_map(|l| &l.entries).any(|e| e.id == folder_id && e.is_folder()), "Folder not discovered in this account");
                let index = match account.listings.iter().position(|l| l.folder_id == folder_id) {
                    Some(index) => index,
                    None => {
                        account.listings.push(Listing { folder_id: folder_id.clone(), entries: Vec::new(), state: Discovery::NotStarted, next_page: None, last_success: None, incomplete: false, change_cursor: None, retry_cursor: None, replay_pending: false, namespace_verified: false, duplicate_names: Default::default(), verified_names: Default::default(), represented_collisions: Default::default() });
                        account.listings.len() - 1
                    }
                };
                let listing = &mut account.listings[index];
                anyhow::ensure!(listing.state != Discovery::Loading, "This folder is already loading");
                if more {
                    anyhow::ensure!(listing.next_page.is_some() || listing.replay_pending, "No next page or interrupted replay; refresh instead");
                }
                let page = listing.next_page.clone();
                if listing.state == Discovery::Complete {
                    listing.namespace_verified = true;
                }
                if !more {
                    if listing.change_cursor.is_some() && listing.namespace_verified && !listing.incomplete {
                        listing.replay_pending = true;
                        if let Some(retry) = &listing.retry_cursor { listing.change_cursor = Some(retry.clone()); }
                    } else if listing.next_page.is_none() && !listing.replay_pending {
                        listing.incomplete = false;
                        listing.change_cursor = None;
                    }
                }
                listing.state = Discovery::Loading;
                state.persist()?;
                let engine = self.clone();
                tokio::spawn(async move { engine.browse(account_id, folder_id, page).await; });
            },
        }
        Ok(state.snapshot.clone())
    }

    async fn resolve_name_owned(&self, account: String, entry: String, name: Option<String>, destination: Option<PathBuf>) -> Result<()> {
        let engine = self.clone();
        tokio::spawn(async move {
            let result = engine.resolve_name_checked(&account, &entry, name.as_deref(), destination.as_deref()).await;
            if let Err(error) = &result {
                let mut state = engine.0.state.lock().await;
                state.snapshot.notice = Some(format!("Name resolution failed: {error:#}")); state.persist()?;
            }
            result
        }).await?
    }

    async fn resolve_name_checked(&self, account_id: &str, entry_id: &str, name: Option<&str>, destination: Option<&Path>) -> Result<()> {
        let result = self.resolve_name(account_id, entry_id, name, destination).await;
        if result.as_ref().err().and_then(|e| e.downcast_ref::<ProviderError>()).is_some_and(|e| matches!(e, ProviderError::Unauthorized)) {
            let mut state = self.0.state.lock().await;
            if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id) { account.needs_reconnect = true; }
            state.persist()?;
        }
        result
    }

    async fn resolve_name(&self, account_id: &str, entry_id: &str, name: Option<&str>, destination: Option<&Path>) -> Result<()> {
        let _publication = self.0.publication.lock().await;
        let (expected, parent) = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id && a.activated).context("Unknown activated account")?;
            anyhow::ensure!(!account.needs_reconnect, "Reconnect this account before resolving names");
            let listing = account.listings.iter().find(|l| l.entries.iter().any(|e| e.id == entry_id)).context("Entry not discovered in this account")?;
            anyhow::ensure!(listing.state == Discovery::Complete, "Refresh complete sibling discovery before resolving names");
            let entry = listing.entries.iter().find(|e| e.id == entry_id).unwrap();
            if let Some(name) = name {
                anyhow::ensure!(!name.is_empty() && name != "." && name != ".." && name.len() <= 255 && !name.contains(['/', '\0']), "Choose a Linux-representable name");
                anyhow::ensure!(!listing.entries.iter().any(|e| e.id != entry_id && e.name == name), "Sibling name already exists; no overwrite is permitted");
            }
            (entry.clone(), listing.folder_id.clone())
        };
        let store = self.0.dependencies.credentials.clone(); let id = account_id.to_owned();
        let credentials = tokio::task::spawn_blocking(move || store.load(&id)).await??;
        let credentials = self.0.dependencies.drive.refresh(&credentials).await?;
        let store = self.0.dependencies.credentials.clone(); let id = account_id.to_owned(); let saved = credentials.clone();
        tokio::task::spawn_blocking(move || store.save(&id, &saved)).await??;
        drop(_publication);
        let metadata = self.0.dependencies.drive.name_metadata(&credentials, entry_id).await?;
        anyhow::ensure!(metadata.entry == expected, "Remote identity or metadata changed; refresh before resolving names");
        if let Some(name) = name {
            anyhow::ensure!(metadata.can_rename, "Remote owner does not permit renaming; inspection download remains available when permitted");
            let mut page = None;
            loop {
                let siblings = self.0.dependencies.drive.list(&credentials, &parent, page.as_deref()).await?;
                anyhow::ensure!(!siblings.incomplete && !siblings.entries.iter().any(|e| e.id != entry_id && e.name == name), "Remote sibling collision or incomplete discovery; refresh before rename");
                page = siblings.next_page; if page.is_none() { break; }
            }
            let changed = self.0.dependencies.drive.rename(&credentials, &metadata, name).await?;
            anyhow::ensure!(changed.id == expected.id && changed.name == name && changed.parents == expected.parents && changed.mime_type == expected.mime_type, "Rename result changed identity; refresh metadata");
            {
                let mut state = self.0.state.lock().await;
                let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Account unavailable")?;
                let listing = account.listings.iter_mut().find(|l| l.folder_id == parent).context("Listing unavailable")?;
                listing.namespace_verified = false; listing.verified_names.clear(); listing.state = Discovery::Loading;
                listing.change_cursor = None; listing.replay_pending = false; listing.next_page = None; state.persist()?;
            }
            let mut page = None;
            loop {
                if let Err(error) = self.discover(account_id, &parent, page.as_deref()).await {
                    let mut state = self.0.state.lock().await;
                    if let Some(account) = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id) {
                        if matches!(error, ProviderError::Unauthorized) { account.needs_reconnect = true; }
                        if let Some(listing) = account.listings.iter_mut().find(|listing| listing.folder_id == parent) { listing.state = Discovery::Failed(error.to_string()); }
                    }
                    state.persist()?; return Err(error.into());
                }
                let state = self.0.state.lock().await;
                let listing = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).unwrap().listings.iter().find(|l| l.folder_id == parent).unwrap();
                if listing.state == Discovery::Complete { break; }
                anyhow::ensure!(listing.next_page.is_some() || listing.replay_pending, "Rename completed but discovery incomplete; holds retained");
                page = listing.next_page.clone();
            }
            let mut state = self.0.state.lock().await;
            state.snapshot.notice = Some("Remote rename completed; sibling names revalidated".into()); state.persist()?;
        } else if let Some(destination) = destination {
            anyhow::ensure!(metadata.can_download && !expected.is_folder(), "Google does not permit an inspection download for this item");
            use std::os::unix::io::AsRawFd;
            use std::ffi::CString;
            let parent = destination.parent().context("Inspection destination needs a parent directory")?;
            anyhow::ensure!(parent.is_absolute(), "Inspection destination must be absolute");
            use std::os::unix::io::FromRawFd;
            let mut directory = fs::File::open("/")?;
            for component in parent.components() {
                match component {
                    Component::RootDir => {},
                    Component::Normal(value) => {
                        let value = CString::new(value.as_encoded_bytes())?;
                        let fd = unsafe { libc::openat(directory.as_raw_fd(), value.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
                        if fd < 0 { return Err(std::io::Error::last_os_error().into()); }
                        directory = unsafe { fs::File::from_raw_fd(fd) };
                    },
                    _ => bail!("Invalid inspection directory"),
                }
            }
            let filename = CString::new(destination.file_name().context("Missing inspection filename")?.as_encoded_bytes())?;
            let pinned = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
            let partial = pinned.join(format!(".syncjetty-inspection-{}-{}", std::process::id(), SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()));
            let result = async {
                self.0.dependencies.drive.download(&credentials, &expected, &partial).await?;
                let output = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&partial)?;
                anyhow::ensure!(output.metadata()?.is_file() && output.metadata()?.len() == expected.size.as_deref().context("Missing inspection size")?.parse::<u64>()?, "Incomplete inspection download");
                output.sync_all()?;
                let source = CString::new(partial.as_os_str().as_encoded_bytes())?;
                let result = unsafe { libc::linkat(libc::AT_FDCWD, source.as_ptr(), directory.as_raw_fd(), filename.as_ptr(), 0) };
                if result != 0 { return Err(std::io::Error::last_os_error().into()); }
                directory.sync_all()?;
                Ok::<_, anyhow::Error>(())
            }.await;
            let _ = fs::remove_file(&partial);
            result?;
            let mut state = self.0.state.lock().await;
            state.snapshot.notice = Some("Inspection copy saved durably without overwriting existing files".into()); state.persist()?;
        } else {
            let mut state = self.0.state.lock().await;
            state.snapshot.notice = Some(format!("Name permissions | remote ID: {} | Rename: {} | Inspection: {}", entry_id, if metadata.can_rename { "permitted" } else { "denied by owner" }, if metadata.can_download && !expected.is_folder() { "permitted" } else { "denied by owner or unsupported type" }));
            state.persist()?;
        }
        Ok(())
    }

    async fn authorize(&self, generation: u64, cancel: CancellationToken, reconnect: Option<String>) {
        let authorized = self.0.dependencies.drive.authorize(cancel.clone()).await;
        let _publication = self.0.publication.lock().await;
        {
            let state = self.0.state.lock().await;
            if state.generation != generation || cancel.is_cancelled() { return; }
        }
        let result = async {
            let (identity, credentials) = authorized?;
            anyhow::ensure!(!identity.id.is_empty() && !identity.root_id.is_empty() && !identity.email.is_empty(), "Google returned incomplete account identity");
            if let Some(id) = &reconnect {
                anyhow::ensure!(id == &identity.id, "Reconnection returned a different Google account; existing account is unchanged");
            }
            if cancel.is_cancelled() { bail!("Authorization cancelled"); }
            let store = self.0.dependencies.credentials.clone();
            let id = identity.id.clone();
            tokio::task::spawn_blocking(move || store.save(&id, &credentials)).await?
                .context("Cannot securely save credentials; unlock the desktop keyring and retry")?;
            Ok::<_, anyhow::Error>(identity)
        }.await;
        let mut state = self.0.state.lock().await;
        if state.generation != generation || cancel.is_cancelled() { return; }
        state.snapshot.authorizing = false;
        let result: Result<()> = (|| {
            let identity = result?;
            if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == identity.id) {
                account.identity = identity;
                account.needs_reconnect = false;
            } else {
                anyhow::ensure!(state.snapshot.accounts.len() < 4, "At most four accounts can be connected");
                state.snapshot.accounts.push(Account { identity, mount_path: PathBuf::new(), cache_bytes: DEFAULT_CACHE_BYTES, activated: false, needs_reconnect: false, listings: Vec::new(), mount: MountState::Unmounted, mount_identity: None, downloads: Vec::new(), uploads: Vec::new(), conflicts: Vec::new(), remote_files: Vec::new(), discovery_holds: Default::default(), pending_deletions: Vec::new(), cached_entries: Vec::new(), shared_drives: Vec::new(), shared_drive_check: None, shared_drive_error: None, change_scopes: Default::default() });
            }
            Ok(())
        })();
        state.snapshot.notice = Some(match result {
            Ok(()) => "Account authorized. Review activation before browsing; filesystem NOT mounted.".into(),
            Err(error) => error.to_string(),
        });
        if state.persist().is_err() {
            state.snapshot.notice = Some("Cannot persist account state; check local storage before continuing".into());
        }
    }

    async fn browse(&self, account_id: String, folder_id: String, page: Option<String>) {
        if folder_id == SHARED_DRIVES_ROOT {
            self.refresh_shared_drives(&account_id).await;
            return;
        }
        if let Err(error) = self.discover(&account_id, &folder_id, page.as_deref()).await {
            let mut state = self.0.state.lock().await;
            let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id) else { return; };
            if matches!(error, ProviderError::Unauthorized) { account.needs_reconnect = true; }
            let drive_id = shared_drives::containing_drive(account, &folder_id).map(|drive| drive.id.clone());
            if let Some(drive) = account.shared_drives.iter_mut().find(|drive| Some(&drive.id) == drive_id.as_ref()) { drive.error = Some(error.to_string()); }
            account.discovery_holds.insert(folder_id.clone(), format!("Discovery paused: {error}; last-known data retained"));
            if let Some(listing) = account.listings.iter_mut().find(|l| l.folder_id == folder_id) {
                listing.state = Discovery::Failed(error.to_string());
            }
            if state.persist().is_err() {
                state.snapshot.notice = Some("Cannot persist discovery progress; check local storage and retry".into());
            }
        }
    }

    async fn discover(&self, account_id: &str, folder_id: &str, page: Option<&str>) -> Result<(), ProviderError> {
        let publication = self.0.publication.lock().await;
        let store = self.0.dependencies.credentials.clone();
        let id = account_id.to_owned();
        let credentials = tokio::task::spawn_blocking(move || store.load(&id)).await
            .map_err(|_| ProviderError::Unavailable)?
            .map_err(|_| ProviderError::Configuration("Unlock the desktop keyring, then retry or reconnect".into()))?;
        let credentials = self.0.dependencies.drive.refresh(&credentials).await?;
        let store = self.0.dependencies.credentials.clone();
        let id = account_id.to_owned();
        let saved = credentials.clone();
        tokio::task::spawn_blocking(move || store.save(&id, &saved)).await
            .map_err(|_| ProviderError::Unavailable)?
            .map_err(|_| ProviderError::Configuration("Cannot securely save refreshed authorization; unlock the desktop keyring".into()))?;
        drop(publication);
        let (mut cursor, mut replay, remote_folder_id, root_id) = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
            let remote_folder_id = remote_entry_id(account, folder_id).ok_or_else(|| ProviderError::Configuration("Folder is still pending upload; retry after it reaches Drive".into()))?.to_owned();
            let listing = find_listing(&state.snapshot, account_id, folder_id)?;
            (listing.change_cursor.clone(), listing.replay_pending, remote_folder_id, account.identity.root_id.clone())
        };
        self.0.dependencies.drive.verify_scope(&credentials, &remote_folder_id).await?;
        let drive_id = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
            let drive = shared_drives::containing_drive(account, folder_id);
            if drive.is_some_and(|drive| !drive.available) {
                return Err(ProviderError::PermissionDenied("Shared Drive membership unavailable; local data retained".into()));
            }
            drive.map(|drive| drive.id.clone())
        };
        let root_id = drive_id.clone().unwrap_or(root_id);
        if root_id != remote_folder_id { self.0.dependencies.drive.verify_scope(&credentials, &root_id).await?; }
        let mut page = page;
        {
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
            let scope = drive_id.as_deref().unwrap_or("");
            let previous = account.change_scopes.insert(folder_id.into(), scope.into());
            // Legacy cursors are user-scoped. A move cannot carry its old token
            // into another change log, including an interrupted enumeration.
            if previous.as_deref().unwrap_or("") != scope {
                let retained = account.listings.iter().find(|listing| listing.folder_id == folder_id).ok_or(ProviderError::InvalidResponse)?.entries.iter().map(|entry| entry.id.clone()).collect::<Vec<_>>();
                for id in retained {
                    if remote_entry_id(account, &id).is_some() {
                        account.discovery_holds.insert(id, "Change-log scope changed; entry retained until current placement is confirmed".into());
                    }
                }
                let listing = account.listings.iter_mut().find(|listing| listing.folder_id == folder_id).ok_or(ProviderError::InvalidResponse)?;
                listing.change_cursor = None;
                listing.retry_cursor = None;
                listing.replay_pending = false;
                listing.next_page = None;
                listing.incomplete = false;
                cursor = None;
                replay = false;
                page = None;
            }
            persist_discovery(&mut state)?;
        }
        if cursor.is_none() {
            if page.is_some() || replay {
                return Err(ProviderError::Configuration("This inventory predates changes tracking; refresh discovery from its first page".into()));
            }
            // Capture and commit the baseline BEFORE any files.list request.
            let retry = {
                let state = self.0.state.lock().await;
                find_listing(&state.snapshot, account_id, folder_id)?.retry_cursor.clone()
            };
            let cursor = match retry {
                Some(cursor) => cursor,
                None => self.0.dependencies.drive.start_drive_changes(&credentials, drive_id.as_deref()).await?,
            };
            let mut state = self.0.state.lock().await;
            find_listing_mut(&mut state.snapshot, account_id, folder_id)?.change_cursor = Some(cursor);
            persist_discovery(&mut state)?;
        }
        if !replay {
            let page = self.0.dependencies.drive.list_in_drive(&credentials, &remote_folder_id, page, drive_id.as_deref()).await?;
            if page.entries.iter().any(|entry| entry.id.is_empty() || !entry.parents.iter().any(|id| id == &remote_folder_id)) {
                return Err(ProviderError::InvalidResponse);
            }
            let mut state = self.0.state.lock().await;
            let mut incoming = page.entries;
            reconcile_upload_inventory(&mut state.snapshot, account_id, &mut incoming);
            for entry in &incoming {
                let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
                let id = mount_entry_id(account, &entry.id).to_owned();
                if account.discovery_holds.get(&id).is_some_and(|reason| reason.starts_with("Change-log scope changed;")) {
                    account.discovery_holds.remove(&id);
                }
            }
            let listing = find_listing_mut(&mut state.snapshot, account_id, folder_id)?;
            merge_entries(&mut listing.entries, incoming);
            listing.next_page = page.next_page;
            listing.incomplete |= page.incomplete;
            listing.replay_pending = listing.next_page.is_none();
            // Previously exposed namespaces stay readable while Browse is in flight.
            listing.state = Discovery::Loading;
            listing.refresh_namespace();
            let more = listing.next_page.is_some();
            if page.incomplete {
                let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
                account.discovery_holds.insert(folder_id.into(), "Incomplete inventory; uploads paused until complete discovery succeeds".into());
            }
            persist_discovery(&mut state)?;
            drop(state);
            self.invalidate_namespace(account_id).await.map_err(|_| ProviderError::Configuration("Mounted directory invalidation failed; retry discovery".into()))?;
            if more {
                let mut state = self.0.state.lock().await;
                find_listing_mut(&mut state.snapshot, account_id, folder_id)?.state = Discovery::Partial;
                persist_discovery(&mut state)?;
                return Ok(());
            }
        }
        let uncertain = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
            account.listings.iter().find(|listing| listing.folder_id == folder_id).ok_or(ProviderError::InvalidResponse)?.entries.iter()
                .filter(|entry| account.discovery_holds.get(&entry.id).is_some_and(|reason| reason.starts_with("Change-log scope changed;")))
                .filter_map(|entry| remote_entry_id(account, &entry.id).map(str::to_owned)).collect::<Vec<_>>()
        };
        for id in uncertain {
            match self.0.dependencies.drive.inspect(&credentials, &id).await {
                Ok(remote) => {
                    let (observed, outside) = self.resolve_change_ancestry(account_id, &credentials, vec![MetadataChange { id, entry: Some(remote.entry), removed: false }]).await?;
                    let mut state = self.0.state.lock().await;
                    let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
                    apply_observations(account, observed, &outside);
                    persist_discovery(&mut state)?;
                }
                Err(ProviderError::Unauthorized) => return Err(ProviderError::Unauthorized),
                Err(_) => {}, // Missing/access-denied is uncertainty, never deletion evidence.
            }
        }
        loop {
            let cursor = {
                let state = self.0.state.lock().await;
                find_listing(&state.snapshot, account_id, folder_id)?.change_cursor.clone().ok_or(ProviderError::InvalidResponse)?
            };
            let changes = self.0.dependencies.drive.drive_changes(&credentials, &cursor, drive_id.as_deref()).await?;
            if changes.next_page.is_some() == changes.new_start.is_some()
                || changes.next_page.as_ref() == Some(&cursor)
                || changes.changes.iter().any(|change| change.id.is_empty() || change.entry.as_ref().is_some_and(|entry| entry.id != change.id) || (!change.removed && change.entry.is_none())) {
                return Err(ProviderError::InvalidResponse);
            }
            // A root disappearing during replay cannot authorize any removals.
            if root_id != remote_folder_id { self.0.dependencies.drive.verify_scope(&credentials, &root_id).await?; }
            self.0.dependencies.drive.verify_scope(&credentials, &remote_folder_id).await?;
            let (observed, outside) = self.resolve_change_ancestry(account_id, &credentials, changes.changes).await?;
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
            if !account.listings.iter().find(|l| l.folder_id == folder_id).ok_or(ProviderError::InvalidResponse)?.incomplete {
                account.discovery_holds.remove(folder_id);
            }
            {
                let listing = account.listings.iter_mut().find(|listing| listing.folder_id == folder_id).ok_or(ProviderError::InvalidResponse)?;
                if listing.retry_cursor.is_none() { listing.retry_cursor = Some(cursor.clone()); }
            }
            apply_observations(account, observed, &outside);
            let paused = account.discovery_holds.iter().find(|(held, reason)| {
                discovery::scope_held(account, folder_id)
                    || account.listings.iter().find(|listing| listing.folder_id == folder_id).is_some_and(|listing| listing.entries.iter().any(|entry| entry.id == **held && (!entry.is_folder() || reason.starts_with("Change-log scope changed;"))))
            }).map(|(_, reason)| reason.clone());
            let listing = account.listings.iter_mut().find(|l| l.folder_id == folder_id).ok_or(ProviderError::InvalidResponse)?;
            let finished = changes.next_page.is_none();
            listing.change_cursor = changes.next_page.or(changes.new_start);
            listing.replay_pending = !finished;
            if finished {
                listing.state = if listing.incomplete { Discovery::Partial }
                    else if let Some(reason) = paused { Discovery::Failed(format!("Paused: {reason}")) }
                    else { Discovery::Complete };
                if listing.state == Discovery::Complete && account.discovery_holds.is_empty() { listing.retry_cursor = None; }
            }
            if finished && !listing.incomplete {
                let result = listing.state.clone();
                listing.state = Discovery::Complete;
                listing.refresh_namespace();
                listing.state = result;
            }
            listing.refresh_namespace();
            let publication_state = listing.state.clone();
            // Keep freshness behind kernel invalidation, without blocking lookups
            // against the namespace_verified publication they need to drain.
            listing.state = Discovery::Loading;
            persist_discovery(&mut state)?;
            drop(state);
            self.invalidate_namespace(account_id).await.map_err(|_| ProviderError::Configuration("Mounted directory invalidation failed; retry discovery".into()))?;
            self.finish_remote_deletions(account_id).await.map_err(|_| ProviderError::Configuration("Remote deletion cleanup is pending; fix local storage and retry".into()))?;
            if finished {
                let mut state = self.0.state.lock().await;
                let listing = find_listing_mut(&mut state.snapshot, account_id, folder_id)?;
                listing.state = publication_state;
                if listing.state == Discovery::Complete {
                    listing.last_success = Some(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs());
                }
                let checked = (listing.state == Discovery::Complete).then_some(listing.last_success).flatten();
                if let (Some(drive_id), Some(checked)) = (&drive_id, checked) {
                    let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
                    let held = account.discovery_holds.keys().any(|id| shared_drives::containing_drive(account, id).is_some_and(|drive| &drive.id == drive_id));
                    if let Some(drive) = account.shared_drives.iter_mut().find(|drive| &drive.id == drive_id) {
                        drive.last_success = Some(checked);
                        if !held { drive.error = None; }
                    }
                }
                persist_discovery(&mut state)?;
            }
            if finished { return Ok(()); }
        }
    }
}

fn find_listing<'a>(snapshot: &'a Snapshot, account: &str, folder: &str) -> Result<&'a Listing, ProviderError> {
    snapshot.accounts.iter().find(|a| a.identity.id == account)
        .and_then(|a| a.listings.iter().find(|l| l.folder_id == folder)).ok_or(ProviderError::InvalidResponse)
}

fn find_listing_mut<'a>(snapshot: &'a mut Snapshot, account: &str, folder: &str) -> Result<&'a mut Listing, ProviderError> {
    snapshot.accounts.iter_mut().find(|a| a.identity.id == account)
        .and_then(|a| a.listings.iter_mut().find(|l| l.folder_id == folder)).ok_or(ProviderError::InvalidResponse)
}

fn persist_discovery(state: &mut State) -> Result<(), ProviderError> {
    state.persist().map_err(|_| ProviderError::Configuration("Cannot persist discovery progress; fix local storage and retry".into()))
}

fn merge_entries(known: &mut Vec<Entry>, entries: Vec<Entry>) {
    let mut positions: std::collections::HashMap<String, usize> = known.iter().enumerate().map(|(index, entry)| (entry.id.clone(), index)).collect();
    for entry in entries {
        if let Some(&index) = positions.get(&entry.id) { known[index] = entry; }
        else {
            positions.insert(entry.id.clone(), known.len());
            known.push(entry);
        }
    }
}

fn empty_mount(path: &Path) -> Result<PathBuf> {
    anyhow::ensure!(path.is_absolute(), "Mount location must be an absolute directory path");
    let mut current = PathBuf::new();
    for component in path.components() {
        if matches!(component, Component::ParentDir) { bail!("Mount path cannot contain parent-directory traversal"); }
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => bail!("Mount path cannot traverse symbolic links"),
            Ok(_) => {},
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&current).context("Cannot create dedicated mount directory")?,
            Err(error) => return Err(error.into()),
        }
    }
    let path = fs::canonicalize(path).context("Create a dedicated empty directory before activation")?;
    anyhow::ensure!(path.is_dir(), "Mount location must be a directory");
    anyhow::ensure!(fs::read_dir(&path)?.next().is_none(), "Mount location is populated; select a dedicated empty directory");
    anyhow::ensure!(path.parent().is_some(), "Filesystem root is not a dedicated mount location");
    Ok(path)
}

fn remote_entry_id<'a>(account: &'a Account, entry_id: &'a str) -> Option<&'a str> {
    match account.uploads.iter().find(|upload| upload.entry_id == entry_id) {
        Some(upload) => upload.remote_id.as_deref(),
        None => Some(entry_id),
    }
}

fn mount_entry_id<'a>(account: &'a Account, remote_id: &'a str) -> &'a str {
    account.uploads.iter().find(|upload| upload.remote_id.as_deref() == Some(remote_id)).map_or(remote_id, |upload| upload.entry_id.as_str())
}

fn reconcile_upload_inventory(snapshot: &mut Snapshot, account_id: &str, entries: &mut Vec<Entry>) {
    let Some(account) = snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id) else { return; };
    for entry in entries {
        reconcile_observed_entry(account, entry);
    }
}

fn same_upload_metadata(left: &Entry, right: &Entry) -> bool {
    left.id == right.id && left.name == right.name && left.mime_type == right.mime_type
        && left.parents == right.parents && left.size == right.size && left.modified_time == right.modified_time
}
