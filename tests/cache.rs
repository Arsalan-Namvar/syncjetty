mod support;

use async_trait::async_trait;
use std::{
    collections::BTreeMap,
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering}},
    time::Duration,
};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

const ALPHA: &[u8] = b"alpha: exact cloud bytes\0\xff\n123456";
const BETA: &[u8] = b"beta: independent bytes\0\xfe\n1234567";
const GAMMA: &[u8] = b"gamma: third cloud bytes\0\xfd\n123456";
const SAVED: &[u8] = b"acknowledged offline save\0\xff\n";
const PINNED: &[u8] = b"pinned shortcut target\0\xfc\n";

#[derive(Default)]
struct Vault(Mutex<BTreeMap<String, Credentials>>);
impl CredentialStore for Vault {
    fn remove(&self, id: &str) -> anyhow::Result<()> { self.0.lock().unwrap().remove(id); Ok(()) }
    fn load(&self, id: &str) -> anyhow::Result<Credentials> {
        self.0.lock().unwrap().get(id).cloned().ok_or_else(|| anyhow::anyhow!("credentials unavailable"))
    }
    fn save(&self, id: &str, value: &Credentials) -> anyhow::Result<()> {
        self.0.lock().unwrap().insert(id.into(), value.clone());
        Ok(())
    }
}

struct PersistentVault(PathBuf);
impl CredentialStore for PersistentVault {
    fn remove(&self, id: &str) -> anyhow::Result<()> {
        match std::fs::remove_file(self.0.join(format!("{id}.json"))) { Ok(()) => {}, Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}, Err(error) => return Err(error.into()) }
        std::fs::File::open(&self.0)?.sync_all()?; Ok(())
    }
    fn load(&self, id: &str) -> anyhow::Result<Credentials> {
        let (access_token, refresh_token) = serde_json::from_slice::<(String, String)>(&std::fs::read(self.0.join(format!("{id}.json")))?)?;
        Ok(Credentials { access_token, refresh_token })
    }
    fn save(&self, id: &str, credentials: &Credentials) -> anyhow::Result<()> {
        std::fs::create_dir_all(&self.0)?;
        std::fs::write(self.0.join(format!("{id}.json")), serde_json::to_vec(&(&credentials.access_token, &credentials.refresh_token))?)?;
        Ok(())
    }
}

fn open_persistent(database: &Path, cloud: &Arc<Cloud>, space: &Arc<Space>) -> Engine {
    Engine::open_with_disk_space(database, Dependencies {
        drive: cloud.clone(), credentials: Arc::new(PersistentVault(database.with_extension("credentials"))),
    }, space.clone()).unwrap()
}

struct Space(AtomicU64);
impl DiskSpace for Space {
    fn available_bytes(&self, _: &Path) -> std::io::Result<u64> { Ok(self.0.load(Ordering::SeqCst)) }
}
impl Default for Space {
    fn default() -> Self { Self(AtomicU64::new(u64::MAX)) }
}

#[derive(Clone)]
struct Item { file: RemoteFile, bytes: Vec<u8> }
struct Cloud {
    items: Mutex<BTreeMap<(String, String), Item>>,
    authorizations: AtomicUsize,
    downloads: Mutex<BTreeMap<(String, String), usize>>,
    interrupted: AtomicBool,
    deletes: AtomicUsize,
    namespace_mutations: AtomicUsize,
    uploads: AtomicUsize,
    uploads_paused: AtomicBool,
    failures: Mutex<BTreeMap<(String, String), ProviderError>>,
    incremental: Mutex<BTreeMap<String, Vec<String>>>,
    observations: Mutex<BTreeMap<String, Vec<MetadataChange>>>,
    download_gate: Mutex<Option<(String, Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    refresh_gate: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}
impl Default for Cloud {
    fn default() -> Self {
        let mut items = BTreeMap::new();
        for account in ["alice", "bob"] {
            for (id, name, bytes) in [
                ("root", "Root", &b""[..]),
                ("alpha", "alpha.bin", ALPHA),
                ("beta", "beta.bin", BETA),
                ("gamma", "gamma.bin", GAMMA),
                ("broken", "broken.bin", GAMMA),
                ("document", "native-document", &b""[..]),
                ("target", "target.bin", PINNED),
                ("keep-link", "keep-link", &b""[..]),
            ] {
                let mut entry = Entry {
                    id: id.into(), name: name.into(),
                    mime_type: if id == "root" { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(),
                    parents: if id == "root" { vec![] } else { vec!["root".into()] },
                    modified_time: None, size: Some(bytes.len().to_string()),
                    version: Some("1".into()), content_revision: Some("content-1".into()),
                    access: None, shortcut: None,
                };
                if id == "document" { entry.mime_type = "application/vnd.google-apps.document".into(); }
                if id == "keep-link" {
                    entry.mime_type = "application/vnd.google-apps.shortcut".into();
                    entry.shortcut = Some(ShortcutDetails { target_id: "target".into(), target_mime_type: "application/octet-stream".into(), target_resource_key: None });
                }
                items.insert((account.into(), id.into()), Item {
                    file: RemoteFile { entry, revision: "etag-1".into(), can_edit: true, can_add_children: true },
                    bytes: bytes.to_vec(),
                });
            }
        }
        Self { items: Mutex::new(items), authorizations: AtomicUsize::new(0), downloads: Mutex::new(BTreeMap::new()), interrupted: AtomicBool::new(false), deletes: AtomicUsize::new(0), namespace_mutations: AtomicUsize::new(0), uploads: AtomicUsize::new(0), uploads_paused: AtomicBool::new(false), failures: Mutex::new(BTreeMap::new()), incremental: Mutex::new(BTreeMap::new()), observations: Mutex::new(BTreeMap::new()), download_gate: Mutex::new(None), refresh_gate: Mutex::new(None) }
    }
}
impl Cloud {
    fn id<'a>(&self, c: &'a Credentials) -> Result<&'a str, ProviderError> {
        if matches!(c.access_token.as_str(), "alice" | "bob") && c.refresh_token == c.access_token { Ok(&c.access_token) } else { Err(ProviderError::Unauthorized) }
    }
    fn item(&self, account: &str, id: &str) -> Item { self.items.lock().unwrap()[&(account.into(), id.into())].clone() }
    fn transfers(&self, account: &str, id: &str) -> usize { *self.downloads.lock().unwrap().get(&(account.into(), id.into())).unwrap_or(&0) }
    fn edit(&self, account: &str, id: &str, content: &[u8]) {
        let mut items = self.items.lock().unwrap();
        let item = items.get_mut(&(account.into(), id.into())).unwrap();
        item.bytes = content.to_vec();
        item.file.revision = "external-etag-2".into();
        item.file.entry.version = Some("2".into());
        item.file.entry.content_revision = Some("content-2".into());
        item.file.entry.size = Some(content.len().to_string());
    }
    fn add(&self, account: &str, id: &str, name: &str, parent: &str, bytes: Option<&[u8]>) {
        let mut item = self.item(account, if bytes.is_some() { "alpha" } else { "root" });
        item.file.entry.id = id.into();
        item.file.entry.name = name.into();
        item.file.entry.parents = vec![parent.into()];
        item.bytes = bytes.unwrap_or_default().to_vec();
        item.file.entry.size = bytes.map(|bytes| bytes.len().to_string());
        self.items.lock().unwrap().insert((account.into(), id.into()), item);
    }
    fn folder_tree(&self, account: &str) {
        self.add(account, "project", "project", "root", None);
        self.add(account, "nested", "nested", "project", None);
        let mut items = self.items.lock().unwrap();
        items.get_mut(&(account.into(), "alpha".into())).unwrap().file.entry.parents = vec!["project".into()];
        items.get_mut(&(account.into(), "beta".into())).unwrap().file.entry.parents = vec!["nested".into()];
    }
    fn assert_no_deletes(&self) {
        assert_eq!(self.deletes.load(Ordering::SeqCst), 0, "cache operations must never reach cloud deletion");
        assert_eq!(self.namespace_mutations.load(Ordering::SeqCst), 0, "cache operations must never mutate the cloud namespace");
    }
}
#[async_trait]
impl Drive for Cloud {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        let id = match self.authorizations.fetch_add(1, Ordering::SeqCst) { 0 => "alice", 1 => "bob", _ => return Err(ProviderError::InvalidResponse) };
        Ok((Identity { id: id.into(), name: id.into(), email: format!("{id}@example.test"), root_id: "root".into() }, Credentials { access_token: id.into(), refresh_token: id.into() }))
    }
    async fn refresh(&self, c: &Credentials) -> Result<Credentials, ProviderError> {
        self.id(c)?;
        let gate = self.refresh_gate.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
        Ok(c.clone())
    }
    async fn verify_scope(&self, c: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if self.inspect(c, folder).await?.entry.is_folder() { Ok(()) } else { Err(ProviderError::InvalidResponse) }
    }
    async fn list(&self, c: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        let id = self.id(c)?;
        if let Some(error) = self.failures.lock().unwrap().get(&(id.into(), folder.into())).cloned() { return Err(error); }
        Ok(Page { entries: self.items.lock().unwrap().iter().filter(|((account, _), item)| account == id && item.file.entry.parents.iter().any(|parent| parent == folder)).map(|(_, item)| item.file.entry.clone()).collect(), next_page: None, incomplete: false })
    }
    
    async fn start_changes(&self, c: &Credentials) -> Result<String, ProviderError> { self.id(c)?; Ok("baseline".into()) }
    async fn changes(&self, c: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        let id = self.id(c)?;
        if let Some(changes) = self.observations.lock().unwrap().get(id).cloned() {
            return Ok(ChangesPage { changes, next_page: None, new_start: Some("complete".into()) });
        }
        let incremental = self.incremental.lock().unwrap();
        let selected = incremental.get(id);
        Ok(ChangesPage { changes: self.items.lock().unwrap().iter().filter(|((account, entry), _)| account == id && entry != "root" && selected.is_none_or(|ids| ids.contains(entry))).map(|((_, id), item)| MetadataChange { id: id.clone(), removed: false, entry: Some(item.file.entry.clone()) }).collect(), next_page: None, new_start: Some("complete".into()) })
    }
    async fn inspect(&self, c: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        let account = self.id(c)?;
        self.items.lock().unwrap().get(&(account.into(), id.into())).map(|item| item.file.clone()).ok_or(ProviderError::NotFound)
    }
    async fn shortcut_target(&self, c: &Credentials, shortcut: &Entry) -> Result<Entry, ProviderError> {
        self.inspect(c, &shortcut.shortcut.as_ref().ok_or(ProviderError::InvalidResponse)?.target_id).await.map(|file| file.entry)
    }
    async fn name_metadata(&self, c: &Credentials, id: &str) -> Result<NameMetadata, ProviderError> {
        let file = self.inspect(c, id).await?;
        Ok(NameMetadata { entry: file.entry, revision: Some(file.revision), can_download: true, can_rename: true })
    }
    async fn download(&self, c: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        let account = self.id(c)?;
        *self.downloads.lock().unwrap().entry((account.into(), entry.id.clone())).or_default() += 1;
        if let Some(error) = self.failures.lock().unwrap().get(&(account.into(), entry.id.clone())).cloned() { return Err(error); }
        let bytes = self.item(account, &entry.id).bytes;
        let gate = self.download_gate.lock().unwrap().clone();
        if let Some((id, entered, release)) = gate {
            if entry.id == id {
                let split = bytes.len() / 2;
                tokio::fs::write(destination, &bytes[..split]).await.map_err(|_| ProviderError::Unavailable)?;
                entered.notify_one();
                release.notified().await;
                let mut file = tokio::fs::OpenOptions::new().append(true).open(destination).await.map_err(|_| ProviderError::Unavailable)?;
                tokio::io::AsyncWriteExt::write_all(&mut file, &bytes[split..]).await.map_err(|_| ProviderError::Unavailable)?;
                tokio::io::AsyncWriteExt::flush(&mut file).await.map_err(|_| ProviderError::Unavailable)?;
                return Ok(());
            }
        }
        if entry.id == "broken" && !self.interrupted.swap(true, Ordering::SeqCst) {
            tokio::fs::write(destination, b"partial, not complete").await.map_err(|_| ProviderError::Unavailable)?;
            return Err(ProviderError::Unavailable);
        }
        tokio::fs::write(destination, bytes).await.map_err(|_| ProviderError::Unavailable)
    }
    async fn upload(&self, c: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        if self.uploads_paused.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        let account = self.id(c)?;
        let content = tokio::fs::read(source).await.map_err(|_| ProviderError::Unavailable)?;
        let mut items = self.items.lock().unwrap();
        let item = items.get_mut(&(account.into(), request.entry.id.clone())).ok_or(ProviderError::NotFound)?;
        if request.expected_revision.as_deref() != Some(item.file.revision.as_str()) { return Err(ProviderError::Conflict); }
        self.uploads.fetch_add(1, Ordering::SeqCst);
        item.bytes = content;
        item.file.entry.size = Some(item.bytes.len().to_string());
        item.file.entry.version = Some("uploaded-2".into());
        item.file.entry.content_revision = Some("uploaded-content-2".into());
        item.file.revision = "uploaded-etag-2".into();
        Ok(item.file.clone())
    }
    async fn mutate_namespace(&self, _: &Credentials, _: &RemoteFile, desired: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        self.namespace_mutations.fetch_add(1, Ordering::SeqCst);
        if desired.is_none() { self.deletes.fetch_add(1, Ordering::SeqCst); }
        Err(ProviderError::Configuration("cache acceptance must not mutate remote namespace".into()))
    }
    async fn delete_conflict_file(&self, _: &Credentials, _: &DeletionRemote) -> Result<(), ProviderError> {
        self.deletes.fetch_add(1, Ordering::SeqCst);
        Err(ProviderError::Configuration("cache acceptance must not delete cloud files".into()))
    }
}

fn open(database: &Path, cloud: &Arc<Cloud>, vault: &Arc<Vault>, space: &Arc<Space>) -> Engine {
    Engine::open_with_disk_space(database, Dependencies { drive: cloud.clone(), credentials: vault.clone() }, space.clone()).unwrap()
}
fn account<'a>(snapshot: &'a Snapshot, id: &str) -> &'a Account { snapshot.accounts.iter().find(|account| account.identity.id == id).unwrap() }
async fn wait(engine: &Engine, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            if ready(&snapshot) { return snapshot; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("cache acceptance state did not settle")
}
async fn connect(engine: &Engine) {
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    support::settled(engine).await;
}
async fn mounted(engine: &Engine, id: &str) {
    wait(engine, |snapshot| {
        match &account(snapshot, id).mount {
            MountState::Failed(reason) => panic!("real FUSE cache mount failed: {reason}"),
            MountState::Mounted => true,
            _ => false,
        }
    }).await;
}
async fn activate(engine: &Engine, id: &str, path: &Path, budget: u64) {
    engine.command(Command::Activate { account_id: id.into(), mount_path: path.into(), cache_bytes: budget, accept_deletion: true }).await.unwrap();
    mounted(engine, id).await;
    engine.command(Command::Browse { account_id: id.into(), folder_id: "root".into(), more: false }).await.unwrap();
    support::settled(engine).await;
}
async fn offline(engine: &Engine, id: &str, value: bool) {
    engine.command(Command::SetOffline { account_id: id.into(), offline: value }).await.unwrap();
}
async fn read(path: PathBuf) -> std::io::Result<Vec<u8>> { tokio::task::spawn_blocking(move || std::fs::read(path)).await.unwrap() }
async fn save(path: PathBuf, content: &'static [u8]) {
    tokio::task::spawn_blocking(move || {
        let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(path).unwrap();
        file.write_all(content).unwrap();
        file.sync_all().unwrap();
    }).await.unwrap();
}
fn fuse_enabled() -> bool {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() {
        assert_ne!(std::env::var("SYNCJETTY_REQUIRE_FUSE").as_deref(), Ok("1"), "required real FUSE acceptance cannot be skipped");
        eprintln!("SKIPPED real FUSE cache acceptance explicitly; not mount evidence");
        false
    } else { true }
}
fn assert_no_local_deletes(snapshot: &Snapshot) {
    for account in &snapshot.accounts {
        assert!(account.pending_deletions.is_empty(), "cache eviction is not a local deletion");
        assert!(account.namespace_changes.is_empty(), "cache eviction must not queue namespace mutations");
    }
}

#[tokio::test]
async fn independent_default_budgets_validate_and_persist_without_mounting() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let cloud = Arc::new(Cloud::default());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&database, &cloud, &vault, &space);
    connect(&engine).await;
    connect(&engine).await;
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    for id in ["alice", "bob"] {
        assert_eq!(account(&snapshot, id).cache_bytes, 10 * 1024 * 1024 * 1024);
        assert_eq!(account(&snapshot, id).cache_usage.evictable_bytes, 0);
        assert_eq!(account(&snapshot, id).cache_usage.protected_bytes, 0);
    }
    let snapshot = engine.command(Command::SetCacheBudget { account_id: "alice".into(), cache_bytes: 4096 }).await.unwrap();
    assert_eq!(account(&snapshot, "alice").cache_bytes, 4096);
    assert_eq!(account(&snapshot, "bob").cache_bytes, 10 * 1024 * 1024 * 1024);
    for invalid in [0, i64::MAX as u64 + 1, u64::MAX] {
        assert!(engine.command(Command::SetCacheBudget { account_id: "alice".into(), cache_bytes: invalid }).await.is_err());
    }
    engine.command(Command::SetCacheBudget { account_id: "bob".into(), cache_bytes: 8192 }).await.unwrap();
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = open(&database, &cloud, &vault, &space);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(account(&snapshot, "alice").cache_bytes, 4096);
    assert_eq!(account(&snapshot, "bob").cache_bytes, 8192);
    assert_no_local_deletes(&snapshot);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_mount_lru_is_account_local_and_eviction_retains_cloud_identity() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::default());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault, &space);
    let alice = temp.path().join("alice");
    let bob = temp.path().join("bob");
    let budget = (ALPHA.len() + BETA.len()) as u64;
    connect(&engine).await;
    connect(&engine).await;
    activate(&engine, "alice", &alice, budget).await;
    activate(&engine, "bob", &bob, budget).await;
    let original = cloud.item("alice", "beta").file;
    for mount in [&alice, &bob] {
        assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), ALPHA);
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert_eq!(read(mount.join("beta.bin")).await.unwrap(), BETA);
    }
    // close(2) can return before FUSE releases its engine-side descriptor.
    // Wait for public usage rather than assuming those blocks are reclaimable.
    wait(&engine, |snapshot| ["alice", "bob"].iter().all(|id| account(snapshot, id).cache_usage.reclaimable_bytes == budget)).await;
    // Touch alpha after beta, then admit a third file. Only beta is LRU.
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(read(alice.join("alpha.bin")).await.unwrap(), ALPHA);
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(read(alice.join("gamma.bin")).await.unwrap(), GAMMA);
    let snapshot = wait(&engine, |snapshot| account(snapshot, "alice").cache_usage.reclaimable_bytes == (ALPHA.len() + GAMMA.len()) as u64).await;
    assert_eq!(account(&snapshot, "alice").cache_usage.evictable_bytes, (ALPHA.len() + GAMMA.len()) as u64);
    assert_eq!(account(&snapshot, "alice").cache_usage.protected_bytes, 0);
    assert_eq!(account(&snapshot, "alice").cache_usage.reclaimable_bytes, (ALPHA.len() + GAMMA.len()) as u64);
    assert_eq!(account(&snapshot, "bob").cache_usage.evictable_bytes, budget);
    offline(&engine, "alice", true).await;
    offline(&engine, "bob", true).await;
    assert!(read(alice.join("beta.bin")).await.is_err(), "LRU file must no longer be locally available");
    assert_eq!(read(alice.join("alpha.bin")).await.unwrap(), ALPHA);
    assert_eq!(read(alice.join("gamma.bin")).await.unwrap(), GAMMA);
    assert_eq!(read(bob.join("beta.bin")).await.unwrap(), BETA);
    assert_eq!(read(bob.join("alpha.bin")).await.unwrap(), ALPHA);
    assert_eq!(cloud.transfers("alice", "beta"), 1);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    let entry = account(&snapshot, "alice").listings.iter().flat_map(|listing| &listing.entries).find(|entry| entry.id == "beta").unwrap();
    assert_eq!(entry, &original.entry, "eviction must retain listed identity and version");
    offline(&engine, "alice", false).await;
    assert_eq!(read(alice.join("beta.bin")).await.unwrap(), BETA);
    assert_eq!(cloud.transfers("alice", "beta"), 2, "online reopen must really redownload");
    wait(&engine, |snapshot| {
        let usage = &account(snapshot, "alice").cache_usage;
        usage.evictable_bytes == usage.reclaimable_bytes
    }).await;
    let snapshot = engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
    assert_eq!(account(&snapshot, "alice").cache_usage.evictable_bytes, 0);
    assert_eq!(account(&snapshot, "bob").cache_usage.evictable_bytes, budget);
    offline(&engine, "alice", true).await;
    for name in ["alpha.bin", "beta.bin", "gamma.bin"] { assert!(read(alice.join(name)).await.is_err()); }
    assert_eq!(read(bob.join("beta.bin")).await.unwrap(), BETA);
    assert_eq!(cloud.item("alice", "beta").file, original);
    assert_eq!(cloud.item("alice", "beta").bytes, BETA);
    offline(&engine, "alice", false).await;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    support::settled(&engine).await;
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert_no_local_deletes(&snapshot);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cleanup_and_budget_shrink_preserve_dirty_conflicts_and_pinned_target_after_restart() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let cloud = Arc::new(Cloud::default());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&database, &cloud, &vault, &space);
    connect(&engine).await;
    activate(&engine, "alice", &mount, DEFAULT_CACHE_BYTES).await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), ALPHA);
    assert_eq!(read(mount.join("beta.bin")).await.unwrap(), BETA);
    engine.command(Command::PinShortcut { account_id: "alice".into(), entry_id: "keep-link".into(), pinned: true }).await.unwrap();
    wait(&engine, |snapshot| account(snapshot, "alice").downloads.iter().any(|download| download.entry_id == "target" && matches!(download.state, ContentState::Cached { .. }))).await;
    offline(&engine, "alice", true).await;
    save(mount.join("alpha.bin"), SAVED).await;
    wait(&engine, |snapshot| account(snapshot, "alice").uploads.iter().any(|upload| upload.entry_id == "alpha" && upload.state != UploadState::Uploaded)).await;
    let snapshot = engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
    assert_eq!(account(&snapshot, "alice").cache_usage.evictable_bytes, 0);
    assert!(account(&snapshot, "alice").cache_usage.protected_bytes >= (SAVED.len() + PINNED.len()) as u64);
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), SAVED);
    assert_eq!(read(mount.join("keep-link")).await.unwrap(), PINNED);
    assert!(read(mount.join("beta.bin")).await.is_err());
    engine.command(Command::SetCacheBudget { account_id: "alice".into(), cache_bytes: 1 }).await.unwrap();
    assert_eq!(cloud.item("alice", "alpha").bytes, ALPHA, "offline pending bytes must not have uploaded");
    cloud.edit("alice", "alpha", b"external cloud edit");
    offline(&engine, "alice", false).await;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    wait(&engine, |snapshot| account(snapshot, "alice").conflicts.iter().any(|conflict| conflict.entry_id == "alpha")).await;
    offline(&engine, "alice", true).await;
    let snapshot = engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
    assert!(account(&snapshot, "alice").conflicts.iter().any(|conflict| conflict.entry_id == "alpha"));
    assert_no_local_deletes(&snapshot);
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = open(&database, &cloud, &vault, &space);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    let restored = account(&snapshot, "alice");
    assert_eq!(restored.cache_bytes, 1);
    assert!(restored.work_offline);
    assert!(restored.pinned_shortcuts.iter().any(|id| id == "keep-link"));
    assert!(restored.conflicts.iter().any(|conflict| conflict.entry_id == "alpha"));
    assert!(restored.uploads.iter().any(|upload| upload.entry_id == "alpha" && upload.state != UploadState::Uploaded));
    assert!(restored.cache_usage.protected_bytes >= (SAVED.len() + PINNED.len()) as u64);
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), SAVED);
    assert_eq!(read(mount.join("keep-link")).await.unwrap(), PINNED);
    assert!(read(mount.join("beta.bin")).await.is_err());
    assert_eq!(cloud.item("alice", "alpha").bytes, b"external cloud edit", "cleanup must not resolve conflict by overwriting cloud bytes");
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_downloads_retry_and_low_space_preserves_acknowledged_pending_bytes() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let cloud = Arc::new(Cloud::default());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&database, &cloud, &vault, &space);
    connect(&engine).await;
    activate(&engine, "alice", &mount, DEFAULT_CACHE_BYTES).await;
    assert!(read(mount.join("broken.bin")).await.is_err());
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot, "alice").downloads.iter().any(|download| download.entry_id == "broken" && matches!(download.state, ContentState::Failed(_))));
    assert_eq!(account(&snapshot, "alice").cache_usage.evictable_bytes, 0, "a partial download is not usable cached content");
    assert_eq!(read(mount.join("broken.bin")).await.unwrap(), GAMMA);
    assert_eq!(cloud.transfers("alice", "broken"), 2);
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), ALPHA);
    offline(&engine, "alice", true).await;
    save(mount.join("alpha.bin"), SAVED).await;
    engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
    space.0.store(0, Ordering::SeqCst);
    let error = tokio::task::spawn_blocking({ let path = mount.join("alpha.bin"); move || -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
        file.seek(SeekFrom::End(0))?;
        file.write_all(b"cannot fit")
    }}).await.unwrap().unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::ENOSPC), "low-space write must visibly fail instead of acknowledging bytes");
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), SAVED);
    cloud.uploads_paused.store(true, Ordering::SeqCst);
    offline(&engine, "alice", false).await;
    support::settled(&engine).await;
    let error = read(mount.join("gamma.bin")).await.unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::ENOSPC));
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot, "alice").downloads.iter().any(|download| download.entry_id == "gamma" && matches!(&download.state, ContentState::Failed(reason) if reason.contains("Low disk space") && reason.contains("protected data and acknowledged saves retained") && reason.contains("retry"))), "low-space download needs an actionable, account-local public error");
    offline(&engine, "alice", true).await;
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = open(&database, &cloud, &vault, &space);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot, "alice").uploads.iter().any(|upload| upload.entry_id == "alpha" && upload.state != UploadState::Uploaded));
    assert_no_local_deletes(&snapshot);
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), SAVED);
    assert!(read(mount.join("gamma.bin")).await.is_err());
    assert_eq!(cloud.item("alice", "alpha").bytes, ALPHA);
    space.0.store(u64::MAX, Ordering::SeqCst);
    offline(&engine, "alice", false).await;
    support::settled(&engine).await;
    assert_eq!(read(mount.join("gamma.bin")).await.unwrap(), GAMMA);
    offline(&engine, "alice", true).await;
    assert_eq!(read(mount.join("gamma.bin")).await.unwrap(), GAMMA);
    cloud.uploads_paused.store(false, Ordering::SeqCst);
    offline(&engine, "alice", false).await;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    wait(&engine, |snapshot| account(snapshot, "alice").uploads.iter().any(|upload| upload.entry_id == "alpha" && upload.state == UploadState::Uploaded)).await;
    assert_eq!(cloud.item("alice", "alpha").bytes, SAVED, "the acknowledged source must remain uploadable after space recovers");
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn evicting_old_revision_keeps_current_revision_available_offline() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::default());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault, &space);
    let mount = temp.path().join("drive");
    connect(&engine).await;
    activate(&engine, "alice", &mount, DEFAULT_CACHE_BYTES).await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), ALPHA);
    cloud.edit("alice", "alpha", SAVED);
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
    support::settled(&engine).await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), SAVED);
    engine.command(Command::SetCacheBudget { account_id: "alice".into(), cache_bytes: SAVED.len() as u64 }).await.unwrap();
    offline(&engine, "alice", true).await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), SAVED);
    assert_eq!(cloud.transfers("alice", "alpha"), 2);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restart_reclaims_unreferenced_snapshots_but_retains_acknowledged_save() {
    if !fuse_enabled() { return; }
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let cloud = Arc::new(Cloud::default());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&database, &cloud, &vault, &space);
    let mount = temp.path().join("drive");
    connect(&engine).await;
    activate(&engine, "alice", &mount, DEFAULT_CACHE_BYTES).await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), ALPHA);
    offline(&engine, "alice", true).await;
    save(mount.join("alpha.bin"), SAVED).await;
    assert!(engine.shutdown().await);
    drop(engine);
    // Reconstruct the durable on-disk boundary after state publication but
    // before immutable upload snapshot unlink, without a timing-dependent kill.
    let orphan = database.with_extension("cache").join(format!("pending-{:x}", Sha256::digest(serde_json::to_vec(&("alice", "alpha-upload-0")).unwrap())));
    std::fs::write(&orphan, ALPHA).unwrap();
    let engine = open(&database, &cloud, &vault, &space);
    assert!(!orphan.exists(), "unreferenced completed snapshots must not leak disk blocks");
    let snapshot = engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
    assert!(account(&snapshot, "alice").cache_usage.protected_bytes >= SAVED.len() as u64);
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), SAVED);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writable_open_racing_cleanup_keeps_handle_usable_and_save_durable() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::default());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault, &space);
    let mount = temp.path().join("drive");
    connect(&engine).await;
    activate(&engine, "alice", &mount, DEFAULT_CACHE_BYTES).await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), ALPHA);
    let opening = tokio::task::spawn_blocking({ let path = mount.join("alpha.bin"); move || std::fs::OpenOptions::new().write(true).open(path).unwrap() });
    engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
    let mut file = opening.await.unwrap();
    offline(&engine, "alice", true).await;
    engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
    tokio::task::spawn_blocking(move || {
        file.set_len(0).unwrap();
        file.write_all(SAVED).unwrap();
        file.sync_all().unwrap();
    }).await.unwrap();
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), SAVED);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn inspection_and_cache_downloads_share_disk_reservations_in_both_orders() {
    if !fuse_enabled() { return; }
    for inspection_first in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let cloud = Arc::new(Cloud::default());
        let vault = Arc::new(Vault::default());
        let space = Arc::new(Space::default());
        let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault, &space);
        connect(&engine).await;
        connect(&engine).await;
        activate(&engine, "alice", &temp.path().join("alice"), DEFAULT_CACHE_BYTES).await;
        let mount = temp.path().join("bob");
        activate(&engine, "bob", &mount, DEFAULT_CACHE_BYTES).await;
        space.0.store(1024 * 1024 + ALPHA.len().max(BETA.len()) as u64, Ordering::SeqCst);
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        *cloud.download_gate.lock().unwrap() = Some((if inspection_first { "alpha" } else { "beta" }.into(), entered.clone(), release.clone()));
        let copy = temp.path().join("inspection");
        let reviewed = engine.command(Command::Snapshot).await.unwrap().accounts.iter().find(|account| account.identity.id == "alice").unwrap().listings.iter().flat_map(|listing| &listing.entries).find(|entry| entry.id == "alpha").unwrap().clone();
        let inspection = Command::InspectName { account_id: "alice".into(), entry_id: "alpha".into(), reviewed, destination: copy.clone() };
        if inspection_first {
            let first = tokio::spawn({ let engine = engine.clone(); async move { engine.command(inspection).await } });
            tokio::time::timeout(Duration::from_secs(3), entered.notified()).await.unwrap();
            assert_eq!(read(mount.join("beta.bin")).await.unwrap_err().raw_os_error(), Some(libc::ENOSPC));
            release.notify_one();
            first.await.unwrap().unwrap();
            assert_eq!(std::fs::read(copy).unwrap(), ALPHA);
        } else {
            let first = tokio::spawn(read(mount.join("beta.bin")));
            tokio::time::timeout(Duration::from_secs(3), entered.notified()).await.unwrap();
            assert!(engine.command(inspection).await.is_err());
            assert!(!copy.exists());
            release.notify_one();
            assert_eq!(first.await.unwrap().unwrap(), BETA);
        }
        cloud.assert_no_deletes();
        assert!(engine.shutdown().await);
    }
}

fn pin_state<'a>(snapshot: &'a Snapshot, account_id: &str, entry_id: &str) -> Option<&'a PinState> {
    account(snapshot, account_id).pins.iter().find(|pin| pin.entry_id == entry_id).map(|pin| &pin.state)
}

async fn pin(engine: &Engine, account_id: &str, entry_id: &str, pinned: bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(2), engine.command(Command::PinFile {
        account_id: account_id.into(), entry_id: entry_id.into(), pinned,
    })).await.expect("pin controls must return without waiting for cloud contents").unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_pin_queues_offline_survives_restart_and_reports_real_byte_progress() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let cloud = Arc::new(Cloud::default());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&database, &cloud, &vault, &space);
    connect(&engine).await;
    activate(&engine, "alice", &mount, DEFAULT_CACHE_BYTES).await;
    offline(&engine, "alice", true).await;
    let snapshot = pin(&engine, "alice", "alpha", true).await;
    assert!(matches!(pin_state(&snapshot, "alice", "alpha"), Some(PinState::Queued)));
    assert_eq!(cloud.transfers("alice", "alpha"), 0);
    assert!(read(mount.join("alpha.bin")).await.is_err());
    assert!(engine.shutdown().await);
    drop(engine);

    let engine = open(&database, &cloud, &vault, &space);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(matches!(pin_state(&snapshot, "alice", "alpha"), Some(PinState::Queued)));
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *cloud.download_gate.lock().unwrap() = Some(("alpha".into(), entered.clone(), release.clone()));
    offline(&engine, "alice", false).await;
    tokio::time::timeout(Duration::from_secs(3), entered.notified()).await.unwrap();
    let snapshot = wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "alpha"), Some(PinState::Downloading { bytes, total }) if *bytes == (ALPHA.len() / 2) as u64 && *total == ALPHA.len() as u64)).await;
    assert!(!matches!(pin_state(&snapshot, "alice", "alpha"), Some(PinState::Available { .. })), "a partial provider write must not advertise offline availability");
    release.notify_one();
    wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "alpha"), Some(PinState::Available { bytes }) if *bytes == ALPHA.len() as u64)).await;
    offline(&engine, "alice", true).await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), ALPHA);
    assert_eq!(cloud.transfers("alice", "alpha"), 1);
    assert!(engine.shutdown().await);
    drop(engine);

    let engine = open(&database, &cloud, &vault, &space);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(matches!(pin_state(&snapshot, "alice", "alpha"), Some(PinState::Available { bytes }) if *bytes == ALPHA.len() as u64));
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), ALPHA);
    assert_eq!(cloud.transfers("alice", "alpha"), 1, "restart must use the persisted complete bytes offline");
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_pins_are_account_local_and_unpin_preserves_pending_offline_saves() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let alice = temp.path().join("alice");
    let bob = temp.path().join("bob");
    let cloud = Arc::new(Cloud::default());
    cloud.edit("bob", "alpha", BETA);
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&database, &cloud, &vault, &space);
    connect(&engine).await;
    connect(&engine).await;
    for (id, mount) in [("alice", &alice), ("bob", &bob)] {
        activate(&engine, id, mount, DEFAULT_CACHE_BYTES).await;
        pin(&engine, id, "alpha", true).await;
    }
    wait(&engine, |snapshot| ["alice", "bob"].iter().all(|id| matches!(pin_state(snapshot, id, "alpha"), Some(PinState::Available { .. })))).await;
    assert_eq!(read(alice.join("beta.bin")).await.unwrap(), BETA);
    wait(&engine, |snapshot| account(snapshot, "alice").cache_usage.reclaimable_bytes >= BETA.len() as u64).await;
    engine.command(Command::SetCacheBudget { account_id: "alice".into(), cache_bytes: 1 }).await.unwrap();
    offline(&engine, "alice", true).await;
    offline(&engine, "bob", true).await;
    assert_eq!(read(alice.join("alpha.bin")).await.unwrap(), ALPHA);
    assert!(read(alice.join("beta.bin")).await.is_err(), "budget pressure may evict ordinary cache but not pinned bytes");
    assert_eq!(read(bob.join("alpha.bin")).await.unwrap(), BETA, "same entry IDs must not share account contents");
    pin(&engine, "bob", "alpha", false).await;
    wait(&engine, |snapshot| account(snapshot, "bob").cache_usage.reclaimable_bytes == BETA.len() as u64).await;
    let snapshot = engine.command(Command::CleanCache { account_id: "bob".into() }).await.unwrap();
    assert!(pin_state(&snapshot, "bob", "alpha").is_none());
    assert!(matches!(pin_state(&snapshot, "alice", "alpha"), Some(PinState::Available { .. })));
    assert!(read(bob.join("alpha.bin")).await.is_err(), "a clean unpinned file must be reclaimable");
    assert_eq!(cloud.item("bob", "alpha").bytes, BETA);
    save(alice.join("alpha.bin"), SAVED).await;
    wait(&engine, |snapshot| account(snapshot, "alice").uploads.iter().any(|upload| upload.entry_id == "alpha" && upload.state != UploadState::Uploaded)).await;
    pin(&engine, "alice", "alpha", false).await;
    let snapshot = engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
    assert!(pin_state(&snapshot, "alice", "alpha").is_none());
    assert!(account(&snapshot, "alice").uploads.iter().any(|upload| upload.entry_id == "alpha" && upload.state != UploadState::Uploaded));
    assert_no_local_deletes(&snapshot);
    assert_eq!(read(alice.join("alpha.bin")).await.unwrap(), SAVED);
    assert_eq!(cloud.item("alice", "alpha").bytes, ALPHA);
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0, "pinning, unpinning and cleanup are not remote writes");
    assert!(engine.shutdown().await);
    drop(engine);

    let engine = open(&database, &cloud, &vault, &space);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(pin_state(&snapshot, "alice", "alpha").is_none());
    assert!(pin_state(&snapshot, "bob", "alpha").is_none());
    assert!(account(&snapshot, "alice").uploads.iter().any(|upload| upload.entry_id == "alpha" && upload.state != UploadState::Uploaded));
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    mounted(&engine, "bob").await;
    assert_eq!(read(alice.join("alpha.bin")).await.unwrap(), SAVED);
    assert!(read(bob.join("alpha.bin")).await.is_err());
    assert_eq!(cloud.item("alice", "alpha").bytes, ALPHA);
    engine.command(Command::SetCacheBudget { account_id: "alice".into(), cache_bytes: DEFAULT_CACHE_BYTES }).await.unwrap();
    offline(&engine, "alice", false).await;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    wait(&engine, |snapshot| account(snapshot, "alice").uploads.iter().any(|upload| upload.entry_id == "alpha" && upload.state == UploadState::Uploaded)).await;
    assert_eq!(cloud.item("alice", "alpha").bytes, SAVED, "unpin must retain an uploadable acknowledged save across restart");
    assert_eq!(cloud.item("bob", "alpha").bytes, BETA);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_pin_failures_never_publish_partial_bytes_and_repin_retries() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let mount = temp.path().join("drive");
    let cloud = Arc::new(Cloud::default());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault, &space);
    connect(&engine).await;
    activate(&engine, "alice", &mount, DEFAULT_CACHE_BYTES).await;
    for (id, name, expected, failure) in [
        ("broken", "broken.bin", GAMMA, None),
        ("gamma", "gamma.bin", GAMMA, Some(ProviderError::Unavailable)),
        ("beta", "beta.bin", BETA, Some(ProviderError::PermissionDenied("download is forbidden".into()))),
        ("alpha", "alpha.bin", ALPHA, None),
    ] {
        // Online transitions can still be replaying discovery. Establish the
        // current scope before injecting a download-only failure.
        engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
        support::settled(&engine).await;
        if let Some(error) = failure { cloud.failures.lock().unwrap().insert(("alice".into(), id.into()), error); }
        if id == "alpha" { space.0.store(0, Ordering::SeqCst); }
        pin(&engine, "alice", id, true).await;
        let snapshot = wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", id), Some(PinState::Error(reason)) if !reason.is_empty())).await;
        if id == "beta" {
            assert!(matches!(pin_state(&snapshot, "alice", id), Some(PinState::Error(reason)) if reason.to_lowercase().contains("permission")), "permission failures need an actionable explanation: {:?}", pin_state(&snapshot, "alice", id));
        }
        offline(&engine, "alice", true).await;
        assert!(read(mount.join(name)).await.is_err(), "failed pin must not expose partial or empty offline contents: {id}");
        assert_no_local_deletes(&snapshot);
        cloud.failures.lock().unwrap().remove(&("alice".into(), id.into()));
        space.0.store(u64::MAX, Ordering::SeqCst);
        // Retrying an existing pin must work without toggling it off first.
        pin(&engine, "alice", id, true).await;
        offline(&engine, "alice", false).await;
        wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", id), Some(PinState::Available { bytes }) if *bytes == expected.len() as u64)).await;
        offline(&engine, "alice", true).await;
        assert_eq!(read(mount.join(name)).await.unwrap(), expected);
        offline(&engine, "alice", false).await;
    }
    assert_eq!(cloud.transfers("alice", "broken"), 2, "interrupted download must retry from real cloud bytes");
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_pin_rejects_native_documents_but_accepts_empty_folders() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::default());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault, &space);
    connect(&engine).await;
    activate(&engine, "alice", &temp.path().join("drive"), DEFAULT_CACHE_BYTES).await;
    let error = engine.command(Command::PinFile { account_id: "alice".into(), entry_id: "document".into(), pinned: true }).await.unwrap_err();
    assert!(!error.to_string().is_empty(), "unsupported pins need an explanation");
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(pin_state(&snapshot, "alice", "document").is_none());
    assert_eq!(cloud.transfers("alice", "document"), 0);
    cloud.add("alice", "empty", "empty", "root", None);
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    wait(&engine, |snapshot| account(snapshot, "alice").listings.iter().any(|listing| listing.entries.iter().any(|entry| entry.id == "empty"))).await;
    pin(&engine, "alice", "empty", true).await;
    let snapshot = wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "empty"), Some(PinState::Available { bytes: 0 }))).await;
    let progress = account(&snapshot, "alice").pins.iter().find(|pin| pin.entry_id == "empty").unwrap().progress.as_ref().unwrap();
    assert!(progress.discovery_complete);
    assert!(progress.entries.is_empty());
    assert!(progress.exceptions.is_empty());
    assert_no_local_deletes(&snapshot);
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_pin_interruption_child() {
    let Some(directory) = std::env::var_os("SYNCJETTY_PIN_CRASH_CHILD") else { return; };
    let directory = PathBuf::from(directory);
    let cloud = Arc::new(Cloud::default());
    let space = Arc::new(Space::default());
    let engine = open_persistent(&directory.join("state.sqlite"), &cloud, &space);
    connect(&engine).await;
    activate(&engine, "alice", &directory.join("drive"), DEFAULT_CACHE_BYTES).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *cloud.download_gate.lock().unwrap() = Some(("alpha".into(), entered.clone(), release));
    pin(&engine, "alice", "alpha", true).await;
    tokio::time::timeout(Duration::from_secs(3), entered.notified()).await.unwrap();
    wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "alpha"), Some(PinState::Downloading { bytes, total }) if *bytes == (ALPHA.len() / 2) as u64 && *total == ALPHA.len() as u64)).await;
    std::fs::write(directory.join("pin-partial-ready"), b"ready").unwrap();
    std::future::pending::<()>().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_pin_process_death_never_publishes_partial_offline_bytes_and_retries_after_restart() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "ordinary_pin_interruption_child", "--nocapture"])
        .env("SYNCJETTY_PIN_CRASH_CHILD", temp.path()).spawn().unwrap();
    let ready = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if temp.path().join("pin-partial-ready").exists() { return; }
            if let Some(status) = child.try_wait().unwrap() { panic!("pin child exited before partial download: {status}"); }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    let mount = temp.path().join("drive");
    if ready.is_ok() {
        assert!(std::process::Command::new("fusermount3").arg("-u").arg(&mount).status().unwrap().success());
    }
    ready.expect("pin child did not publish partial byte progress");

    let cloud = Arc::new(Cloud::default());
    let space = Arc::new(Space::default());
    let engine = open_persistent(&temp.path().join("state.sqlite"), &cloud, &space);
    offline(&engine, "alice", true).await;
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(pin_state(&snapshot, "alice", "alpha").is_some(), "the pin request must survive process death");
    assert!(!matches!(pin_state(&snapshot, "alice", "alpha"), Some(PinState::Available { .. })), "a killed partial transfer must not become available on restart");
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    let error = tokio::time::timeout(Duration::from_secs(1), read(mount.join("alpha.bin"))).await.expect("partial offline contents must fail promptly").unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::ENETDOWN));
    assert_eq!(cloud.transfers("alice", "alpha"), 0);
    pin(&engine, "alice", "alpha", true).await;
    offline(&engine, "alice", false).await;
    wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "alpha"), Some(PinState::Available { bytes }) if *bytes == ALPHA.len() as u64)).await;
    offline(&engine, "alice", true).await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), ALPHA);
    assert_eq!(cloud.transfers("alice", "alpha"), 1);
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_pin_allows_read_only_files_without_mutating_remote_contents() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::default());
    cloud.items.lock().unwrap().get_mut(&("alice".into(), "alpha".into())).unwrap().file.can_edit = false;
    let original = cloud.item("alice", "alpha");
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault, &space);
    let mount = temp.path().join("drive");
    connect(&engine).await;
    activate(&engine, "alice", &mount, DEFAULT_CACHE_BYTES).await;
    pin(&engine, "alice", "alpha", true).await;
    wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "alpha"), Some(PinState::Available { bytes }) if *bytes == ALPHA.len() as u64)).await;
    offline(&engine, "alice", true).await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), ALPHA);
    let error = tokio::task::spawn_blocking({ let path = mount.join("alpha.bin"); move || std::fs::OpenOptions::new().write(true).open(path).unwrap_err() }).await.unwrap();
    assert!(matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)), "offline pinning must not grant write permission: {error}");
    let snapshot = pin(&engine, "alice", "alpha", false).await;
    assert!(account(&snapshot, "alice").uploads.is_empty());
    assert_no_local_deletes(&snapshot);
    assert_eq!(cloud.item("alice", "alpha").file, original.file);
    assert_eq!(cloud.item("alice", "alpha").bytes, ALPHA);
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_pin_rejects_stale_transfer_after_discovering_changed_cloud_contents() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let mount = temp.path().join("drive");
    let cloud = Arc::new(Cloud::default());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault, &space);
    connect(&engine).await;
    activate(&engine, "alice", &mount, DEFAULT_CACHE_BYTES).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *cloud.download_gate.lock().unwrap() = Some(("alpha".into(), entered.clone(), release.clone()));
    pin(&engine, "alice", "alpha", true).await;
    tokio::time::timeout(Duration::from_secs(3), entered.notified()).await.unwrap();
    wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "alpha"), Some(PinState::Downloading { bytes, .. }) if *bytes == (ALPHA.len() / 2) as u64)).await;

    cloud.edit("alice", "alpha", SAVED);
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
    wait(&engine, |snapshot| account(snapshot, "alice").listings.iter().flat_map(|listing| &listing.entries).any(|entry| entry.id == "alpha" && entry.version.as_deref() == Some("2"))).await;
    // Keep retries offline until the old provider transfer has finished. The
    // destination still contains the original revision captured before the gate.
    offline(&engine, "alice", true).await;
    *cloud.download_gate.lock().unwrap() = None;
    release.notify_one();
    let snapshot = wait(&engine, |snapshot| account(snapshot, "alice").downloads.iter().any(|download| download.entry_id == "alpha" && download.version.as_deref() == Some("1") && download.state != ContentState::Downloading)).await;
    assert!(!matches!(pin_state(&snapshot, "alice", "alpha"), Some(PinState::Available { .. })), "completed stale bytes must never advertise current offline availability");
    assert!(read(mount.join("alpha.bin")).await.is_err(), "offline open must reject the old revision rather than expose stale bytes");
    assert_eq!(cloud.transfers("alice", "alpha"), 1);

    pin(&engine, "alice", "alpha", true).await;
    offline(&engine, "alice", false).await;
    wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "alpha"), Some(PinState::Available { bytes }) if *bytes == SAVED.len() as u64)).await;
    offline(&engine, "alice", true).await;
    assert_eq!(read(mount.join("alpha.bin")).await.unwrap(), SAVED);
    assert_eq!(cloud.transfers("alice", "alpha"), 2, "retry must download the newly discovered revision");
    assert_eq!(cloud.item("alice", "alpha").bytes, SAVED);
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert_no_local_deletes(&snapshot);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ordinary_unpin_during_download_reclaims_completed_contents_under_budget_pressure() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let mount = temp.path().join("drive");
    let cloud = Arc::new(Cloud::default());
    let original = cloud.item("alice", "alpha");
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault, &space);
    connect(&engine).await;
    activate(&engine, "alice", &mount, 1).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *cloud.download_gate.lock().unwrap() = Some(("alpha".into(), entered.clone(), release.clone()));
    pin(&engine, "alice", "alpha", true).await;
    tokio::time::timeout(Duration::from_secs(3), entered.notified()).await.unwrap();
    wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "alpha"), Some(PinState::Downloading { bytes, .. }) if *bytes == (ALPHA.len() / 2) as u64)).await;
    let snapshot = pin(&engine, "alice", "alpha", false).await;
    assert!(pin_state(&snapshot, "alice", "alpha").is_none());
    offline(&engine, "alice", true).await;
    release.notify_one();
    let snapshot = wait(&engine, |snapshot| {
        let account = account(snapshot, "alice");
        account.downloads.iter().any(|download| download.entry_id == "alpha" && download.state != ContentState::Downloading)
            && account.cache_usage.reclaimable_bytes <= 1
            && account.cache_usage.evictable_bytes <= 1
    }).await;
    assert!(pin_state(&snapshot, "alice", "alpha").is_none());
    assert!(read(mount.join("alpha.bin")).await.is_err(), "unpinning during a transfer must not leave completed bytes above the cache budget");
    assert_eq!(cloud.transfers("alice", "alpha"), 1);
    assert_eq!(cloud.item("alice", "alpha").bytes, ALPHA);
    assert_eq!(cloud.item("alice", "alpha").file, original.file);
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    assert_no_local_deletes(&snapshot);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}


fn folder_progress<'a>(snapshot: &'a Snapshot, id: &str) -> &'a PinProgress {
    account(snapshot, "alice").pins.iter().find(|pin| pin.entry_id == id).unwrap().progress.as_ref().expect("recursive pins expose progress and exceptions")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recursive_folder_intent_survives_offline_restart_and_discovers_future_nested_descendants() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let cloud = Arc::new(Cloud::default());
    cloud.folder_tree("alice");
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&database, &cloud, &vault, &space);
    connect(&engine).await;
    activate(&engine, "alice", &mount, DEFAULT_CACHE_BYTES).await;
    offline(&engine, "alice", true).await;
    let snapshot = pin(&engine, "alice", "project", true).await;
    assert!(matches!(pin_state(&snapshot, "alice", "project"), Some(PinState::Queued)));
    assert_eq!(cloud.transfers("alice", "alpha"), 0);
    assert_eq!(cloud.transfers("alice", "beta"), 0);
    assert!(read(mount.join("project/alpha.bin")).await.is_err());
    assert!(engine.shutdown().await);
    drop(engine);

    let engine = open(&database, &cloud, &vault, &space);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&snapshot, "alice").work_offline);
    assert!(matches!(pin_state(&snapshot, "alice", "project"), Some(PinState::Queued)));
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *cloud.download_gate.lock().unwrap() = Some(("alpha".into(), entered.clone(), release.clone()));
    offline(&engine, "alice", false).await;
    tokio::time::timeout(Duration::from_secs(3), entered.notified()).await.unwrap();
    wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "project"), Some(PinState::Downloading { bytes, .. }) if *bytes >= (ALPHA.len() / 2) as u64)).await;
    release.notify_one();
    let snapshot = wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "project"), Some(PinState::Available { bytes }) if *bytes == (ALPHA.len() + BETA.len()) as u64)).await;
    let progress = folder_progress(&snapshot, "project");
    assert!(progress.discovery_complete && progress.exceptions.is_empty());
    let ids: std::collections::BTreeSet<_> = progress.entries.iter().map(|entry| entry.entry_id.as_str()).collect();
    assert_eq!(ids, ["alpha", "beta"].into_iter().collect());
    assert_eq!(progress.entries.len(), ids.len(), "ordinary leaves must not be counted twice");
    *cloud.download_gate.lock().unwrap() = None;

    cloud.add("alice", "future-direct", "future-direct.bin", "project", Some(GAMMA));
    cloud.add("alice", "future", "future", "project", None);
    cloud.add("alice", "future-nested", "deeper", "future", None);
    cloud.add("alice", "future-leaf", "future.bin", "future-nested", Some(PINNED));
    // The change feed announces only the new direct child and folder. Its nested
    // descendants must be discovered by walking the newly encountered folder.
    cloud.incremental.lock().unwrap().insert("alice".into(), vec!["future-direct".into(), "future".into()]);
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let total = (ALPHA.len() + BETA.len() + GAMMA.len() + PINNED.len()) as u64;
    let snapshot = wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "project"), Some(PinState::Available { bytes }) if *bytes == total)).await;
    let progress = folder_progress(&snapshot, "project");
    let ids: std::collections::BTreeSet<_> = progress.entries.iter().map(|entry| entry.entry_id.as_str()).collect();
    assert_eq!(ids, ["alpha", "beta", "future-direct", "future-leaf"].into_iter().collect());
    assert_eq!(progress.entries.len(), ids.len());
    assert!(progress.discovery_complete && progress.exceptions.is_empty());
    offline(&engine, "alice", true).await;
    engine.command(Command::SetCacheBudget { account_id: "alice".into(), cache_bytes: 1 }).await.unwrap();
    let snapshot = engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
    assert!(account(&snapshot, "alice").cache_usage.protected_bytes >= total);
    assert_eq!(read(mount.join("project/alpha.bin")).await.unwrap(), ALPHA);
    assert_eq!(read(mount.join("project/nested/beta.bin")).await.unwrap(), BETA);
    assert_eq!(read(mount.join("project/future-direct.bin")).await.unwrap(), GAMMA);
    assert_eq!(read(mount.join("project/future/deeper/future.bin")).await.unwrap(), PINNED);
    assert!(engine.shutdown().await);
    drop(engine);

    let engine = open(&database, &cloud, &vault, &space);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(matches!(pin_state(&snapshot, "alice", "project"), Some(PinState::Available { bytes }) if *bytes == total));
    assert_eq!(folder_progress(&snapshot, "project").entries.len(), 4);
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    assert_eq!(read(mount.join("project/alpha.bin")).await.unwrap(), ALPHA);
    assert_eq!(read(mount.join("project/nested/beta.bin")).await.unwrap(), BETA);
    assert_eq!(read(mount.join("project/future-direct.bin")).await.unwrap(), GAMMA);
    assert_eq!(read(mount.join("project/future/deeper/future.bin")).await.unwrap(), PINNED);
    for id in ["alpha", "beta", "future-direct", "future-leaf"] { assert_eq!(cloud.transfers("alice", id), 1, "offline restart must reuse complete pinned contents for {id}"); }
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recursive_pin_recovers_interrupted_and_incomplete_discovery_without_a_mount() {
    for interrupted in [Discovery::Loading, Discovery::Failed("Temporary directory failure".into()), Discovery::Partial] {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("state.sqlite");
        let cloud = Arc::new(Cloud::default());
        cloud.folder_tree("alice");
        let vault = Arc::new(Vault::default());
        let space = Arc::new(Space::default());
        let engine = open(&database, &cloud, &vault, &space);
        connect(&engine).await;
        let mut snapshot = engine.command(Command::Snapshot).await.unwrap();
        assert!(engine.shutdown().await);
        drop(engine);
        let seeded = &mut snapshot.accounts[0];
        seeded.activated = true;
        seeded.mount_path = temp.path().join("unused-mount");
        std::fs::create_dir(&seeded.mount_path).unwrap();
        let metadata = std::fs::metadata(&seeded.mount_path).unwrap();
        use std::os::unix::fs::MetadataExt;
        seeded.mount_identity = Some((metadata.dev(), metadata.ino()));
        let listing = |folder: &str, entries, verified, incomplete| Listing {
            folder_id: folder.into(), entries, state: interrupted.clone(), next_page: None,
            last_success: None, incomplete, change_cursor: None, retry_cursor: None,
            replay_pending: false, namespace_verified: verified, duplicate_names: Default::default(),
            verified_names: Default::default(), represented_collisions: Default::default(),
        };
        seeded.listings = vec![
            listing("root", vec![cloud.item("alice", "project").file.entry], false, false),
            listing("project", vec![cloud.item("alice", "alpha").file.entry, cloud.item("alice", "nested").file.entry], true, true),
        ];
        seeded.discovery_holds.insert("project".into(), "Incomplete inventory; retry discovery".into());
        seeded.pins.push(FilePin { entry_id: "project".into(), state: PinState::Queued, progress: None });
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection.execute("UPDATE state SET snapshot=?1 WHERE id=1", [serde_json::to_string(&snapshot).unwrap()]).unwrap();
        drop(connection);

        let engine = open(&database, &cloud, &vault, &space);
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        assert!(!matches!(pin_state(&snapshot, "alice", "project"), Some(PinState::Available { .. })), "retained metadata is not proof of offline availability");
        assert_eq!(cloud.transfers("alice", "alpha"), 0);
        // Metadata can become stale after discovery but before the first open.
        cloud.edit("alice", "alpha", b"new config");
        pin(&engine, "alice", "project", true).await;
        let snapshot = wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "project"), Some(PinState::Available { bytes }) if *bytes == (b"new config".len() + BETA.len()) as u64)).await;
        let progress = folder_progress(&snapshot, "project");
        assert!(progress.discovery_complete && progress.exceptions.is_empty(), "recovery left exceptions: {:?}", progress.exceptions);
        assert_eq!(progress.entries.iter().map(|entry| entry.entry_id.as_str()).collect::<std::collections::BTreeSet<_>>(), ["alpha", "beta"].into_iter().collect());
        assert!(account(&snapshot, "alice").discovery_holds.is_empty());
        assert_eq!(cloud.transfers("alice", "alpha"), 1);
        assert_eq!(cloud.transfers("alice", "beta"), 1);
        cloud.assert_no_deletes();
        assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_recursive_pin_retries_recovered_leaf_scope_on_an_idle_change_feed() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let cloud = Arc::new(Cloud::default());
    cloud.folder_tree("alice");
    cloud.add("alice", "duplicate-a", "collision.bin", "project", Some(GAMMA));
    cloud.add("alice", "duplicate-b", "collision.bin", "project", Some(PINNED));
    // Access recovery need not produce a Drive metadata change.
    cloud.incremental.lock().unwrap().insert("alice".into(), Vec::new());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&database, &cloud, &vault, &space);
    connect(&engine).await;
    let mut snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(engine.shutdown().await);
    drop(engine);

    // An upgrade reopens retained intent and previously verified metadata, not
    // a new pin request. Only fixture setup writes the retained database.
    let seeded = &mut snapshot.accounts[0];
    seeded.activated = true;
    seeded.work_offline = true;
    seeded.mount_path = temp.path().join("unused-mount");
    std::fs::create_dir(&seeded.mount_path).unwrap();
    let metadata = std::fs::metadata(&seeded.mount_path).unwrap();
    use std::os::unix::fs::MetadataExt;
    seeded.mount_identity = Some((metadata.dev(), metadata.ino()));
    let listing = |folder: &str, ids: &[&str]| Listing {
        folder_id: folder.into(), entries: ids.iter().map(|id| cloud.item("alice", id).file.entry).collect(),
        state: Discovery::Complete, next_page: None, last_success: None, incomplete: false,
        change_cursor: Some("complete".into()), retry_cursor: None, replay_pending: false,
        namespace_verified: true, duplicate_names: Default::default(), verified_names: Default::default(),
        represented_collisions: Default::default(),
    };
    seeded.listings = vec![
        listing("root", &["project"]),
        listing("project", &["alpha", "nested", "duplicate-a", "duplicate-b"]),
        listing("nested", &["beta"]),
    ];
    seeded.discovery_holds.insert("alpha".into(), "Incomplete My Drive scope check: ancestry unavailable; local data retained".into());
    seeded.pins.push(FilePin { entry_id: "project".into(), state: PinState::Queued, progress: None });
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection.execute("UPDATE state SET snapshot=?1 WHERE id=1", [serde_json::to_string(&snapshot).unwrap()]).unwrap();
    drop(connection);

    let engine = open(&database, &cloud, &vault, &space);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(!matches!(pin_state(&snapshot, "alice", "project"), Some(PinState::Available { .. })));
    assert!(folder_progress(&snapshot, "project").exceptions.iter().any(|exception| exception.entry_id == "alpha"));
    offline(&engine, "alice", false).await;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let recovered = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            let progress = folder_progress(&snapshot, "project");
            if ["alpha", "beta"].iter().all(|id| progress.entries.iter().any(|entry| entry.entry_id == *id && matches!(entry.state, PinState::Available { .. }))) {
                break snapshot;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(engine.shutdown().await);
    let recovered = recovered.unwrap_or_else(|_| panic!("Retained recursive pin did not recover without repinning; current exceptions: {:?}; current discovery holds: {:?}", folder_progress(&snapshot, "project").exceptions, account(&snapshot, "alice").discovery_holds));
    let progress = folder_progress(&recovered, "project");
    assert!(progress.discovery_complete);
    assert!(account(&recovered, "alice").discovery_holds.is_empty());
    for (id, bytes) in [("alpha", ALPHA.len()), ("beta", BETA.len())] {
        assert!(progress.entries.iter().any(|entry| entry.entry_id == id && entry.state == PinState::Available { bytes: bytes as u64 }));
    }
    assert_eq!(progress.exceptions.iter().map(|exception| (exception.entry_id.as_str(), exception.reason.as_str())).collect::<std::collections::BTreeSet<_>>(), [
        ("duplicate-a", "Name held: duplicate sibling name; explicit remote rename required"),
        ("duplicate-b", "Name held: duplicate sibling name; explicit remote rename required"),
    ].into_iter().collect());
    assert!(matches!(pin_state(&recovered, "alice", "project"), Some(PinState::Error(_))), "Genuine duplicate-name exceptions must still prevent full offline availability");
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    assert_no_local_deletes(&recovered);
    cloud.assert_no_deletes();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retained_recursive_pin_never_counts_last_known_bytes_after_access_scope_or_deletion_changes() {
    use sha2::{Digest, Sha256};
    for change in ["inaccessible", "outside", "deleted"] {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("state.sqlite");
        let cloud = Arc::new(Cloud::default());
        cloud.folder_tree("alice");
        cloud.uploads_paused.store(true, Ordering::SeqCst);
        let vault = Arc::new(Vault::default());
        let space = Arc::new(Space::default());
        let engine = open(&database, &cloud, &vault, &space);
        connect(&engine).await;
        let mut snapshot = engine.command(Command::Snapshot).await.unwrap();
        assert!(engine.shutdown().await);
        drop(engine);

        // Retained activation avoids requiring FUSE; discovery, downloads,
        // refresh, cleanup and export below all use public engine commands.
        let seeded = &mut snapshot.accounts[0];
        seeded.activated = true;
        seeded.work_offline = true;
        seeded.mount_path = temp.path().join("unused-mount");
        std::fs::create_dir(&seeded.mount_path).unwrap();
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(&seeded.mount_path).unwrap();
        seeded.mount_identity = Some((metadata.dev(), metadata.ino()));
        let listing = |folder: &str, ids: &[&str]| Listing {
            folder_id: folder.into(), entries: ids.iter().map(|id| cloud.item("alice", id).file.entry).collect(),
            state: Discovery::Complete, next_page: None, last_success: None, incomplete: false,
            change_cursor: Some("complete".into()), retry_cursor: None, replay_pending: false,
            namespace_verified: true, duplicate_names: Default::default(), verified_names: Default::default(),
            represented_collisions: Default::default(),
        };
        seeded.listings = vec![listing("root", &["project", "gamma"]), listing("project", &["alpha", "nested"]), listing("nested", &["beta"])];
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection.execute("UPDATE state SET snapshot=?1 WHERE id=1", [serde_json::to_string(&snapshot).unwrap()]).unwrap();
        drop(connection);

        let engine = open(&database, &cloud, &vault, &space);
        pin(&engine, "alice", "project", true).await;
        offline(&engine, "alice", false).await;
        wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "project"), Some(PinState::Available { bytes }) if *bytes == (ALPHA.len() + BETA.len()) as u64)).await;
        offline(&engine, "alice", true).await;
        let mut snapshot = engine.command(Command::Snapshot).await.unwrap();
        assert!(engine.shutdown().await);
        drop(engine);
        assert_eq!(cloud.transfers("alice", "alpha"), 1);
        assert_eq!(cloud.transfers("alice", "beta"), 1);
        let cached = ["alpha", "beta"].map(|id| {
            let entry = cloud.item("alice", id).file.entry;
            database.with_extension("cache").join(format!("{:x}", Sha256::digest(serde_json::to_vec(&("alice", id, entry.content_revision.as_ref().or(entry.version.as_ref()))).unwrap())))
        });
        assert_eq!(std::fs::read(&cached[0]).unwrap(), ALPHA);
        assert_eq!(std::fs::read(&cached[1]).unwrap(), BETA);

        // Reconstruct an acknowledged save retained across an upgrade. Scope
        // loss overlaps that save; confirmed deletion only removes clean leaves.
        let local_id = if change == "outside" { "alpha" } else { "gamma" };
        let baseline = cloud.item("alice", local_id).file;
        let mut local = baseline.entry.clone();
        local.size = Some(SAVED.len().to_string());
        let seeded = &mut snapshot.accounts[0];
        for entry in seeded.listings.iter_mut().flat_map(|listing| &mut listing.entries).filter(|entry| entry.id == local_id) {
            *entry = local.clone();
        }
        seeded.uploads.push(PendingUpload {
            entry_id: local_id.into(), remote_id: Some(local_id.into()), parent_id: local.parents[0].clone(),
            generation: 1, state: UploadState::Pending, baseline: Some(baseline), entry: local,
            committed_generation: 0, attempt_generation: None, write_denied: false,
        });
        let working = database.with_extension("cache").join(format!("pending-{:x}", Sha256::digest(serde_json::to_vec(&("alice", local_id)).unwrap())));
        std::fs::write(&working, SAVED).unwrap();
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection.execute("UPDATE state SET snapshot=?1 WHERE id=1", [serde_json::to_string(&snapshot).unwrap()]).unwrap();
        drop(connection);

        let engine = open(&database, &cloud, &vault, &space);
        let before = engine.command(Command::Snapshot).await.unwrap();
        let verified = folder_progress(&before, "project").entries.iter().map(|entry| match entry.state { PinState::Available { bytes } => bytes, _ => 0 }).sum::<u64>();
        assert_eq!(verified, ((if change == "outside" { SAVED.len() } else { ALPHA.len() }) + BETA.len()) as u64);
        let mut project = cloud.item("alice", "project").file.entry;
        let observed = match change {
            "outside" => {
                project.parents.clear();
                cloud.items.lock().unwrap().get_mut(&("alice".into(), "project".into())).unwrap().file.entry = project.clone();
                MetadataChange { id: "project".into(), removed: false, entry: Some(project) }
            }
            "deleted" => {
                for id in ["project", "nested", "alpha", "beta"] { cloud.items.lock().unwrap().remove(&("alice".into(), id.into())); }
                MetadataChange { id: "project".into(), removed: true, entry: Some(project) }
            }
            _ => {
                cloud.items.lock().unwrap().remove(&("alice".into(), "project".into()));
                MetadataChange { id: "project".into(), removed: true, entry: None }
            }
        };
        cloud.observations.lock().unwrap().insert("alice".into(), vec![observed]);
        offline(&engine, "alice", false).await;
        wait(&engine, |snapshot| !account(snapshot, "alice").checking && matches!(pin_state(snapshot, "alice", "project"), Some(PinState::Error(_)))).await;
        offline(&engine, "alice", true).await;
        let snapshot = engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
        let progress = folder_progress(&snapshot, "project");
        assert!(!progress.discovery_complete, "{change} cannot prove complete current discovery");
        assert!(progress.exceptions.iter().any(|exception| exception.entry_id == "project"));
        assert_eq!(progress.entries.iter().map(|entry| match entry.state { PinState::Available { bytes } => bytes, _ => 0 }).sum::<u64>(), 0, "{change}: last-known bytes must not masquerade as currently verified bytes");
        if change != "inaccessible" {
            assert_eq!(progress.entries.iter().map(|entry| entry.entry_id.as_str()).collect::<std::collections::BTreeSet<_>>(), ["alpha", "beta"].into_iter().collect(), "retained identities protect bytes without claiming availability");
        }
        assert_no_local_deletes(&snapshot);
        assert_eq!(std::fs::read(&working).unwrap(), SAVED);
        assert!(account(&snapshot, "alice").uploads.iter().any(|upload| upload.entry_id == local_id && upload.state != UploadState::Uploaded));
        if change == "deleted" {
            assert!(cached.iter().all(|path| !path.exists()), "confirmed clean deletion removes its cache, so old progress cannot count it");
        } else {
            assert_eq!(std::fs::read(&cached[0]).unwrap(), ALPHA, "loss of access/scope never authorizes deleting retained bytes");
            assert_eq!(std::fs::read(&cached[1]).unwrap(), BETA);
        }
        assert!(engine.shutdown().await);
        drop(engine);

        let engine = open(&database, &cloud, &vault, &space);
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        assert!(matches!(pin_state(&snapshot, "alice", "project"), Some(PinState::Error(_))));
        assert!(folder_progress(&snapshot, "project").entries.iter().all(|entry| !matches!(entry.state, PinState::Available { .. })));
        if change != "deleted" {
            assert_eq!(std::fs::read(&cached[0]).unwrap(), ALPHA);
            assert_eq!(std::fs::read(&cached[1]).unwrap(), BETA);
        }
        let reviewed = engine.command(Command::ReviewDisconnect { account_id: "alice".into() }).await.unwrap();
        let review = reviewed.disconnect_reviews.iter().find(|review| review.identity.id == "alice").unwrap();
        let destination = temp.path().join("recovery-copy");
        engine.command(Command::ExportDisconnect { account_id: "alice".into(), review: review.revision.clone(), destination: destination.clone() }).await.unwrap();
        let manifest: DisconnectManifest = serde_json::from_slice(&std::fs::read(destination.join("manifest.json")).unwrap()).unwrap();
        let local = manifest.contents.iter().find(|copy| copy.entry.id == local_id && copy.role == "local pending contents").unwrap();
        assert_eq!(std::fs::read(destination.join(&local.file)).unwrap(), SAVED);
        assert_eq!(std::fs::read(&working).unwrap(), SAVED);
        assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
        cloud.assert_no_deletes();
        assert!(engine.shutdown().await);
    }
}

#[tokio::test]
async fn recursive_pin_progress_keeps_snapshots_responsive_with_many_held_descendants() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let cloud = Arc::new(Cloud::default());
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&database, &cloud, &vault, &space);
    connect(&engine).await;
    let mut snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(engine.shutdown().await);
    drop(engine);
    let seeded = &mut snapshot.accounts[0];
    seeded.activated = true;
    seeded.work_offline = true;
    seeded.mount_path = temp.path().join("unused-mount");
    std::fs::create_dir(&seeded.mount_path).unwrap();
    let metadata = std::fs::metadata(&seeded.mount_path).unwrap();
    use std::os::unix::fs::MetadataExt;
    seeded.mount_identity = Some((metadata.dev(), metadata.ino()));
    let empty = |id: &str| Listing {
        folder_id: id.into(), entries: Vec::new(), state: Discovery::Complete, next_page: None,
        last_success: None, incomplete: false, change_cursor: None, retry_cursor: None,
        replay_pending: false, namespace_verified: true, duplicate_names: Default::default(),
        verified_names: Default::default(), represented_collisions: Default::default(),
    };
    seeded.listings.clear();
    let mut root = empty("project");
    for folder in 0..96 {
        let id = format!("folder-{folder}");
        let mut entry = cloud.item("alice", "root").file.entry;
        entry.id = id.clone();
        entry.name = id.clone();
        entry.parents = vec!["project".into()];
        root.entries.push(entry);
        let mut listing = empty(&id);
        for leaf in 0..4 {
            let mut entry = cloud.item("alice", "alpha").file.entry;
            entry.id = format!("{id}-leaf-{leaf}");
            entry.name = entry.id.clone();
            entry.parents = vec![id.clone()];
            listing.entries.push(entry);
        }
        if folder % 8 == 0 { seeded.discovery_holds.insert(listing.entries[0].id.clone(), "Access uncertain".into()); }
        seeded.listings.push(listing);
    }
    seeded.listings.push(root);
    let mut parent = empty("root");
    let mut project = cloud.item("alice", "root").file.entry;
    project.id = "project".into();
    project.name = "project".into();
    project.parents = vec!["root".into()];
    parent.entries.push(project);
    seeded.listings.push(parent);
    seeded.pins.push(FilePin { entry_id: "project".into(), state: PinState::Queued, progress: None });
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection.execute("UPDATE state SET snapshot=?1 WHERE id=1", [serde_json::to_string(&snapshot).unwrap()]).unwrap();
    drop(connection);
    let engine = open(&database, &cloud, &vault, &space);
    let started = std::time::Instant::now();
    for _ in 0..4 {
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        let progress = folder_progress(&snapshot, "project");
        assert_eq!(progress.entries.len(), 384);
        assert_eq!(progress.exceptions.len(), 12);
        assert!(!progress.discovery_complete);
        assert!(matches!(pin_state(&snapshot, "alice", "project"), Some(PinState::Error(_))));
    }
    let elapsed = started.elapsed();
    eprintln!("Four pin snapshots (96 folders, 384 leaves, 12 holds): {elapsed:?}");
    assert!(elapsed < Duration::from_secs(2), "pin progress starved snapshot access: {elapsed:?}");
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_folder_file_and_shortcut_pins_release_only_their_own_retention_requirement() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let mount = temp.path().join("drive");
    let cloud = Arc::new(Cloud::default());
    cloud.folder_tree("alice");
    {
        let mut items = cloud.items.lock().unwrap();
        let details = items.get_mut(&("alice".into(), "keep-link".into())).unwrap().file.entry.shortcut.as_mut().unwrap();
        details.target_id = "project".into();
        details.target_mime_type = "application/vnd.google-apps.folder".into();
    }
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault, &space);
    connect(&engine).await;
    activate(&engine, "alice", &mount, 1).await;
    pin(&engine, "alice", "project", true).await;
    wait(&engine, |snapshot| account(snapshot, "alice").listings.iter().any(|listing| listing.folder_id == "project" && listing.entries.iter().any(|entry| entry.id == "alpha"))).await;
    pin(&engine, "alice", "alpha", true).await;
    wait(&engine, |snapshot| ["project", "alpha"].iter().all(|id| matches!(pin_state(snapshot, "alice", id), Some(PinState::Available { .. })))).await;
    // Overlapping pins already prove availability before the shortcut worker's
    // refresh finishes. Pause that in-flight worker before its next provider phase.
    let pin_refresh_entered = Arc::new(tokio::sync::Notify::new());
    let pin_refresh_release = Arc::new(tokio::sync::Notify::new());
    *cloud.refresh_gate.lock().unwrap() = Some((pin_refresh_entered.clone(), pin_refresh_release.clone()));
    tokio::time::timeout(Duration::from_secs(2), engine.command(Command::PinShortcut { account_id: "alice".into(), entry_id: "keep-link".into(), pinned: true })).await.expect("shortcut pin controls must not wait for downloads").unwrap();
    tokio::time::timeout(Duration::from_secs(3), pin_refresh_entered.notified()).await.unwrap();
    wait(&engine, |snapshot| ["project", "alpha", "keep-link"].iter().all(|id| matches!(pin_state(snapshot, "alice", id), Some(PinState::Available { .. })))).await;
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    pin_refresh_release.notify_one();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    *cloud.refresh_gate.lock().unwrap() = Some((entered.clone(), release.clone()));
    let resolving = {
        let engine = engine.clone();
        tokio::spawn(async move { engine.command(Command::ResolveShortcut { account_id: "alice".into(), entry_id: "keep-link".into() }).await })
    };
    tokio::time::timeout(Duration::from_secs(3), entered.notified()).await.unwrap();
    offline(&engine, "alice", true).await;
    release.notify_one();
    assert!(tokio::time::timeout(Duration::from_secs(3), resolving).await.unwrap().unwrap().is_err(), "the offline switch must stop the next provider phase");
    pin(&engine, "alice", "project", false).await;
    let snapshot = engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
    assert!(pin_state(&snapshot, "alice", "project").is_none());
    assert!(matches!(pin_state(&snapshot, "alice", "alpha"), Some(PinState::Available { .. })));
    assert!(matches!(pin_state(&snapshot, "alice", "keep-link"), Some(PinState::Available { .. })), "shortcut pin lost availability: {:?}; errors: {:?}", pin_state(&snapshot, "alice", "keep-link"), account(&snapshot, "alice").shortcut_errors);
    assert!(!account(&snapshot, "alice").shortcut_errors.contains_key("keep-link"), "an offline policy refusal must not invalidate a previously resolved shortcut");
    assert_eq!(read(mount.join("project/alpha.bin")).await.unwrap(), ALPHA);
    assert_eq!(read(mount.join("project/nested/beta.bin")).await.unwrap(), BETA);
    assert_eq!(read(mount.join("keep-link/nested/beta.bin")).await.unwrap(), BETA);
    engine.command(Command::PinShortcut { account_id: "alice".into(), entry_id: "keep-link".into(), pinned: false }).await.unwrap();
    let snapshot = engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
    assert!(!account(&snapshot, "alice").pinned_shortcuts.iter().any(|id| id == "keep-link"));
    assert!(pin_state(&snapshot, "alice", "keep-link").is_none());
    assert_eq!(read(mount.join("project/alpha.bin")).await.unwrap(), ALPHA);
    assert!(read(mount.join("project/nested/beta.bin")).await.is_err(), "only the remaining explicit file pin should retain bytes");
    pin(&engine, "alice", "alpha", false).await;
    let snapshot = engine.command(Command::CleanCache { account_id: "alice".into() }).await.unwrap();
    assert!(read(mount.join("project/alpha.bin")).await.is_err());
    assert!(account(&snapshot, "alice").uploads.is_empty());
    assert_no_local_deletes(&snapshot);
    assert_eq!(cloud.item("alice", "alpha").bytes, ALPHA);
    assert_eq!(cloud.item("alice", "beta").bytes, BETA);
    assert!(cloud.item("alice", "project").file.entry.is_folder());
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recursive_pin_low_disk_keeps_complete_siblings_but_never_claims_full_offline_availability() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let cloud = Arc::new(Cloud::default());
    cloud.folder_tree("alice");
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&database, &cloud, &vault, &space);
    connect(&engine).await;
    activate(&engine, "alice", &mount, DEFAULT_CACHE_BYTES).await;
    assert_eq!(read(mount.join("project/alpha.bin")).await.unwrap(), ALPHA);
    space.0.store(0, Ordering::SeqCst);
    pin(&engine, "alice", "project", true).await;
    let snapshot = wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "project"), Some(PinState::Error(reason)) if !reason.is_empty())).await;
    let progress = folder_progress(&snapshot, "project");
    assert!(progress.entries.iter().any(|entry| entry.entry_id == "alpha" && matches!(entry.state, PinState::Available { .. })));
    assert!(progress.entries.iter().any(|entry| entry.entry_id == "beta" && matches!(&entry.state, PinState::Error(reason) if !reason.is_empty())));
    assert_eq!(cloud.transfers("alice", "beta"), 0, "insufficient space must block starting a transfer");
    offline(&engine, "alice", true).await;
    assert_eq!(read(mount.join("project/alpha.bin")).await.unwrap(), ALPHA);
    assert!(read(mount.join("project/nested/beta.bin")).await.is_err());
    assert!(engine.shutdown().await);
    drop(engine);

    let engine = open(&database, &cloud, &vault, &space);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(!matches!(pin_state(&snapshot, "alice", "project"), Some(PinState::Available { .. })));
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    assert_eq!(read(mount.join("project/alpha.bin")).await.unwrap(), ALPHA);
    assert!(read(mount.join("project/nested/beta.bin")).await.is_err());
    space.0.store(u64::MAX, Ordering::SeqCst);
    pin(&engine, "alice", "project", true).await;
    offline(&engine, "alice", false).await;
    wait(&engine, |snapshot| matches!(pin_state(snapshot, "alice", "project"), Some(PinState::Available { bytes }) if *bytes == (ALPHA.len() + BETA.len()) as u64)).await;
    offline(&engine, "alice", true).await;
    assert_eq!(read(mount.join("project/alpha.bin")).await.unwrap(), ALPHA);
    assert_eq!(read(mount.join("project/nested/beta.bin")).await.unwrap(), BETA);
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recursive_pin_reports_each_unsupported_entry_without_stopping_supported_siblings() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let cloud = Arc::new(Cloud::default());
    cloud.folder_tree("alice");
    cloud.add("alice", "invalid", "bad/name.bin", "project", Some(GAMMA));
    cloud.add("alice", "duplicate-a", "same.bin", "project", Some(GAMMA));
    cloud.add("alice", "duplicate-b", "same.bin", "project", Some(PINNED));
    cloud.add("alice", "blocked", "blocked", "project", None);
    cloud.add("alice", "blocked-child", "unreachable.bin", "blocked", Some(GAMMA));
    cloud.items.lock().unwrap().get_mut(&("alice".into(), "document".into())).unwrap().file.entry.parents = vec!["project".into()];
    cloud.failures.lock().unwrap().insert(("alice".into(), "blocked".into()), ProviderError::PermissionDenied("Folder access was revoked".into()));
    let vault = Arc::new(Vault::default());
    let space = Arc::new(Space::default());
    let engine = open(&database, &cloud, &vault, &space);
    connect(&engine).await;
    activate(&engine, "alice", &mount, DEFAULT_CACHE_BYTES).await;
    pin(&engine, "alice", "project", true).await;
    let snapshot = wait(&engine, |snapshot| {
        matches!(pin_state(snapshot, "alice", "project"), Some(PinState::Error(_)))
            && folder_progress(snapshot, "project").entries.iter().filter(|entry| matches!(entry.state, PinState::Available { .. })).count() == 2
    }).await;
    let progress = folder_progress(&snapshot, "project");
    for id in ["invalid", "duplicate-a", "duplicate-b", "document", "blocked"] {
        assert!(progress.exceptions.iter().any(|exception| exception.entry_id == id && !exception.reason.is_empty()), "missing actionable exception for {id}");
    }
    for id in ["invalid", "duplicate-a", "duplicate-b", "document", "blocked-child"] { assert_eq!(cloud.transfers("alice", id), 0, "unsupported entries must not be downloaded: {id}"); }
    offline(&engine, "alice", true).await;
    assert_eq!(read(mount.join("project/alpha.bin")).await.unwrap(), ALPHA);
    assert_eq!(read(mount.join("project/nested/beta.bin")).await.unwrap(), BETA);
    assert!(engine.shutdown().await);
    drop(engine);

    let engine = open(&database, &cloud, &vault, &space);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(matches!(pin_state(&snapshot, "alice", "project"), Some(PinState::Error(_))));
    for id in ["invalid", "duplicate-a", "duplicate-b", "document", "blocked"] {
        assert!(folder_progress(&snapshot, "project").exceptions.iter().any(|exception| exception.entry_id == id && !exception.reason.is_empty()));
    }
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    assert_eq!(read(mount.join("project/alpha.bin")).await.unwrap(), ALPHA);
    assert_eq!(read(mount.join("project/nested/beta.bin")).await.unwrap(), BETA);
    assert_eq!(cloud.item("alice", "alpha").bytes, ALPHA);
    assert_eq!(cloud.item("alice", "beta").bytes, BETA);
    assert_eq!(cloud.uploads.load(Ordering::SeqCst), 0);
    cloud.assert_no_deletes();
    assert!(engine.shutdown().await);
}
