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
pub(crate) mod discovery;
#[path = "conflicts.rs"]
mod conflicts;
#[path = "deletion_conflicts.rs"]
mod deletion_conflicts;
#[path = "namespace.rs"]
mod namespace;
#[path = "shortcuts.rs"]
mod shortcuts;
#[path = "cache.rs"]
mod cache;
#[path = "pins.rs"]
mod pins;
#[path = "search.rs"]
mod search;
#[path = "disconnect.rs"]
mod disconnect;
use discovery::{apply_observations, reconcile_observed_entry};

pub(crate) fn filesystem_error(error: anyhow::Error) -> i32 { uploads::filesystem_errno(error) }

#[derive(Clone)]
pub struct Engine(Arc<Shared>);
pub(crate) struct EngineRef(Weak<Shared>);
impl EngineRef {
    pub(crate) fn upgrade(&self) -> Option<Engine> { self.0.upgrade().map(Engine) }
}

tokio::task_local! {
    static PROVIDER_POLICY: (Engine, Arc<str>, bool);
    static BACKGROUND_WORK: bool;
    static DISCOVERY_CANCELLATION: CancellationToken;
}

/// Google operations can contain several HTTP requests. Recheck the account at
/// each request boundary without changing the public provider interface.
pub(crate) async fn provider_request_allowed() -> Result<(), ProviderError> {
    let policy = PROVIDER_POLICY.try_with(Clone::clone).ok();
    match policy {
        Some((engine, account_id, reconnecting)) => {
            if reconnecting {
                let state = engine.0.state.lock().await;
                let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id.as_ref()).ok_or(ProviderError::InvalidResponse)?;
                if account.work_offline { Err(ProviderError::Unavailable) } else { Ok(()) }
            } else {
                engine.network_available(&account_id).await
            }
        }
        None => Ok(()), // Standalone adapters and new-account authorization have no account scope.
    }
}
#[derive(Default)]
struct AccountLocks {
    credentials: Mutex<()>,
    sync: Mutex<()>,
    cycle: Mutex<Option<tokio::time::Instant>>,
    pins: Mutex<()>,
    explicit_check: std::sync::atomic::AtomicBool,
    disconnect: Mutex<()>,
}

struct Shared {
    state: Mutex<State>,
    publication: Mutex<()>,
    dependencies: Dependencies,
    account_locks: StdMutex<HashMap<String, Arc<AccountLocks>>>,
    mounts: StdMutex<HashMap<String, MountedSession>>,
    next_mount_token: std::sync::atomic::AtomicU64,
    lifecycle: Mutex<()>,
    content: StdMutex<HashMap<(String, String), Arc<Mutex<()>>>>,
    transfers: StdMutex<HashMap<(String, String), Arc<Mutex<()>>>>,
    stopping: std::sync::atomic::AtomicBool,
    work: StdMutex<Admission>,
    idle: tokio::sync::Notify,
    quit: Mutex<()>,
    stopped: CancellationToken,
    discovery_cancellation: StdMutex<CancellationToken>,
    cache: PathBuf,
    storage: Mutex<()>,
    disk: Arc<dyn DiskSpace>,
    reserved_bytes: StdMutex<HashMap<u64, Arc<std::sync::atomic::AtomicU64>>>,
    sync_worker_started: std::sync::atomic::AtomicBool,
    cache_refresh: std::sync::atomic::AtomicBool,
}
struct MountedSession {
    session: fuser::BackgroundSession,
    fuse_connection: std::os::fd::OwnedFd,
    namespace: Arc<StdMutex<crate::filesystem::Namespace>>,
    root_identity: (u64, u64),
    mount_id: u64,
    presentation_token: u64,
    storage_opens: Arc<std::sync::atomic::AtomicUsize>,
}

struct StorageOpenGuard(Arc<std::sync::atomic::AtomicUsize>);
impl Drop for StorageOpenGuard {
    fn drop(&mut self) { self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst); }
}

#[derive(Default)]
struct Admission {
    active: usize,
    accounts: HashMap<String, usize>,
    fenced: HashSet<String>,
    removed: HashMap<String, u64>,
}

/// Admission and shutdown share the counter lock: shutdown cannot miss work
/// between its policy check and its registration, including queued tasks.
struct WorkGuard(Arc<Shared>, Option<String>);
impl Clone for WorkGuard {
    fn clone(&self) -> Self {
        let mut active = self.0.work.lock().unwrap();
        active.active += 1;
        if let Some(account) = &self.1 { *active.accounts.entry(account.clone()).or_default() += 1; }
        Self(self.0.clone(), self.1.clone())
    }
}
impl Drop for WorkGuard {
    fn drop(&mut self) {
        let mut active = self.0.work.lock().unwrap();
        active.active -= 1;
        if let Some(account) = &self.1 { *active.accounts.get_mut(account).unwrap() -= 1; }
        self.0.idle.notify_waiters();
    }
}

const MAX_AUTHORIZATION_RESERVATIONS: usize = 64;
const AUTHORIZATION_RESERVATION_LIFETIME: std::time::Duration = std::time::Duration::from_secs(10 * 60);
const MAX_AUTHORIZATION_OUTCOMES: usize = 64;

struct AuthorizationReservation {
    reconnect: Option<String>,
    created: tokio::time::Instant,
}

struct State {
    database: Connection,
    snapshot: Snapshot,
    authorization: CancellationToken,
    authorization_settled: CancellationToken,
    authorization_nonce: String,
    next_authorization: u64,
    authorization_reservations: HashMap<String, AuthorizationReservation>,
    generation: u64,
    revision: u64,
}
impl State {
    fn authorization_id(&mut self) -> Result<String> {
        self.next_authorization = self.next_authorization.checked_add(1).context("Authorization identity exhausted; restart the daemon")?;
        Ok(format!("{}-{}", self.authorization_nonce, self.next_authorization))
    }

    fn retire_authorization_id(&mut self, operation_id: &str) {
        // Advance the issuer watermark instead of retaining unbounded
        // tombstones for unknown ids in this daemon's namespace.
        if let Some((nonce, sequence)) = operation_id.rsplit_once('-') {
            if nonce == self.authorization_nonce {
                if let Ok(sequence) = sequence.parse::<u64>() {
                    self.next_authorization = self.next_authorization.max(sequence);
                }
            }
        }
    }

    fn validate_authorization(&self, reconnect: Option<&str>) -> Result<()> {
        anyhow::ensure!(!self.snapshot.authorizing && self.snapshot.authorization_operation.is_none(), "Authorization already in progress; cancel its owning operation first");
        if let Some(id) = reconnect {
            let account = self.snapshot.accounts.iter().find(|account| account.identity.id == id).context("Unknown account")?;
            anyhow::ensure!(!account.work_offline, "Turn off Work offline before reconnecting in the browser");
        } else {
            anyhow::ensure!(self.snapshot.accounts.len() < 4, "At most four accounts can be connected");
        }
        Ok(())
    }

    fn authorization_outcome(&mut self, operation_id: String, account_id: Option<String>, notice: Option<String>) {
        if self.snapshot.authorization_outcomes.len() == MAX_AUTHORIZATION_OUTCOMES {
            self.snapshot.authorization_outcomes.remove(0);
        }
        self.snapshot.authorization_outcomes.push(AuthorizationOutcome { operation_id, account_id, notice });
    }

    fn persist(&mut self) -> Result<()> {
        self.revision = self.revision.wrapping_add(1);
        crate::notifications::reconcile(&mut self.snapshot);
        let json = serde_json::to_string(&self.snapshot)?;
        if let Err(error) = self.database.execute("INSERT INTO state(id, snapshot) VALUES(1, ?1) ON CONFLICT(id) DO UPDATE SET snapshot=excluded.snapshot", params![json]) {
            let authorization_operation = self.snapshot.authorization_operation.take();
            let authorization_outcomes = std::mem::take(&mut self.snapshot.authorization_outcomes);
            // Never expose approval or completed discovery that was not committed.
            let durable: Option<String> = self.database.query_row("SELECT snapshot FROM state WHERE id=1", [], |row| row.get(0)).ok();
            if let Some(durable) = durable {
                self.snapshot = serde_json::from_str(&durable)?;
            } else {
                self.snapshot = Snapshot::default();
            }
            self.authorization.cancel();
            self.generation += 1;
            self.snapshot.authorization_operation = authorization_operation;
            self.snapshot.authorization_outcomes = authorization_outcomes;
            self.snapshot.authorizing = self.snapshot.authorization_operation.is_some();
            self.snapshot.authorization_reservation = None;
            self.authorization_reservations.clear();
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
    fn admit_work(&self) -> Result<WorkGuard> { self.admit_scoped_work(None) }

    fn admit_account_work(&self, account: &str) -> Result<WorkGuard> { self.admit_scoped_work(Some(account)) }

    fn admit_scoped_work(&self, account: Option<&str>) -> Result<WorkGuard> {
        let mut active = self.0.work.lock().unwrap();
        anyhow::ensure!(!self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine is stopping; no new work accepted. Pending contents and conflicts are retained.");
        anyhow::ensure!(!account.is_some_and(|id| active.fenced.contains(id)), "Account disconnect is fenced; pending contents are retained. Finish or retry disconnect before using this account.");
        active.active += 1;
        if let Some(account) = account { *active.accounts.entry(account.into()).or_default() += 1; }
        Ok(WorkGuard(self.0.clone(), account.map(str::to_owned)))
    }

    pub(crate) async fn stopped(&self) { self.0.stopped.cancelled().await; }

    pub(crate) async fn notification_snapshot(&self) -> crate::notifications::DeliveryState {
        self.0.state.lock().await.snapshot.notifications.clone()
    }

    pub(crate) async fn notification_delivery(&self, key: Option<&str>, outcome: crate::notifications::Outcome, status: &str) -> Result<()> {
        let mut state = self.0.state.lock().await;
        if let Some(key) = key {
            let problem = state.snapshot.notifications.problems.iter_mut().find(|problem| problem.key == key)
                .context("Background problem already recovered; no notification admitted")?;
            problem.outcome = outcome;
        }
        state.snapshot.notifications.status = status.into();
        state.persist()
    }

    pub(crate) async fn notification_accepted(&self, key: &str, native_id: u32, owner: Option<String>, status: &str) -> Result<()> {
        let mut state = self.0.state.lock().await;
        if let Some(problem) = state.snapshot.notifications.problems.iter_mut().find(|p| p.key == key) {
            problem.outcome = crate::notifications::Outcome::Accepted;
            problem.native_id = Some(native_id);
            problem.server_owner = owner;
        }
        state.snapshot.notifications.status = status.into();
        state.persist()
    }

    fn account_locks(&self, account: &str) -> Arc<AccountLocks> {
        self.0.account_locks.lock().unwrap().entry(account.to_owned()).or_default().clone()
    }

    /// A request already started may finish after switching offline. Every next
    /// provider phase checks the durable account policy before it starts.
    async fn provider_call<T>(&self, account_id: &str, request: impl Future<Output = Result<T, ProviderError>>) -> Result<T, ProviderError> {
        self.network_available(account_id).await?;
        let request = PROVIDER_POLICY.scope((self.clone(), Arc::from(account_id), false), request);
        let result = if let Ok(cancel) = DISCOVERY_CANCELLATION.try_with(Clone::clone) {
            // Only metadata scopes opt in. Never drop a provider mutation whose
            // result still has to be committed to the local journal.
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(ProviderError::Cancelled),
                result = request => result,
            }
        } else { request.await };
        // Requests admitted before an offline switch may publish their exact
        // result; dropping an upload future could hide a committed remote write.
        if matches!(&result, Err(ProviderError::Unauthorized)) {
            let mut state = self.0.state.lock().await;
            if let Some(account) = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id) {
                account.needs_reconnect = true;
            }
            persist_discovery(&mut state)?;
        }
        result
    }

    async fn network_available(&self, account_id: &str) -> Result<(), ProviderError> {
        let state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
        if account.work_offline { return Err(ProviderError::Unavailable); }
        if account.paused && BACKGROUND_WORK.try_with(|background| *background).unwrap_or(false) { return Err(ProviderError::Cancelled); }
        if account.needs_reconnect { return Err(ProviderError::Unauthorized); }
        Ok(())
    }

    /// The daemon owns the exclusive state-directory lock. No network work during open.
    pub fn open(path: &Path, dependencies: Dependencies) -> Result<Self> {
        Self::open_with_disk_space(path, dependencies, Arc::new(cache::LocalDisk))
    }

    pub fn open_with_disk_space(path: &Path, dependencies: Dependencies, disk: Arc<dyn DiskSpace>) -> Result<Self> {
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
        // Older snapshots retained the notice and per-file failure, but not its
        // owner. Recover only an exact, unique match before retry replaces it.
        if snapshot.current_download_error.is_none() {
            if let Some(notice) = snapshot.notice.as_ref() {
                if let Some(message) = notice.strip_prefix("Download failed: ") {
                    let mut owners = snapshot.accounts.iter().flat_map(|account| account.downloads.iter().filter_map(move |download| {
                        matches!(&download.state, ContentState::Failed(error) if error == message)
                            .then_some((&account.identity.id, &download.entry_id))
                    }));
                    if let Some((account, entry)) = owners.next() {
                        if owners.next().is_none() {
                            snapshot.current_download_error = Some((account.clone(), entry.clone(), notice.clone()));
                        }
                    }
                }
            }
        }
        snapshot.authorizing = false;
        snapshot.authorization_operation = None;
        snapshot.authorization_reservation = None;
        snapshot.authorization_outcomes.clear();
        snapshot.drive_presentation_error = None;
        snapshot.drive_unmount_errors.clear();
        for account in &mut snapshot.accounts {
            account.mount = MountState::Unmounted;
            if account.checking {
                account.checking = false;
                account.check_error = Some("Check interrupted; use Sync now to retry. Pending work retained.".into());
            }
            for upload in &mut account.uploads {
                if matches!(upload.state, UploadState::Uploading) { upload.state = UploadState::Pending; }
            }
            for download in &mut account.downloads {
                if matches!(download.state, ContentState::Downloading) {
                    download.state = ContentState::Failed("Download interrupted; open again to retry. No partial content is valid.".into());
                }
            }
            for pin in &mut account.pins {
                if matches!(pin.state, PinState::Downloading { .. }) {
                    pin.state = PinState::Error("Download interrupted; retry pinning or resume online. No partial content is available offline.".into());
                }
            }
        }
        for listing in snapshot.accounts.iter_mut().flat_map(|a| &mut a.listings) {
            listing.refresh_namespace();
            if listing.state == Discovery::Loading {
                listing.state = Discovery::Failed("Discovery interrupted; retry. Last-known entries are retained.".into());
            }
        }
        use rand::RngCore;
        let mut nonce = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let authorization_nonce = nonce.iter().map(|byte| format!("{byte:02x}")).collect();
        let mut state = State { database, snapshot, authorization: CancellationToken::new(), authorization_settled: CancellationToken::new(), authorization_nonce, next_authorization: 0, authorization_reservations: HashMap::new(), generation: 0, revision: 0 };
        state.persist()?;
        let cache = path.with_extension("cache");
        fs::create_dir_all(&cache)?;
        let metadata = fs::symlink_metadata(&cache)?;
        anyhow::ensure!(metadata.is_dir() && !metadata.file_type().is_symlink() && metadata.uid() == unsafe { libc::geteuid() }, "Cache must be a private directory owned by this user");
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o700))?;
        let fenced = state.snapshot.disconnect_removals.iter().map(|removal| removal.identity.id.clone()).collect();
        let engine = Self(Arc::new(Shared { state: Mutex::new(state), publication: Mutex::new(()), dependencies, account_locks: StdMutex::new(HashMap::new()), mounts: StdMutex::new(HashMap::new()), next_mount_token: std::sync::atomic::AtomicU64::new(1), lifecycle: Mutex::new(()), content: StdMutex::new(HashMap::new()), transfers: StdMutex::new(HashMap::new()), stopping: std::sync::atomic::AtomicBool::new(false), work: StdMutex::new(Admission { fenced, ..Default::default() }), idle: tokio::sync::Notify::new(), quit: Mutex::new(()), stopped: CancellationToken::new(), discovery_cancellation: StdMutex::new(CancellationToken::new()), cache, storage: Mutex::new(()), disk, reserved_bytes: StdMutex::new(HashMap::new()), sync_worker_started: std::sync::atomic::AtomicBool::new(false), cache_refresh: std::sync::atomic::AtomicBool::new(false) }));
        engine.recover_cache()?;
        Ok(engine)
    }

    /// Health projects only current in-memory metadata: no mount, cache or disk work.
    pub(crate) async fn health(&self) -> Result<serde_json::Value> {
        let state = self.0.state.lock().await;
        crate::workspace::health(&state.snapshot)
    }

    fn enqueue_cache_refresh(&self) {
        let Ok(work) = self.admit_work() else { return; };
        if self.0.cache_refresh.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
        let engine = self.clone();
        tokio::spawn(async move {
            let _work = work;
            // Scan outside state ownership: filesystem stalls must not block health.
            let (mut snapshot, revision) = {
                let state = engine.0.state.lock().await;
                (state.snapshot.clone(), state.revision)
            };
            let scanner = engine.clone();
            let result = tokio::task::spawn_blocking(move || {
                scanner.refresh_cache_snapshot(&mut snapshot)?;
                Ok::<_, anyhow::Error>(snapshot)
            }).await;
            if let Ok(Ok(snapshot)) = result {
                let mut state = engine.0.state.lock().await;
                // Every state mutation commits through persist. A scan started
                // before any newer intent/progress commit is discarded in full.
                if state.revision == revision {
                    for (account, scanned) in state.snapshot.accounts.iter_mut().zip(snapshot.accounts) {
                        account.cache_usage = scanned.cache_usage;
                        account.pins = scanned.pins;
                    }
                }
            }
            engine.0.cache_refresh.store(false, std::sync::atomic::Ordering::SeqCst);
        });
    }

    /// Connect and Browse enqueue bounded work; consumers poll Snapshot for progress.
    pub async fn command(&self, command: Command) -> Result<Snapshot> {
        if matches!(command, Command::Snapshot) {
            self.enqueue_cache_refresh();
            return Ok(self.0.state.lock().await.snapshot.clone());
        }
        if matches!(command, Command::Quit) {
            // A disconnected control client must not cancel an in-flight stop.
            let engine = self.clone();
            tokio::spawn(async move { engine.shutdown_checked().await }).await??;
            return Ok(self.0.state.lock().await.snapshot.clone());
        }
        if matches!(command, Command::Cancel | Command::CancelAuthorization { .. } | Command::CancelAuthorizationAttempt { .. }) {
            let work = self.admit_work()?;
            let engine = self.clone();
            return tokio::spawn(async move { let _work = work; engine.cancel_authorization(command).await }).await?;
        }
        if matches!(command, Command::ReviewDisconnect { .. } | Command::ExportDisconnect { .. } | Command::Disconnect { .. }) {
            let work = self.admit_work()?;
            let engine = self.clone();
            return tokio::spawn(async move { let _work = work; engine.disconnect_control(command).await }).await?;
        }
        // Mount must not lose a retry while another lifecycle operation owns
        // the lock. Snapshot stays nonblocking during those operations.
        let _mount_lifecycle = if matches!(command, Command::Mount { .. }) { Some(self.0.lifecycle.lock().await) } else { None };
        if _mount_lifecycle.is_some() { self.reconcile_mounts_locked().await?; }
        else { self.reconcile_mounts().await?; }
        let account_scope = match &command {
            Command::ConnectAuthorization { reconnect, .. } | Command::ReserveAuthorization { reconnect } => reconnect.as_deref(),
            _ => disconnect::command_account(&command),
        };
        let _work = if matches!(command, Command::Snapshot) { None } else { Some(self.admit_scoped_work(account_scope)?) };
        let _publication = if matches!(command, Command::Connect { .. } | Command::ConnectAuthorization { .. }) {
            Some(self.0.publication.lock().await)
        } else { None };
        let reconnect_locks = match &command {
            Command::Connect { reconnect: Some(account) } | Command::ConnectAuthorization { reconnect: Some(account), .. } => Some(self.account_locks(account)),
            _ => None,
        };
        let _credentials = match &reconnect_locks {
            Some(locks) => Some(locks.credentials.lock().await),
            None => None,
        };
        let reveal = matches!(&command, Command::Reveal { .. });
        let mut state = self.0.state.lock().await;
        match command {
            Command::ReviewDisconnect { .. } | Command::ExportDisconnect { .. } | Command::Disconnect { .. } => unreachable!("handled by owned disconnect operation"),
            Command::OpenNativePath { path } => {
                let work = _work.as_ref().unwrap().clone();
                drop(state);
                let engine = self.clone();
                tokio::spawn(async move {
                    let _work = work;
                    let result = engine.open_native_path(&path).await;
                    if let Err(error) = &result {
                        let mut state = engine.0.state.lock().await;
                        state.snapshot.notice = Some(format!("Cannot open Google document: {error:#}")); state.persist()?;
                    }
                    result
                }).await??;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::Snapshot => unreachable!("Snapshot is a read-only projection before maintenance"),
            Command::SetCacheBudget { account_id, cache_bytes } => {
                anyhow::ensure!(cache_bytes > 0 && cache_bytes <= i64::MAX as u64, "Cache budget must be a positive byte count");
                let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
                account.cache_bytes = cache_bytes;
                state.persist()?;
                drop(state);
                let outcome = self.reclaim_cache(&account_id, false).await?;
                let mut snapshot = self.0.state.lock().await.snapshot.clone();
                snapshot.notice = Some(outcome);
                return Ok(snapshot);
            },
            Command::CleanCache { account_id } => {
                anyhow::ensure!(state.snapshot.accounts.iter().any(|account| account.identity.id == account_id), "Unknown account");
                drop(state);
                let outcome = self.reclaim_cache(&account_id, true).await?;
                let mut snapshot = self.0.state.lock().await.snapshot.clone();
                snapshot.notice = Some(outcome);
                return Ok(snapshot);
            },
            Command::ResolveShortcut { account_id, entry_id } => {
                drop(state);
                self.resolve_shortcut(&account_id, &entry_id).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::PinFile { account_id, entry_id, pinned } => {
                drop(state);
                Box::pin(self.pin_file(&account_id, &entry_id, pinned)).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::PinShortcut { account_id, entry_id, pinned } => {
                drop(state);
                Box::pin(self.pin_shortcut(&account_id, &entry_id, pinned)).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::RenameLocal { account_id, entry_id, parent_id, name, replace } => {
                drop(state);
                self.filesystem_rename(&account_id, &entry_id, &parent_id, &name, replace).await.map_err(std::io::Error::from_raw_os_error)?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::DeleteLocal { account_id, entry_id } => {
                drop(state);
                self.filesystem_delete(&account_id, &entry_id).await.map_err(std::io::Error::from_raw_os_error)?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::ResolveNamespace { account_id, entry_id, local, remote, keep_local } => {
                drop(state);
                let work = _work.as_ref().unwrap().clone();
                let engine = self.clone();
                tokio::spawn(async move { let _work = work; engine.resolve_namespace(&account_id, &entry_id, local, remote, keep_local).await }).await??;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::ReviewConflict { account_id, entry_id } => {
                drop(state); self.conflict_owned(account_id, entry_id, None).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::ResolveConflict { account_id, entry_id, review, choice } => {
                drop(state); self.conflict_owned(account_id, entry_id, Some((review, choice))).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::ReviewDeletionConflict { account_id, entry_id } => {
                drop(state); self.deletion_conflict_owned(account_id, entry_id, None).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::ResolveDeletionConflict { account_id, entry_id, review, choice } => {
                drop(state); self.deletion_conflict_owned(account_id, entry_id, Some((review, choice))).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::SetPaused { account_id, paused } => {
                let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
                account.paused = paused;
                if !paused && !account.work_offline && !account.needs_reconnect && account.activated { account.checking = true; }
                state.snapshot.notice = Some(if paused {
                    "Background activity paused. Explicit opens and Sync now checks remain available unless Work offline is enabled; requests already started may finish.".into()
                } else {
                    "Background activity resumed. Work offline, if enabled, still prohibits all network access.".into()
                });
                state.persist()?;
                if !paused { self.enqueue_sync(account_id, _work.as_ref().unwrap().clone()); }
            },
            Command::SetOffline { account_id, offline } => {
                let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
                account.work_offline = offline;
                if !offline && !account.paused && !account.needs_reconnect && account.activated { account.checking = true; }
                state.snapshot.notice = Some(if offline {
                    "Working offline. Cached contents and local saves remain available; requests already started may finish.".into()
                } else {
                    "Working online. Pending work will reconcile with current Drive state; reconnect in the browser if authorization is paused.".into()
                });
                state.persist()?;
                if !offline { self.enqueue_sync(account_id, _work.as_ref().unwrap().clone()); }
            },
            Command::ReviewName { account_id, entry_id } => {
                drop(state); self.resolve_name_owned(account_id, entry_id, None, None, None).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::RenameRemote { account_id, entry_id, reviewed, name } => {
                drop(state); self.resolve_name_owned(account_id, entry_id, Some(reviewed), Some(name), None).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::InspectName { account_id, entry_id, reviewed, destination } => {
                drop(state); self.resolve_name_owned(account_id, entry_id, Some(reviewed), None, Some(destination)).await?;
                return Ok(self.0.state.lock().await.snapshot.clone());
            },
            Command::SyncNow { account_id } => {
                anyhow::ensure!(state.snapshot.accounts.iter().any(|account| account.identity.id == account_id && account.activated), "Unknown activated account");
                let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).unwrap();
                let blocked = if account.work_offline {
                    Some("Work offline is enabled. Turn it off before Sync now; no network check was performed.")
                } else if account.needs_reconnect {
                    Some("Reconnect this account in the browser before retrying Sync now.")
                } else { None };
                if let Some(reason) = blocked {
                    account.check_error = Some(reason.into());
                    state.persist()?;
                    bail!(reason);
                }
                account.checking = true;
                account.check_error = None;
                state.persist()?;
                self.enqueue_check(account_id, _work.as_ref().unwrap().clone());
            },
            Command::Mount { account_id } => {
                anyhow::ensure!(!self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine shutdown in progress");
                let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Unknown account")?;
                anyhow::ensure!(account.activated, "Review and activate the account first");
                if !matches!(account.mount, MountState::Mounted | MountState::Mounting) {
                    account.mount = MountState::Mounting;
                    state.persist()?;
                    self.enqueue_mount(account_id, _work.as_ref().unwrap().clone());
                }
            },
            Command::Unmount { account_id } => {
                anyhow::ensure!(state.snapshot.accounts.iter().any(|a| a.identity.id == account_id), "Unknown account");
                let work = _work.as_ref().unwrap().clone();
                let engine = self.clone();
                tokio::spawn(async move { let _work = work; engine.unmount_account(&account_id).await; });
            },
            Command::OpenStorage { account_id } => {
                anyhow::ensure!(!self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine shutdown in progress");
                let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
                anyhow::ensure!(account.activated, "Review and activate this account before opening storage");
                anyhow::ensure!(matches!(account.mount, MountState::Mounted), "Mount this account before opening storage; retry its mount if it failed");
                state.snapshot.notice = Some(format!("Open storage pending for account {account_id}"));
                let work = _work.as_ref().unwrap().clone();
                let engine = self.clone();
                tokio::spawn(async move {
                    let _work = work;
                    let result = engine.open_storage_default(&account_id).await;
                    let mut state = engine.0.state.lock().await;
                    state.snapshot.notice = Some(match result {
                        Ok(()) => format!("Open storage requested for account {account_id}"),
                        Err(error) => format!("Open storage failed for account {account_id}: {error:#}"),
                    });
                    let _ = state.persist();
                });
            },
            Command::Open { account_id, entry_id } | Command::Reveal { account_id, entry_id } => {
                anyhow::ensure!(!self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine shutdown in progress");
                anyhow::ensure!(state.snapshot.accounts.iter().any(|a| a.identity.id == account_id && a.activated && matches!(a.mount, MountState::Mounted)), "Mount this account before opening files (M)");
                state.snapshot.notice = Some(format!("{} pending for {entry_id} in account {account_id}", if reveal { "Reveal" } else { "Open" }));
                let work = _work.as_ref().unwrap().clone();
                let engine = self.clone();
                tokio::spawn(async move {
                    let _work = work;
                    let result = if reveal { engine.reveal_default(&account_id, &entry_id).await } else { engine.open_default(&account_id, &entry_id).await };
                    let action = if reveal { "Reveal" } else { "Open" };
                    let mut state = engine.0.state.lock().await;
                    state.snapshot.notice = Some(match result {
                        Ok(()) => format!("{action} requested for {entry_id} in account {account_id}"),
                        Err(error) => format!("{action} failed for {entry_id} in account {account_id}: {error:#}"),
                    });
                    let _ = state.persist();
                });
            },
            Command::Cancel | Command::CancelAuthorization { .. } | Command::CancelAuthorizationAttempt { .. } => unreachable!("handled by owned authorization cancellation"),
            Command::ReserveAuthorization { reconnect } => {
                state.validate_authorization(reconnect.as_deref())?;
                state.authorization_reservations.retain(|_, reservation| reservation.created.elapsed() < AUTHORIZATION_RESERVATION_LIFETIME);
                anyhow::ensure!(state.authorization_reservations.len() < MAX_AUTHORIZATION_RESERVATIONS, "Too many pending authorization reservations; cancel an unused receipt or let it expire");
                let id = state.authorization_id()?;
                state.authorization_reservations.insert(id.clone(), AuthorizationReservation { reconnect: reconnect.clone(), created: tokio::time::Instant::now() });
                let mut response = state.snapshot.clone();
                response.authorization_reservation = Some(AuthorizationOperation { id, reconnect });
                return Ok(response);
            },
            connect @ (Command::Connect { .. } | Command::ConnectAuthorization { .. }) => {
                let (operation_id, reconnect) = match connect {
                    Command::Connect { reconnect } => (state.authorization_id()?, reconnect),
                    Command::ConnectAuthorization { operation_id, reconnect } => {
                        let reservation = state.authorization_reservations.get(&operation_id).context("Authorization receipt is unknown, already consumed, cancelled, or expired; reserve a new attempt")?;
                        anyhow::ensure!(reservation.reconnect == reconnect, "Authorization receipt target does not match");
                        anyhow::ensure!(reservation.created.elapsed() < AUTHORIZATION_RESERVATION_LIFETIME, "Authorization receipt expired; reserve a new attempt");
                        state.authorization_reservations.remove(&operation_id);
                        (operation_id, reconnect)
                    },
                    _ => unreachable!(),
                };
                if let Err(error) = state.validate_authorization(reconnect.as_deref()) {
                    state.authorization_outcome(operation_id, None, Some(error.to_string()));
                    return Err(error);
                }
                state.authorization = CancellationToken::new();
                state.authorization_settled = CancellationToken::new();
                state.generation += 1;
                let generation = state.generation;
                let cancel = state.authorization.clone();
                let settled = state.authorization_settled.clone();
                state.snapshot.authorizing = true;
                state.snapshot.authorization_operation = Some(AuthorizationOperation { id: operation_id.clone(), reconnect: reconnect.clone() });
                state.snapshot.notice = Some("Complete authorization in the system browser; Esc cancels".into());
                if let Err(error) = state.persist() {
                    state.snapshot.authorizing = false;
                    state.snapshot.authorization_operation = None;
                    state.authorization_outcome(operation_id, None, Some(error.to_string()));
                    settled.cancel();
                    return Err(error);
                }
                let work = _work.as_ref().unwrap().clone();
                let removed = self.0.work.lock().unwrap().removed.clone();
                let engine = self.clone();
                tokio::spawn(async move {
                    let _work = work;
                    let (account_id, notice) = engine.authorize(generation, cancel, reconnect, removed).await;
                    let mut state = engine.0.state.lock().await;
                    if state.snapshot.authorization_operation.as_ref().is_some_and(|operation| operation.id == operation_id) {
                        state.snapshot.authorizing = false;
                        state.snapshot.authorization_operation = None;
                        state.authorization_outcome(operation_id, account_id, Some(notice));
                        if state.authorization.is_cancelled() {
                            state.snapshot.notice = Some("Authorization cancelled; any completed account connection is retained".into());
                        }
                        if state.persist().is_err() {
                            state.snapshot.notice = Some("Cannot persist authorization outcome; check local storage before continuing".into());
                        }
                    }
                    settled.cancel();
                });
            },
            Command::Activate { account_id, mount_path, cache_bytes, accept_deletion } => {
                anyhow::ensure!(!self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine shutdown in progress");
                anyhow::ensure!(accept_deletion, "Explicit permanent-deletion acknowledgement required");
                anyhow::ensure!(cache_bytes > 0 && cache_bytes <= i64::MAX as u64, "Cache budget must be a positive byte count");
                let index = state.snapshot.accounts.iter().position(|a| a.identity.id == account_id).context("Unknown account")?;
                anyhow::ensure!(!matches!(state.snapshot.accounts[index].mount, MountState::Mounted | MountState::Mounting), "Safely unmount this account before reapproving its location (U)");
                validate_mount_path(&mount_path, &state.snapshot.accounts, &account_id)?;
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
                self.enqueue_mount(account_id, _work.as_ref().unwrap().clone());
                self.start_sync_worker();
            },
            Command::Browse { account_id, folder_id, more } => {
                let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Unknown account")?;
                anyhow::ensure!(account.activated, "Review and activate the account first");
                if account.work_offline {
                    if account.listings.iter().any(|listing| listing.folder_id == folder_id && listing.namespace_available()) { return Ok(state.snapshot.clone()); }
                    return Err(std::io::Error::from_raw_os_error(libc::ENETDOWN).into());
                }
                anyhow::ensure!(!account.needs_reconnect, "Reconnect this account before retrying");
                anyhow::ensure!(!account.listings.iter().any(|l| l.state == Discovery::Loading), "Account discovery is already loading; wait before browsing another folder");
                anyhow::ensure!(folder_id == account.identity.root_id || account.listings.iter().flat_map(|l| &l.entries).chain(&account.shortcut_targets).any(|e| e.id == folder_id && e.is_folder()), "Folder not discovered in this account");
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
                let work = _work.as_ref().unwrap().clone();
                let engine = self.clone();
                let background = BACKGROUND_WORK.try_with(|background| *background).unwrap_or(false);
                let cancel = DISCOVERY_CANCELLATION.try_with(Clone::clone).unwrap_or_else(|_| self.0.discovery_cancellation.lock().unwrap().clone());
                tokio::spawn(DISCOVERY_CANCELLATION.scope(cancel, BACKGROUND_WORK.scope(background, async move { let _work = work; engine.browse(account_id, folder_id, page).await; })));
            },
            Command::Quit => unreachable!("Quit is handled before admission"),
        }
        Ok(state.snapshot.clone())
    }

    async fn cancel_authorization(&self, command: Command) -> Result<Snapshot> {
        let (requested, strict) = match command {
            Command::Cancel => (None, false),
            Command::CancelAuthorization { operation_id, reconnect } => (Some(AuthorizationOperation { id: operation_id, reconnect }), true),
            Command::CancelAuthorizationAttempt { operation_id, reconnect } => (Some(AuthorizationOperation { id: operation_id, reconnect }), false),
            _ => unreachable!(),
        };
        let (operation, settled) = {
            let mut state = self.0.state.lock().await;
            if let Some(requested) = &requested {
                if !strict { state.retire_authorization_id(&requested.id); }
                if let Some(reservation) = state.authorization_reservations.get(&requested.id) {
                    anyhow::ensure!(!strict, "Authorization operation has not started; cancel its reservation instead");
                    anyhow::ensure!(reservation.reconnect == requested.reconnect, "Authorization receipt target does not match");
                    state.authorization_reservations.remove(&requested.id);
                    state.authorization_outcome(requested.id.clone(), None, Some("Authorization cancelled before it started; existing accounts are unchanged".into()));
                    return Ok(state.snapshot.clone());
                }
            }
            let active = state.snapshot.authorization_operation.clone();
            if let (Some(requested), Some(active)) = (&requested, &active) {
                anyhow::ensure!(requested.id != active.id || requested.reconnect == active.reconnect, "Authorization operation target does not match");
            }
            let matches = active.as_ref().is_some_and(|active| requested.as_ref().is_none_or(|requested| requested == active));
            if !matches {
                anyhow::ensure!(!strict, "Authorization operation is no longer active for this target; refresh before cancelling");
                if requested.is_none() {
                    state.snapshot.notice = Some("No authorization is pending; any completed account connection is retained".into());
                    state.persist()?;
                }
                return Ok(state.snapshot.clone());
            }
            (active.unwrap(), state.authorization_settled.clone())
        };
        {
            // A save already in publication must finish committing its identity.
            // Revalidate after waiting: this token can never cancel a later op.
            let _publication = self.0.publication.lock().await;
            let mut state = self.0.state.lock().await;
            if state.snapshot.authorization_operation.as_ref() == Some(&operation) {
                state.authorization.cancel();
                state.snapshot.notice = Some("Authorization cancelled; any completed account connection is retained".into());
                // Settlement owns the durable result. An error persisting an
                // intermediate notice must not acknowledge before that fence.
                let _ = state.persist();
            }
        }
        settled.cancelled().await;
        Ok(self.0.state.lock().await.snapshot.clone())
    }

    async fn resolve_name_owned(&self, account: String, entry: String, reviewed: Option<Entry>, name: Option<String>, destination: Option<PathBuf>) -> Result<()> {
        let work = self.admit_account_work(&account)?;
        let engine = self.clone();
        tokio::spawn(async move {
            let _work = work;
            let result = engine.resolve_name_checked(&account, &entry, reviewed.as_ref(), name.as_deref(), destination.as_deref()).await;
            if let Err(error) = &result {
                let mut state = engine.0.state.lock().await;
                state.snapshot.notice = Some(format!("Name resolution failed: {error:#}")); state.persist()?;
            }
            result
        }).await?
    }

    async fn resolve_name_checked(&self, account_id: &str, entry_id: &str, reviewed: Option<&Entry>, name: Option<&str>, destination: Option<&Path>) -> Result<()> {
        let result = self.resolve_name(account_id, entry_id, reviewed, name, destination).await;
        if result.as_ref().err().and_then(|e| e.downcast_ref::<ProviderError>()).is_some_and(|e| matches!(e, ProviderError::Unauthorized)) {
            let mut state = self.0.state.lock().await;
            if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id) { account.needs_reconnect = true; }
            state.persist()?;
        }
        result
    }

    async fn resolve_name(&self, account_id: &str, entry_id: &str, reviewed: Option<&Entry>, name: Option<&str>, destination: Option<&Path>) -> Result<()> {
        let (expected, parent) = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id && a.activated).context("Unknown activated account")?;
            anyhow::ensure!(!account.needs_reconnect, "Reconnect this account before resolving names");
            let listing = account.listings.iter().find(|l| l.entries.iter().any(|e| e.id == entry_id)).context("Entry not discovered in this account")?;
            anyhow::ensure!(listing.state == Discovery::Complete, "Refresh complete sibling discovery before resolving names");
            let entry = listing.entries.iter().find(|e| e.id == entry_id).unwrap();
            if let Some(reviewed) = reviewed { anyhow::ensure!(reviewed == entry, "Reviewed remote metadata changed; refresh the folder and review again before resolving names"); }
            if let Some(name) = name {
                anyhow::ensure!(!name.is_empty() && name != "." && name != ".." && name.len() <= 255 && !name.contains(['/', '\0']), "Choose a Linux-representable name");
                anyhow::ensure!(!listing.entries.iter().any(|e| e.id != entry_id && e.name == name), "Sibling name already exists; no overwrite is permitted");
            }
            (entry.clone(), listing.folder_id.clone())
        };
        let credentials = self.write_credentials(account_id).await?;
        let metadata = self.provider_call(account_id, self.0.dependencies.drive.name_metadata(&credentials, entry_id)).await?;
        self.require_my_drive_entry(account_id, &credentials, &metadata.entry).await?;
        let mut comparable = metadata.entry.clone();
        comparable.access = expected.access.clone();
        anyhow::ensure!(comparable == expected, "Remote identity or metadata changed; refresh before resolving names");
        if let Some(name) = name {
            anyhow::ensure!(metadata.can_rename, "Remote owner does not permit renaming; inspection download remains available when permitted");
            let mut page = None;
            loop {
                let siblings = self.provider_call(account_id, self.0.dependencies.drive.list(&credentials, &parent, page.as_deref())).await?;
                anyhow::ensure!(!siblings.incomplete && !siblings.entries.iter().any(|e| e.id != entry_id && e.name == name), "Remote sibling collision or incomplete discovery; refresh before rename");
                page = siblings.next_page; if page.is_none() { break; }
            }
            let changed = self.provider_call(account_id, self.0.dependencies.drive.rename(&credentials, &metadata, name)).await?;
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
                let expected_bytes = expected.size.as_deref().context("Missing inspection size")?.parse::<u64>()?;
                let _reservation = self.reserve_inspection(&pinned, expected_bytes).await?;
                self.provider_call(account_id, self.0.dependencies.drive.download(&credentials, &expected, &partial)).await?;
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

    async fn authorize(&self, generation: u64, cancel: CancellationToken, reconnect: Option<String>, removed: HashMap<String, u64>) -> (Option<String>, String) {
        let authorization = self.0.dependencies.drive.authorize(cancel.clone());
        let authorization = async {
            match &reconnect {
                // Authorization bypasses the auth pause it is repairing, but
                // switching offline during consent blocks the next HTTP call.
                Some(account_id) => PROVIDER_POLICY.scope((self.clone(), Arc::from(account_id.as_str()), true), authorization).await,
                None => authorization.await,
            }
        };
        let authorized = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(ProviderError::Cancelled),
            result = authorization => result,
        };
        let _publication = self.0.publication.lock().await;
        {
            let state = self.0.state.lock().await;
            if state.generation != generation || cancel.is_cancelled() {
                return (None, "Authorization cancelled; any completed account connection is retained".into());
            }
        }
        let result = async {
            let (identity, credentials) = authorized?;
            anyhow::ensure!(!identity.id.is_empty() && !identity.root_id.is_empty() && !identity.email.is_empty(), "Google returned incomplete account identity");
            anyhow::ensure!(!self.0.work.lock().unwrap().fenced.contains(&identity.id), "This account has a staged disconnect; finish removal before connecting it again");
            anyhow::ensure!(removed.get(&identity.id) == self.0.work.lock().unwrap().removed.get(&identity.id), "This account was disconnected during browser authorization; start a fresh connection explicitly");
            let locks = self.account_locks(&identity.id);
            let _credentials = locks.credentials.lock().await;
            if let Some(id) = &reconnect {
                anyhow::ensure!(id == &identity.id, "Reconnection returned a different Google account; existing account is unchanged");
            }
            if cancel.is_cancelled() { bail!("Authorization cancelled"); }
            {
                let state = self.0.state.lock().await;
                anyhow::ensure!(!self.0.work.lock().unwrap().fenced.contains(&identity.id), "This account has a staged disconnect; finish removal before connecting it again");
                anyhow::ensure!(removed.get(&identity.id) == self.0.work.lock().unwrap().removed.get(&identity.id), "This account was disconnected during browser authorization; start a fresh connection explicitly");
                anyhow::ensure!(!state.snapshot.accounts.iter().any(|account| account.identity.id == identity.id && account.work_offline), "Authorization completed while working offline; turn online and reconnect again");
            }
            let store = self.0.dependencies.credentials.clone();
            let id = identity.id.clone();
            let saved = tokio::task::spawn_blocking(move || store.save(&id, &credentials)).await?;
            // Successful publication is reflected only with the generation-checked
            // identity commit below; cancellation must not publish early success.
            if let Err(error) = saved { self.credential_result::<()>(&identity.id, Err(error)).await?; }
            Ok::<_, anyhow::Error>(identity)
        }.await;
        let mut state = self.0.state.lock().await;
        if state.generation != generation || cancel.is_cancelled() {
            return (None, "Authorization cancelled; any completed account connection is retained".into());
        }
        let result: Result<String> = (|| {
            let identity = result?;
            let account_id = identity.id.clone();
            if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == identity.id) {
                account.identity = identity;
                account.needs_reconnect = false;
                account.credential_health = CredentialHealth::Available;
                if account.activated && !account.paused && !account.work_offline { account.checking = true; }
                if account.activated { self.enqueue_sync(account.identity.id.clone(), self.admit_account_work(&account.identity.id)?); }
            } else {
                anyhow::ensure!(state.snapshot.accounts.len() < 4, "At most four accounts can be connected");
                state.snapshot.accounts.push(Account { identity, mount_path: PathBuf::new(), cache_bytes: DEFAULT_CACHE_BYTES, cache_usage: Default::default(), cache_access: Default::default(), activated: false, needs_reconnect: false, credential_health: CredentialHealth::Available, work_offline: false, paused: false, checking: false, last_successful_check: None, check_error: None, listings: Vec::new(), mount: MountState::Unmounted, mount_identity: None, downloads: Vec::new(), uploads: Vec::new(), conflicts: Vec::new(), remote_files: Vec::new(), discovery_holds: Default::default(), pending_deletions: Vec::new(), cached_entries: Vec::new(), namespace_changes: Vec::new(), shortcut_targets: Vec::new(), shortcut_errors: Default::default(), pinned_shortcuts: Vec::new(), pins: Vec::new() });
            }
            Ok(account_id)
        })();
        let account_id = result.as_ref().ok().cloned();
        let notice = match result {
            Ok(_) => "Account authorized. Review activation before browsing; filesystem NOT mounted.".into(),
            Err(error) => error.to_string(),
        };
        state.snapshot.notice = Some(notice.clone());
        if state.persist().is_err() {
            let notice = "Cannot persist account state; check local storage before continuing".to_owned();
            state.snapshot.notice = Some(notice.clone());
            return (None, notice);
        }
        (account_id, notice)
    }

    async fn browse(&self, account_id: String, folder_id: String, page: Option<String>) {
        if let Err(error) = self.discover(&account_id, &folder_id, page.as_deref()).await {
            let mut state = self.0.state.lock().await;
            let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id) else { return; };
            if matches!(error, ProviderError::Unauthorized) { account.needs_reconnect = true; }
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
        let credentials = self.write_credentials(account_id).await.map_err(|error| {
            error.downcast_ref::<ProviderError>().cloned().unwrap_or_else(|| ProviderError::Configuration(error.to_string()))
        })?;
        let (cursor, replay, remote_folder_id, root_id) = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
            let remote_folder_id = remote_entry_id(account, folder_id).ok_or_else(|| ProviderError::Configuration("Folder is still pending upload; retry after it reaches Drive".into()))?.to_owned();
            let listing = find_listing(&state.snapshot, account_id, folder_id)?;
            (listing.change_cursor.clone(), listing.replay_pending, remote_folder_id, account.identity.root_id.clone())
        };
        self.provider_call(account_id, self.0.dependencies.drive.verify_scope(&credentials, &root_id)).await?;
        self.provider_call(account_id, self.0.dependencies.drive.verify_scope(&credentials, &remote_folder_id)).await?;
        {
            match self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, &remote_folder_id)).await {
            Ok(remote) => {
                if remote.entry.id != remote_folder_id || !remote.entry.is_folder() { return Err(ProviderError::InvalidResponse); }
                self.require_my_drive_entry(account_id, &credentials, &remote.entry).await?;
                let mut state = self.0.state.lock().await;
                let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
                account.remote_files.retain(|known| known.entry.id != remote_folder_id);
                account.remote_files.push(remote);
                persist_discovery(&mut state)?;
                }
                // Metadata-only adapters may not implement write inspection.
                Err(ProviderError::Configuration(_)) => {},
                Err(error) => return Err(error),
            }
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
                None => self.provider_call(account_id, self.0.dependencies.drive.start_changes(&credentials)).await?,
            };
            let mut state = self.0.state.lock().await;
            find_listing_mut(&mut state.snapshot, account_id, folder_id)?.change_cursor = Some(cursor);
            persist_discovery(&mut state)?;
        }
        if !replay {
            let page = self.provider_call(account_id, self.0.dependencies.drive.list(&credentials, &remote_folder_id, page)).await?;
            if page.entries.iter().any(|entry| entry.id.is_empty() || !entry.parents.iter().any(|id| id == &remote_folder_id)) {
                return Err(ProviderError::InvalidResponse);
            }
            let mut incoming = Vec::with_capacity(page.entries.len());
            for entry in page.entries {
                if self.admit_shortcut_metadata(account_id, &credentials, &entry).await? { incoming.push(entry); }
            }
            let mut state = self.0.state.lock().await;
            reconcile_upload_inventory(&mut state.snapshot, account_id, &mut incoming);
            if let Some(account) = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id) {
                incoming.retain(|entry| !namespace::hidden(account, &entry.id) && entry.parents.iter().any(|parent| parent == folder_id));
            }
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
                // A recovered ancestor need not emit a metadata change. Reinspect
                // retained item holds; only ancestry-resolved observations clear
                // them, and incomplete folder inventories remain held.
                .filter(|entry| account.discovery_holds.contains_key(&entry.id))
                .filter_map(|entry| remote_entry_id(account, &entry.id).map(str::to_owned)).collect::<Vec<_>>()
        };
        for id in uncertain {
            match self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, &id)).await {
                Ok(remote) => {
                    if remote.entry.id != id { return Err(ProviderError::InvalidResponse); }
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
        // Changes replay can be idle when only an ancestor's accessibility
        // recovers. Retry previously unresolved shortcuts without requiring a
        // separate user resolution action or a full directory enumeration.
        let unresolved = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
            account.listings.iter().find(|listing| listing.folder_id == folder_id).ok_or(ProviderError::InvalidResponse)?.entries.iter()
                .filter(|entry| entry.is_shortcut() && account.shortcut_errors.contains_key(&entry.id)).cloned().collect::<Vec<_>>()
        };
        for entry in unresolved {
            if !self.admit_shortcut_metadata(account_id, &credentials, &entry).await? {
                let mut state = self.0.state.lock().await;
                let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
                discovery::invalidate_scope(account, &entry.id);
                persist_discovery(&mut state)?;
            }
        }
        loop {
            let cursor = {
                let state = self.0.state.lock().await;
                find_listing(&state.snapshot, account_id, folder_id)?.change_cursor.clone().ok_or(ProviderError::InvalidResponse)?
            };
            let changes = self.provider_call(account_id, self.0.dependencies.drive.changes(&credentials, &cursor)).await?;
            if changes.next_page.is_some() == changes.new_start.is_some()
                || changes.next_page.as_ref() == Some(&cursor)
                || changes.changes.iter().any(|change| change.id.is_empty() || change.entry.as_ref().is_some_and(|entry| entry.id != change.id) || (!change.removed && change.entry.is_none())) {
                return Err(ProviderError::InvalidResponse);
            }
            // A root disappearing during replay cannot authorize any removals.
            self.provider_call(account_id, self.0.dependencies.drive.verify_scope(&credentials, &root_id)).await?;
            self.provider_call(account_id, self.0.dependencies.drive.verify_scope(&credentials, &remote_folder_id)).await?;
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
            let scope_held = !account.discovery_holds.is_empty() && discovery::scope_held(account, folder_id);
            let paused = account.discovery_holds.iter().find(|(held, reason)| {
                scope_held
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
            // Publish completed inventory once; rebuilding it again below used
            // to duplicate all name-index allocations on every changes page.
            if finished && !listing.incomplete {
                let result = listing.state.clone();
                listing.state = Discovery::Complete;
                listing.refresh_namespace();
                listing.state = result;
            } else {
                listing.refresh_namespace();
            }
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
    if entries.len() == 1 {
        let entry = entries.into_iter().next().expect("one observed entry");
        if let Some(known) = known.iter_mut().find(|known| known.id == entry.id) { *known = entry; }
        else { known.push(entry); }
        return;
    }
    let mut positions: std::collections::HashMap<String, usize> = known.iter().enumerate().map(|(index, entry)| (entry.id.clone(), index)).collect();
    for entry in entries {
        if let Some(&index) = positions.get(&entry.id) { known[index] = entry; }
        else {
            positions.insert(entry.id.clone(), known.len());
            known.push(entry);
        }
    }
}

// Resolve existing ancestors without creating anything. In particular a
// refused nested location must not create namespace work in another account.
fn validate_mount_path(path: &Path, accounts: &[Account], account_id: &str) -> Result<()> {
    anyhow::ensure!(path.is_absolute(), "Mount location must be an absolute directory path");
    // Reject lexically first: even statting a nested mounted path can call
    // back into this engine's FUSE server while its state mutex is held.
    let mut lexical = PathBuf::new();
    for component in path.components() {
        anyhow::ensure!(!matches!(component, Component::ParentDir), "Mount path cannot contain parent-directory traversal");
        if !matches!(component, Component::CurDir) { lexical.push(component); }
    }
    anyhow::ensure!(!accounts.iter().any(|account| account.identity.id != account_id && account.activated
        && (account.mount_path.starts_with(&lexical) || lexical.starts_with(&account.mount_path))),
        "Mount locations must be separate dedicated directories");
    let mut existing = PathBuf::new();
    let mut missing = PathBuf::new();
    for component in path.components() {
        anyhow::ensure!(!matches!(component, Component::ParentDir), "Mount path cannot contain parent-directory traversal");
        if !missing.as_os_str().is_empty() { missing.push(component); continue; }
        existing.push(component);
        match fs::symlink_metadata(&existing) {
            Ok(metadata) => anyhow::ensure!(!metadata.file_type().is_symlink(), "Mount path cannot traverse symbolic links"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                existing.pop();
                missing.push(component);
            }
            Err(error) => return Err(error.into()),
        }
    }
    let resolved = fs::canonicalize(existing)?.join(missing);
    anyhow::ensure!(!accounts.iter().any(|account| account.identity.id != account_id && account.activated
        && (account.mount_path.starts_with(&resolved) || resolved.starts_with(&account.mount_path))),
        "Mount locations must be separate dedicated directories");
    Ok(())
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
        && left.parents == right.parents && left.size == right.size && left.modified_time == right.modified_time && left.shortcut == right.shortcut
}

#[cfg(test)]
mod request_policy_tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct UnusedCredentials;
    impl CredentialStore for UnusedCredentials {
        fn load(&self, _: &str) -> Result<Credentials> { unreachable!("Scoped adapter regression does not load credentials") }
        fn save(&self, _: &str, _: &Credentials) -> Result<()> { unreachable!("Scoped adapter regression does not save credentials") }
        fn remove(&self, _: &str) -> Result<()> { unreachable!("Scoped adapter regression does not remove credentials") }
    }

    #[tokio::test]
    async fn switching_offline_during_upload_inspection_blocks_the_next_http_mutation() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            loop {
                let mut bytes = [0; 1024];
                let count = socket.read(&mut bytes).await.unwrap();
                assert_ne!(count, 0);
                request.extend_from_slice(&bytes[..count]);
                if request.windows(4).any(|bytes| bytes == b"\r\n\r\n") { break; }
            }
            assert!(String::from_utf8_lossy(&request).starts_with("GET /files/parent?"));
            entered_tx.send(()).unwrap();
            release_rx.await.unwrap();
            let body = serde_json::json!({"id":"parent", "title":"parent", "mimeType":"application/vnd.google-apps.folder",
                "parents":[], "version":"1", "etag":"\"parent-tag\"", "labels":{"trashed":false},
                "capabilities":{"canEdit":true,"canModifyContent":true,"canAddChildren":true}}).to_string();
            let response = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            socket.write_all(response.as_bytes()).await.unwrap();
            assert!(tokio::time::timeout(std::time::Duration::from_millis(100), listener.accept()).await.is_err(), "Offline policy must prevent the subsequent folder-create HTTP request");
        });
        let google = Arc::new(crate::google::Google::controlled_http(endpoint));
        let directory = tempfile::tempdir().unwrap();
        let engine = Engine::open(&directory.path().join("state.sqlite"), Dependencies { drive: google.clone(), credentials: Arc::new(UnusedCredentials) }).unwrap();
        {
            let mut state = engine.0.state.lock().await;
            state.snapshot.accounts.push(Account {
                identity: Identity { id: "account".into(), root_id: "parent".into(), email: "controlled@example.test".into(), name: "Controlled".into() },
                mount_path: PathBuf::new(), cache_bytes: DEFAULT_CACHE_BYTES, activated: false, needs_reconnect: false, credential_health: CredentialHealth::Unknown, work_offline: false,
                paused: false, checking: false, last_successful_check: None, check_error: None,
                listings: vec![], mount: MountState::Unmounted, mount_identity: None, downloads: vec![], uploads: vec![], conflicts: vec![],
                remote_files: vec![], discovery_holds: Default::default(), pending_deletions: vec![], cached_entries: vec![],
                namespace_changes: vec![],
                shortcut_targets: vec![], shortcut_errors: Default::default(), pinned_shortcuts: vec![], pins: vec![],
                cache_usage: Default::default(), cache_access: Default::default(),
            });
            state.persist().unwrap();
        }
        let running = {
            let engine = engine.clone();
            tokio::spawn(async move {
                let credentials = Credentials { access_token: "controlled".into(), refresh_token: "controlled".into() };
                let upload = UploadRequest { entry: Entry { shortcut: None, id: "reserved".into(), name: "new-folder".into(), mime_type: "application/vnd.google-apps.folder".into(),
                    parents: vec!["parent".into()], size: None, modified_time: None, version: None, content_revision: None, access: None }, expected_revision: None };
                engine.provider_call("account", google.upload(&credentials, &upload, Path::new("/not-opened-for-folders"))).await
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(2), entered_rx).await.unwrap().unwrap();
        let snapshot = engine.command(Command::SetOffline { account_id: "account".into(), offline: true }).await.unwrap();
        assert!(snapshot.accounts[0].work_offline);
        release_tx.send(()).unwrap();
        assert!(matches!(tokio::time::timeout(std::time::Duration::from_secs(2), running).await.unwrap().unwrap(), Err(ProviderError::Unavailable)));
        server.await.unwrap();
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use async_trait::async_trait;

    #[derive(Default)]
    struct SlowInventory {
        entered: tokio::sync::Notify,
        release: tokio::sync::Notify,
        upload_entered: tokio::sync::Notify,
        upload_release: tokio::sync::Notify,
        uploading: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl Drive for SlowInventory {
        async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> { unreachable!() }
        async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> { Ok(credentials.clone()) }
        async fn verify_scope(&self, _: &Credentials, _: &str) -> Result<(), ProviderError> { Ok(()) }
        async fn list(&self, _: &Credentials, _: &str, _: Option<&str>) -> Result<Page, ProviderError> { unreachable!("The retained inventory must use its change cursor") }
        async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("baseline".into()) }
        async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
            if !self.uploading.load(std::sync::atomic::Ordering::SeqCst) {
                self.entered.notify_one();
                self.release.notified().await;
            }
            Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("checked".into()) })
        }
        async fn inspect(&self, _: &Credentials, entry: &str) -> Result<RemoteFile, ProviderError> {
            if entry == "retained" { Err(ProviderError::NotFound) }
            else { Err(ProviderError::Configuration("Metadata-only fixture root".into())) }
        }
        async fn upload(&self, _: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
            assert_eq!(request.entry.id, "retained", "Quit must not start a later queued upload");
            assert_eq!(fs::read(source).unwrap(), b"acknowledged local save");
            self.upload_entered.notify_one();
            self.upload_release.notified().await;
            let mut entry = request.entry.clone();
            entry.version = Some("committed".into());
            Ok(RemoteFile { entry, revision: "committed-revision".into(), can_edit: true, can_add_children: false })
        }
    }

    struct Vault;
    impl CredentialStore for Vault {
        fn load(&self, _: &str) -> Result<Credentials> { Ok(Credentials { access_token: "test".into(), refresh_token: "test".into() }) }
        fn save(&self, _: &str, _: &Credentials) -> Result<()> { Ok(()) }
        fn remove(&self, _: &str) -> Result<()> { unreachable!() }
    }

    #[tokio::test]
    async fn quit_interrupts_background_inventory_without_losing_retained_entries() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("state.sqlite");
        let drive = Arc::new(SlowInventory::default());
        let deps = || Dependencies { drive: drive.clone(), credentials: Arc::new(Vault) };
        let engine = seeded_engine(&database, deps()).await;
        engine.enqueue_sync("account".into(), engine.admit_account_work("account").unwrap());
        tokio::time::timeout(std::time::Duration::from_secs(1), drive.entered.notified()).await.unwrap();
        let quit = tokio::time::timeout(std::time::Duration::from_secs(4), engine.command(Command::Quit)).await;
        drive.release.notify_waiters();
        quit.expect("Quit must finish without waiting for read-only background inventory").unwrap();
        drop(engine);
        let restarted = Engine::open(&database, deps()).unwrap();
        let snapshot = restarted.command(Command::Snapshot).await.unwrap();
        let listing = &snapshot.accounts[0].listings[0];
        assert_eq!(listing.entries[0].id, "retained");
        assert_eq!(listing.change_cursor.as_deref(), Some("retained-cursor"));
        assert!(listing.namespace_available(), "Interrupted inventory must preserve the previously verified namespace");
        restarted.command(Command::Quit).await.unwrap();
    }

    #[tokio::test]
    async fn quit_waits_for_started_upload_and_retains_later_pending_save() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("state.sqlite");
        let drive = Arc::new(SlowInventory::default());
        drive.uploading.store(true, std::sync::atomic::Ordering::SeqCst);
        let deps = || Dependencies { drive: drive.clone(), credentials: Arc::new(Vault) };
        let engine = seeded_engine(&database, deps()).await;
        for id in ["retained", "queued"] {
            fs::write(engine.working_path("account", id), b"acknowledged local save").unwrap();
            let mut state = engine.0.state.lock().await;
            let account = &mut state.snapshot.accounts[0];
            let mut entry = account.listings[0].entries[0].clone();
            entry.id = id.into();
            account.uploads.push(PendingUpload { entry_id: id.into(), remote_id: Some(id.into()), parent_id: "root".into(), generation: 1,
                state: UploadState::Pending, baseline: None, entry, committed_generation: 0, attempt_generation: None, write_denied: false });
            state.persist().unwrap();
        }
        engine.enqueue_sync("account".into(), engine.admit_account_work("account").unwrap());
        // Setup includes durable writes; this is a deadlock guard, not a latency assertion.
        tokio::time::timeout(std::time::Duration::from_secs(5), drive.upload_entered.notified()).await.expect("Pending upload must reach the provider before Quit");
        let mut quit = tokio::spawn({ let engine = engine.clone(); async move { engine.command(Command::Quit).await } });
        assert!(tokio::time::timeout(std::time::Duration::from_millis(50), &mut quit).await.is_err(), "Quit must wait for the remote mutation and its durable publication");
        drive.upload_release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), quit).await.expect("Quit must finish after the started upload is released").unwrap().unwrap();
        drop(engine);
        let restarted = Engine::open(&database, deps()).unwrap();
        let snapshot = restarted.command(Command::Snapshot).await.unwrap();
        let uploads = &snapshot.accounts[0].uploads;
        assert_eq!(uploads[0].state, UploadState::Uploaded);
        assert_eq!(uploads[0].committed_generation, 1);
        assert_eq!(uploads[0].baseline.as_ref().unwrap().revision, "committed-revision");
        assert_eq!(uploads[1].state, UploadState::Pending);
        assert_eq!(uploads[1].committed_generation, 0);
        for id in ["retained", "queued"] {
            assert_eq!(fs::read(restarted.working_path("account", id)).unwrap(), b"acknowledged local save");
        }
        restarted.command(Command::Quit).await.unwrap();
    }

    #[tokio::test]
    async fn refused_quit_releases_skipped_explicit_check_for_retry() {
        let directory = tempfile::tempdir().unwrap();
        let drive = Arc::new(SlowInventory::default());
        let engine = seeded_engine(&directory.path().join("state.sqlite"), Dependencies { drive: drive.clone(), credentials: Arc::new(Vault) }).await;
        let locks = engine.account_locks("account");
        let cycle = locks.cycle.lock().await;
        let publication = engine.0.publication.lock().await;
        engine.command(Command::SyncNow { account_id: "account".into() }).await.unwrap();
        let quit = tokio::spawn({ let engine = engine.clone(); async move { engine.command(Command::Quit).await } });
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !engine.0.stopping.load(std::sync::atomic::Ordering::SeqCst) { tokio::task::yield_now().await; }
        }).await.unwrap();
        drop(cycle);
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                let idle = engine.0.idle.notified();
                tokio::pin!(idle);
                idle.as_mut().enable();
                if engine.0.work.lock().unwrap().active == 0 { break; }
                idle.await;
            }
        }).await.unwrap();
        let error = tokio::time::timeout(std::time::Duration::from_secs(4), quit).await.unwrap().unwrap().unwrap_err();
        assert!(format!("{error:#}").contains("credential publication"));
        drop(publication);
        let interrupted = engine.command(Command::Snapshot).await.unwrap();
        let account = &interrupted.accounts[0];
        assert!(!account.checking, "A skipped check must not stay visibly active after Quit is refused");
        assert!(account.check_error.as_deref().is_some_and(|error| error.contains("interrupted") && error.contains("Sync now")));
        engine.command(Command::SyncNow { account_id: "account".into() }).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), drive.entered.notified()).await.expect("Retry must perform a new provider check");
        drive.uploading.store(true, std::sync::atomic::Ordering::SeqCst);
        drive.release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                let snapshot = engine.command(Command::Snapshot).await.unwrap();
                if !snapshot.accounts[0].checking {
                    assert!(snapshot.accounts[0].check_error.is_none());
                    assert!(snapshot.accounts[0].last_successful_check.is_some());
                    break;
                }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        engine.command(Command::Quit).await.unwrap();
    }

    async fn seeded_engine(database: &Path, dependencies: Dependencies) -> Engine {
        let mount = database.parent().unwrap().join("mount");
        fs::create_dir(&mount).unwrap();
        let metadata = fs::metadata(&mount).unwrap();
        let engine = Engine::open(database, dependencies).unwrap();
        let account: Account = serde_json::from_value(serde_json::json!({
            "identity": { "id": "account", "email": "account@example.test", "name": "Account", "root_id": "root" },
            "mount_path": mount, "mount_identity": [metadata.dev(), metadata.ino()], "cache_bytes": DEFAULT_CACHE_BYTES,
            "activated": true, "needs_reconnect": false,
            "listings": [{ "folder_id": "root", "entries": [{ "id": "retained", "name": "retained.txt", "mime_type": "text/plain", "parents": ["root"] }],
                "state": "Complete", "next_page": null, "last_success": 1, "incomplete": false, "change_cursor": "retained-cursor", "replay_pending": false }]
        })).unwrap();
        {
            let mut state = engine.0.state.lock().await;
            state.snapshot.accounts.push(account);
            state.snapshot.accounts[0].listings[0].refresh_namespace();
            state.persist().unwrap();
        }
        engine
    }
}
