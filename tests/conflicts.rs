mod support;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}},
    time::Duration,
};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

const ORIGINAL: &[u8] = b"original cloud bytes\0\xff\n";
const LOCAL: &[u8] = b"acknowledged local edit\0\xfe\n";
const DRIVE: &[u8] = b"independent Drive edit\0\xfd\n";
const NEWER: &[u8] = b"newer edit, never discard\0\xfc\n";
const SAFE: &[u8] = b"unrelated saved work\0\xfb\n";
const DOWNLOAD: usize = 1;
const BEFORE_UPDATE: usize = 2;
const CREATED: usize = 3;
const UPDATED: usize = 4;
const FOLDER_REFRESH: usize = 6;
const ROOT_REFRESH: usize = 7;
const UPLOAD_DOWNLOAD: usize = 8;

struct Vault;
impl CredentialStore for Vault {
    fn remove(&self, _: &str) -> anyhow::Result<()> { anyhow::bail!("Stateless conflict fixture does not support account removal") }
    fn load(&self, id: &str) -> anyhow::Result<Credentials> { Ok(credentials(id)) }
    fn save(&self, _: &str, _: &Credentials) -> anyhow::Result<()> { Ok(()) }
}
fn credentials(id: &str) -> Credentials {
    Credentials { access_token: id.into(), refresh_token: format!("{id}-refresh") }
}

#[derive(Clone, Serialize, Deserialize)]
struct Item { metadata: RemoteFile, bytes: Vec<u8> }
#[derive(Clone, Serialize, Deserialize)]
struct Trashed { metadata: RemoteFile, bytes: Vec<u8> }
#[derive(Clone, Serialize, Deserialize)]
struct Event { id: String, removed: bool }
#[derive(Serialize, Deserialize)]
struct RemoteState {
    accounts: BTreeMap<String, BTreeMap<String, Item>>,
    events: BTreeMap<String, Vec<Event>>,
    reserved: HashSet<String>,
    serial: u64,
    #[serde(default)]
    trash: BTreeMap<String, BTreeMap<String, Trashed>>,
}

// This is the external provider boundary. Its optional durable JSON file is the
// simulated cloud, not engine storage, and survives killing the FUSE server.
struct Cloud {
    state: Mutex<RemoteState>,
    storage: Option<PathBuf>,
    authorizations: AtomicUsize,
    fail_upload: AtomicBool,
    fail_upload_id: Mutex<Option<String>>,
    ambiguous_upload: AtomicBool,
    mature_upload: AtomicBool,
    mature_during_download: AtomicBool,
    hide_files: AtomicBool,
    denied: AtomicBool,
    gate: AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    crash_marker: Option<PathBuf>,
}
const DELETED: usize = 5;
fn entry(id: &str, name: &str, folder: bool) -> Entry {
    Entry { shortcut: None, id: id.into(), name: name.into(),
    mime_type: if folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(),
    parents: if folder { vec![] } else { vec!["root".into()] },
    modified_time: None,
    size: (!folder).then(|| ORIGINAL.len().to_string()),
    version: Some("initial".into()),
    content_revision: (!folder).then(|| "initial-content".into()),
    access: None, }
}
impl Cloud {
    fn new(storage: Option<PathBuf>, crash_marker: Option<PathBuf>) -> Arc<Self> {
        let state = if let Some(path) = storage.as_ref().filter(|p| p.exists()) {
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
        } else {
            let mut accounts = BTreeMap::new();
            for account in ["alice", "bob"] {
                let mut items = BTreeMap::new();
                for (id, name, folder) in [("root", "Root", true), ("existing", "existing.bin", false), ("safe", "safe.bin", false)] {
                    items.insert(id.into(), Item {
                        metadata: RemoteFile { entry: entry(id, name, folder), revision: "etag-initial".into(), can_edit: true, can_add_children: true },
                        bytes: if folder { vec![] } else { ORIGINAL.to_vec() },
                    });
                }
                accounts.insert(account.into(), items);
            }
            RemoteState { accounts, events: BTreeMap::from([("alice".into(), vec![]), ("bob".into(), vec![])]), reserved: HashSet::new(), serial: 0, trash: BTreeMap::new() }
        };
        let cloud = Arc::new(Self {
            state: Mutex::new(state), storage, authorizations: AtomicUsize::new(0),
            fail_upload: AtomicBool::new(false), ambiguous_upload: AtomicBool::new(false),
            mature_upload: AtomicBool::new(false),
            mature_during_download: AtomicBool::new(false),
            fail_upload_id: Mutex::new(None),
            hide_files: AtomicBool::new(false), denied: AtomicBool::new(false), gate: AtomicUsize::new(0),
            entered: tokio::sync::Notify::new(), release: tokio::sync::Notify::new(), crash_marker,
        });
        cloud.persist(&cloud.state.lock().unwrap());
        cloud
    }
    fn persist(&self, state: &RemoteState) {
        if let Some(path) = &self.storage {
            let next = path.with_extension("next");
            let mut file = std::fs::File::create(&next).unwrap();
            file.write_all(&serde_json::to_vec(state).unwrap()).unwrap();
            file.sync_all().unwrap();
            std::fs::rename(next, path).unwrap();
        }
    }
    fn item(&self, account: &str, id: &str) -> Item { self.state.lock().unwrap().accounts[account][id].clone() }
    fn items(&self, account: &str) -> Vec<Item> { self.state.lock().unwrap().accounts[account].values().cloned().collect() }
    fn named(&self, account: &str, name: &str) -> Vec<Item> {
        self.items(account).into_iter().filter(|item| item.metadata.entry.name == name).collect()
    }
    fn edit(&self, account: &str, id: &str, bytes: &[u8], name: Option<&str>) {
        let mut state = self.state.lock().unwrap();
        state.serial += 1;
        let revision = format!("external-{}", state.serial);
        let item = state.accounts.get_mut(account).unwrap().get_mut(id).unwrap();
        item.bytes = bytes.to_vec();
        item.metadata.revision = revision.clone();
        item.metadata.entry.version = Some(revision.clone());
        item.metadata.entry.content_revision = Some(revision);
        item.metadata.entry.size = Some(bytes.len().to_string());
        if let Some(name) = name { item.metadata.entry.name = name.into(); }
        state.events.get_mut(account).unwrap().push(Event { id: id.into(), removed: false });
        self.persist(&state);
    }
    fn add(&self, account: &str, id: &str, name: &str, bytes: &[u8]) {
        let mut state = self.state.lock().unwrap();
        let mut metadata = RemoteFile { entry: entry(id, name, false), revision: format!("etag-{id}"), can_edit: true, can_add_children: true };
        metadata.entry.size = Some(bytes.len().to_string());
        state.accounts.get_mut(account).unwrap().insert(id.into(), Item { metadata, bytes: bytes.to_vec() });
        state.events.get_mut(account).unwrap().push(Event { id: id.into(), removed: false });
        self.persist(&state);
    }
    fn add_folder(&self, account: &str) {
        let mut state = self.state.lock().unwrap();
        let mut folder = entry("folder", "Folder", true);
        folder.parents = vec!["root".into()];
        state.accounts.get_mut(account).unwrap().insert("folder".into(), Item {
            metadata: RemoteFile { entry: folder, revision: "etag-folder".into(), can_edit: true, can_add_children: true }, bytes: vec![],
        });
        state.events.get_mut(account).unwrap().push(Event { id: "folder".into(), removed: false });
        self.persist(&state);
    }
    fn move_to_folder(&self, account: &str, id: &str) {
        let mut state = self.state.lock().unwrap();
        state.serial += 1;
        let revision = format!("moved-{}", state.serial);
        let item = state.accounts.get_mut(account).unwrap().get_mut(id).unwrap();
        item.metadata.entry.parents = vec!["folder".into()];
        item.metadata.entry.version = Some(revision.clone());
        item.metadata.revision = revision;
        state.events.get_mut(account).unwrap().push(Event { id: id.into(), removed: false });
        self.persist(&state);
    }
    fn remove(&self, account: &str, id: &str) {
        let mut state = self.state.lock().unwrap();
        state.accounts.get_mut(account).unwrap().remove(id).unwrap();
        state.events.get_mut(account).unwrap().push(Event { id: id.into(), removed: true });
        self.persist(&state);
    }
    fn trash(&self, account: &str, id: &str) {
        let mut state = self.state.lock().unwrap();
        let item = state.accounts.get_mut(account).unwrap().remove(id).unwrap();
        state.trash.entry(account.into()).or_default().insert(id.into(), Trashed { metadata: item.metadata, bytes: item.bytes });
        state.events.get_mut(account).unwrap().push(Event { id: id.into(), removed: true });
        self.persist(&state);
    }
    async fn pause(&self, stage: usize) {
        if self.gate.compare_exchange(stage, 0, Ordering::SeqCst, Ordering::SeqCst).is_err() { return; }
        if let Some(marker) = &self.crash_marker {
            let mut file = std::fs::File::create(marker).unwrap();
            file.write_all(stage.to_string().as_bytes()).unwrap();
            file.sync_all().unwrap();
        }
        self.entered.notify_one();
        self.release.notified().await;
    }
    fn access(&self, id: &str) -> Result<(), ProviderError> {
        if id != "root" && self.hide_files.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        if id != "root" && self.denied.load(Ordering::SeqCst) { return Err(ProviderError::PermissionDenied("Access revoked".into())); }
        Ok(())
    }
    fn revoke_edit(&self, account: &str, id: &str) {
        let mut state = self.state.lock().unwrap();
        state.accounts.get_mut(account).unwrap().get_mut(id).unwrap().metadata.can_edit = false;
        self.persist(&state);
    }
}
#[async_trait]
impl Drive for Cloud {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        let id = if self.authorizations.fetch_add(1, Ordering::SeqCst) == 0 { "alice" } else { "bob" };
        Ok((Identity { id: id.into(), name: id.into(), email: format!("{id}@example.test"), root_id: "root".into() }, credentials(id)))
    }
    async fn refresh(&self, value: &Credentials) -> Result<Credentials, ProviderError> { Ok(value.clone()) }
    async fn verify_scope(&self, c: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if folder == "folder" { self.pause(FOLDER_REFRESH).await; }
        if folder == "root" { self.pause(ROOT_REFRESH).await; }
        if self.inspect(c, folder).await?.entry.is_folder() { Ok(()) } else { Err(ProviderError::InvalidResponse) }
    }
    async fn start_changes(&self, c: &Credentials) -> Result<String, ProviderError> {
        Ok(self.state.lock().unwrap().events[&c.access_token].len().to_string())
    }
    async fn list(&self, c: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        let state = self.state.lock().unwrap();
        let entries = state.accounts[&c.access_token].values().filter(|i| i.metadata.entry.parents.iter().any(|p| p == folder)).map(|i| i.metadata.entry.clone()).collect();
        Ok(Page { entries, next_page: None, incomplete: false })
    }
    async fn changes(&self, c: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> {
        let state = self.state.lock().unwrap();
        let events = &state.events[&c.access_token];
        let offset: usize = cursor.parse().map_err(|_| ProviderError::InvalidResponse)?;
        let events = events.get(offset..).ok_or(ProviderError::InvalidResponse)?;
        let changes = events.iter().map(|e| MetadataChange {
            id: e.id.clone(), removed: e.removed,
            entry: state.accounts[&c.access_token].get(&e.id).map(|i| i.metadata.entry.clone()).or_else(|| state.trash.get(&c.access_token).and_then(|items| items.get(&e.id)).map(|i| i.metadata.entry.clone())),
        }).collect();
        Ok(ChangesPage { changes, next_page: None, new_start: Some(state.events[&c.access_token].len().to_string()) })
    }
    async fn inspect(&self, c: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        self.access(id)?;
        self.state.lock().unwrap().accounts[&c.access_token].get(id).map(|i| i.metadata.clone()).ok_or(ProviderError::NotFound)
    }
    async fn inspect_deletion(&self, c: &Credentials, id: &str) -> Result<DeletionRemote, ProviderError> {
        self.access(id)?;
        let state = self.state.lock().unwrap();
        if let Some(item) = state.trash.get(&c.access_token).and_then(|items| items.get(id)) { return Ok(DeletionRemote { file: item.metadata.clone(), trashed: true }); }
        Ok(DeletionRemote { file: state.accounts[&c.access_token].get(id).ok_or(ProviderError::NotFound)?.metadata.clone(), trashed: false })
    }
    async fn delete_conflict_file(&self, c: &Credentials, expected: &DeletionRemote) -> Result<(), ProviderError> {
        if self.denied.load(Ordering::SeqCst) { return Err(ProviderError::PermissionDenied("Permanent delete denied".into())); }
        if self.inspect_deletion(c, &expected.file.entry.id).await? != *expected { return Err(ProviderError::Conflict); }
        {
            let mut state = self.state.lock().unwrap();
            if expected.trashed { state.trash.get_mut(&c.access_token).unwrap().remove(&expected.file.entry.id).unwrap(); }
            else { state.accounts.get_mut(&c.access_token).unwrap().remove(&expected.file.entry.id).unwrap(); }
            self.persist(&state);
        }
        self.pause(DELETED).await;
        if self.ambiguous_upload.swap(false, Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        Ok(())
    }
    async fn mutate_namespace(&self, c: &Credentials, expected: &RemoteFile, desired: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        if desired.is_none() { self.delete_conflict_file(c, &DeletionRemote { file: expected.clone(), trashed: false }).await?; return Ok(None); }
        self.access(&expected.entry.id)?;
        let mut state = self.state.lock().unwrap();
        let item = state.accounts.get_mut(&c.access_token).unwrap().get_mut(&expected.entry.id).ok_or(ProviderError::NotFound)?;
        if item.metadata != *expected { return Err(ProviderError::Conflict); }
        let desired = desired.unwrap(); item.metadata.entry.name = desired.name.clone(); item.metadata.entry.parents = desired.parents.clone(); item.metadata.revision.push_str("-moved");
        let result = item.metadata.clone(); self.persist(&state); Ok(Some(result))
    }
    async fn reserve_id(&self, c: &Credentials) -> Result<String, ProviderError> {
        let mut state = self.state.lock().unwrap();
        state.serial += 1;
        let id = format!("{}-reserved-{}", c.access_token, state.serial);
        state.reserved.insert(id.clone());
        self.persist(&state);
        Ok(id)
    }
    async fn name_metadata(&self, c: &Credentials, id: &str) -> Result<NameMetadata, ProviderError> {
        let file = self.inspect(c, id).await?;
        Ok(NameMetadata { entry: file.entry, can_rename: file.can_edit, can_download: true, revision: Some(file.revision) })
    }
    async fn rename(&self, c: &Credentials, reviewed: &NameMetadata, name: &str) -> Result<Entry, ProviderError> {
        self.access(&reviewed.entry.id)?;
        let mut state = self.state.lock().unwrap();
        let item = state.accounts[&c.access_token].get(&reviewed.entry.id).ok_or(ProviderError::NotFound)?;
        if !item.metadata.can_edit { return Err(ProviderError::PermissionDenied("Rename revoked".into())); }
        if reviewed.revision.as_deref() != Some(item.metadata.revision.as_str()) { return Err(ProviderError::Conflict); }
        state.serial += 1;
        let revision = format!("renamed-{}", state.serial);
        let item = state.accounts.get_mut(&c.access_token).unwrap().get_mut(&reviewed.entry.id).unwrap();
        item.metadata.entry.name = name.into();
        item.metadata.entry.version = Some(revision.clone());
        item.metadata.revision = revision;
        let entry = item.metadata.entry.clone();
        state.events.get_mut(&c.access_token).unwrap().push(Event { id: entry.id.clone(), removed: false });
        self.persist(&state);
        Ok(entry)
    }
    async fn download(&self, c: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        self.access(&entry.id)?;
        let bytes = self.state.lock().unwrap().accounts[&c.access_token].get(&entry.id).map(|i| i.bytes.clone()).ok_or(ProviderError::NotFound)?;
        tokio::fs::write(destination, bytes).await.map_err(|_| ProviderError::Unavailable)?;
        if self.mature_during_download.load(Ordering::SeqCst) && entry.version.as_deref().is_some_and(|v| v.starts_with("uploaded-")) {
            {
                let mut state = self.state.lock().unwrap();
                let item = state.accounts.get_mut(&c.access_token).unwrap().get_mut(&entry.id).unwrap();
                item.metadata.revision.push_str("-mature");
                item.metadata.entry.version = Some(item.metadata.revision.clone());
                self.persist(&state);
            }
            self.pause(UPLOAD_DOWNLOAD).await;
        }
        self.pause(DOWNLOAD).await;
        Ok(())
    }
    async fn upload(&self, c: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        self.access(&request.entry.id)?;
        if self.fail_upload.load(Ordering::SeqCst) || self.fail_upload_id.lock().unwrap().as_deref() == Some(request.entry.id.as_str()) { return Err(ProviderError::Unavailable); }
        let bytes = tokio::fs::read(source).await.map_err(|_| ProviderError::Unavailable)?;
        if request.expected_revision.is_some() { self.pause(BEFORE_UPDATE).await; }
        let metadata = {
            let mut state = self.state.lock().unwrap();
            match (state.accounts[&c.access_token].get(&request.entry.id), request.expected_revision.as_deref()) {
                (Some(item), Some(revision)) if item.metadata.revision == revision && item.metadata.can_edit => {},
                (None, None) if state.reserved.contains(&request.entry.id) => {},
                _ => return Err(ProviderError::Conflict),
            }
            let parent = request.entry.parents.first().filter(|_| request.entry.parents.len() == 1).ok_or(ProviderError::InvalidResponse)?;
            let parent = state.accounts[&c.access_token].get(parent).ok_or(ProviderError::NotFound)?;
            if !parent.metadata.entry.is_folder() || !parent.metadata.can_add_children { return Err(ProviderError::PermissionDenied("Cannot add children".into())); }
            state.serial += 1;
            let revision = format!("uploaded-{}", state.serial);
            let mut entry = request.entry.clone();
            entry.version = Some(revision.clone());
            entry.content_revision = Some(if self.mature_upload.load(Ordering::SeqCst) { format!("{:x}", Sha256::digest(&bytes)) } else { revision.clone() });
            entry.size = Some(bytes.len().to_string());
            let metadata = RemoteFile { entry, revision, can_edit: true, can_add_children: true };
            let mut stored = metadata.clone();
            if self.mature_upload.load(Ordering::SeqCst) && !self.mature_during_download.load(Ordering::SeqCst) {
                stored.revision.push_str("-mature");
                stored.entry.version = Some(stored.revision.clone());
            }
            state.accounts.get_mut(&c.access_token).unwrap().insert(request.entry.id.clone(), Item { metadata: stored, bytes });
            state.events.get_mut(&c.access_token).unwrap().push(Event { id: request.entry.id.clone(), removed: false });
            self.persist(&state);
            metadata
        };
        self.pause(if request.expected_revision.is_none() { CREATED } else { UPDATED }).await;
        if self.ambiguous_upload.swap(false, Ordering::SeqCst) {
            self.hide_files.store(true, Ordering::SeqCst);
            return Err(ProviderError::Unavailable);
        }
        Ok(metadata)
    }
}

fn fuse_enabled() -> bool {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() {
        eprintln!("SKIPPED real FUSE conflict acceptance by explicit SYNCJETTY_SKIP_FUSE; not mount evidence");
        false
    } else { true }
}
fn open(database: &Path, cloud: &Arc<Cloud>) -> Engine {
    Engine::open(database, Dependencies { drive: cloud.clone(), credentials: Arc::new(Vault) }).unwrap()
}
fn account<'a>(snapshot: &'a Snapshot, id: &str) -> &'a Account {
    snapshot.accounts.iter().find(|a| a.identity.id == id).unwrap()
}
async fn wait_for(engine: &Engine, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            if ready(&snapshot) { return snapshot; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("public conflict state did not reach the expected outcome")
}
async fn mounted(engine: &Engine, id: &str) {
    wait_for(engine, |s| {
        if let MountState::Failed(reason) = &account(s, id).mount { panic!("real FUSE mount failed: {reason}"); }
        account(s, id).mount == MountState::Mounted
    }).await;
}
async fn connect(engine: &Engine, id: &str, mount: &Path) {
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    support::settled(engine).await;
    engine.command(Command::Activate { account_id: id.into(), mount_path: mount.into(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    mounted(engine, id).await;
    engine.command(Command::Browse { account_id: id.into(), folder_id: "root".into(), more: false }).await.unwrap();
    support::settled(engine).await;
}
async fn read(path: PathBuf) -> Vec<u8> {
    tokio::task::spawn_blocking(move || std::fs::read(path).unwrap()).await.unwrap()
}
async fn save(path: PathBuf, bytes: &[u8]) {
    let bytes = bytes.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(path).unwrap();
        file.write_all(&bytes).unwrap();
        file.sync_all().unwrap();
    }).await.unwrap();
}
async fn try_save(path: PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    let bytes = bytes.to_vec();
    tokio::task::spawn_blocking(move || {
        let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(path)?;
        file.write_all(&bytes)?;
        file.sync_all()
    }).await.unwrap()
}
async fn sync(engine: &Engine, id: &str) {
    engine.command(Command::SyncNow { account_id: id.into() }).await.unwrap();
}
async fn pending(engine: &Engine, id: &str) -> Snapshot {
    wait_for(engine, |s| account(s, id).conflicts.iter().any(|c| c.entry_id == "existing")).await
}
async fn conflict(engine: &Engine, cloud: &Cloud, mount: &Path, id: &str) {
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    cloud.fail_upload.store(true, Ordering::SeqCst);
    save(mount.join("existing.bin"), LOCAL).await;
    cloud.edit(id, "existing", DRIVE, None);
    cloud.fail_upload.store(false, Ordering::SeqCst);
    sync(engine, id).await;
    pending(engine, id).await;
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    assert_eq!(cloud.item(id, "existing").bytes, DRIVE);
    assert_eq!(cloud.named(id, "existing.bin").len(), 1);
}
async fn review(engine: &Engine, id: &str) -> ConflictReview {
    engine.command(Command::ReviewConflict { account_id: id.into(), entry_id: "existing".into() }).await.unwrap();
    let snapshot = wait_for(engine, |s| account(s, id).conflicts.iter().any(|c| c.entry_id == "existing" && c.review.is_some())).await;
    account(&snapshot, id).conflicts.iter().find(|c| c.entry_id == "existing").unwrap().review.clone().unwrap()
}
async fn choose(engine: &Engine, id: &str, review: ConflictReview, choice: ConflictChoice) {
    engine.command(Command::ResolveConflict { account_id: id.into(), entry_id: "existing".into(), review, choice }).await.unwrap();
}
async fn resolved(engine: &Engine, id: &str) -> Snapshot {
    wait_for(engine, |s| account(s, id).conflicts.iter().all(|c| c.entry_id != "existing")).await
}
fn dated_name(date: &str, counter: usize) -> String {
    if counter == 1 { format!("existing.bin (Drive conflict {date})") }
    else { format!("existing.bin (Drive conflict {date} {counter})") }
}
fn utc_date() -> String {
    let output = std::process::Command::new("date").args(["-u", "+%F"]).output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap().trim().into()
}
async fn assert_both(engine: &Engine, cloud: &Cloud, mount: &Path, expected_local: &[u8]) -> String {
    resolved(engine, "alice").await;
    assert_eq!(read(mount.join("existing.bin")).await, expected_local);
    assert_eq!(cloud.item("alice", "existing").bytes, expected_local);
    assert_eq!(cloud.item("alice", "existing").metadata.entry.name, "existing.bin");
    let copies: Vec<_> = cloud.items("alice").into_iter().filter(|i| i.metadata.entry.name.starts_with("existing.bin (Drive conflict ")).collect();
    assert_eq!(copies.len(), 1, "exactly one Drive copy, no duplicated recovery creates");
    assert_ne!(copies[0].metadata.entry.id, "existing");
    assert_eq!(copies[0].bytes, DRIVE);
    assert_eq!(read(mount.join(&copies[0].metadata.entry.name)).await, DRIVE);
    copies[0].metadata.entry.name.clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewed_choices_preserve_exact_mounted_and_remote_bytes_and_account_identity() {
    if !fuse_enabled() { return; }
    for choice in [ConflictChoice::KeepLocal, ConflictChoice::KeepDrive, ConflictChoice::KeepBoth] {
        let temp = tempfile::tempdir().unwrap();
        let cloud = Cloud::new(None, None);
        let engine = open(&temp.path().join("state.sqlite"), &cloud);
        let mount = temp.path().join("alice");
        let bob = temp.path().join("bob");
        connect(&engine, "alice", &mount).await;
        connect(&engine, "bob", &bob).await;
        conflict(&engine, &cloud, &mount, "alice").await;
        let token = review(&engine, "alice").await;
        assert_eq!(token.local.id, "existing");
        assert_eq!(token.local.name, "existing.bin");
        assert!(!token.local_digest.is_empty());
        assert_eq!(token.remote, cloud.item("alice", "existing").metadata);
        let keep_both = matches!(choice, ConflictChoice::KeepBoth);
        let expected = if matches!(choice, ConflictChoice::KeepDrive) { DRIVE } else { LOCAL };
        choose(&engine, "alice", token, choice).await;
        if keep_both {
            let name = assert_both(&engine, &cloud, &mount, LOCAL).await;
            assert_eq!(name, dated_name(&utc_date(), 1));
        } else {
            resolved(&engine, "alice").await;
            assert_eq!(read(mount.join("existing.bin")).await, expected);
            assert_eq!(cloud.item("alice", "existing").bytes, expected);
            assert_eq!(cloud.items("alice").len(), 3);
        }
        assert_eq!(read(bob.join("existing.bin")).await, ORIGINAL);
        assert_eq!(cloud.item("bob", "existing").bytes, ORIGINAL);
        assert!(account(&engine.command(Command::Snapshot).await.unwrap(), "bob").conflicts.is_empty());
        assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postupload_version_maturation_publishes_fresh_verified_metadata() {
    if !fuse_enabled() { return; }
    // Exercise original replacement, conflict-copy creation, and deletion restore.
    for path in 0..3 { for change in ["version-during", "version", "bytes", "checksum", "capability", "placement", "review", "capability-during", "checksum-during"] {
        let temp = tempfile::tempdir().unwrap();
        let cloud = Cloud::new(None, None);
        let engine = open(&temp.path().join("state.sqlite"), &cloud);
        let mount = temp.path().join("drive");
        connect(&engine, "alice", &mount).await;
        let command = if path == 2 {
            deletion_fixture(&engine, &cloud, &mount, 1).await;
            Command::ResolveDeletionConflict { account_id: "alice".into(), entry_id: "existing".into(), review: deletion_review(&engine).await, choice: DeletionChoice::KeepEdited }
        } else {
            conflict(&engine, &cloud, &mount, "alice").await;
            Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: review(&engine, "alice").await, choice: if path == 0 { ConflictChoice::KeepLocal } else { ConflictChoice::KeepBoth } }
        };
        cloud.mature_upload.store(true, Ordering::SeqCst);
        cloud.mature_during_download.store(change.ends_with("-during"), Ordering::SeqCst);
        if change == "review" {
            let mut state = cloud.state.lock().unwrap();
            let item = if path == 2 { state.trash.get_mut("alice").unwrap().get_mut("existing").map(|i| &mut i.metadata) }
                else { state.accounts.get_mut("alice").unwrap().get_mut("existing").map(|i| &mut i.metadata) }.unwrap();
            item.revision.push_str("-mature");
            item.entry.version = Some(item.revision.clone());
            cloud.persist(&state);
        } else if !change.starts_with("version") {
            cloud.gate.store(if change.ends_with("-during") { UPLOAD_DOWNLOAD } else if path == 0 { UPDATED } else { CREATED }, Ordering::SeqCst);
        }
        let resolving = tokio::spawn({ let engine = engine.clone(); async move { engine.command(command).await } });
        let mut changed_id = None;
        if !change.starts_with("version") && change != "review" {
            tokio::time::timeout(Duration::from_secs(5), cloud.entered.notified()).await.unwrap();
            {
                let mut state = cloud.state.lock().unwrap();
                let item = state.accounts.get_mut("alice").unwrap().values_mut().find(|i| i.metadata.revision.ends_with("-mature")).unwrap();
                changed_id = Some(item.metadata.entry.id.clone());
                match change {
                    "bytes" => item.bytes[0] ^= 1,
                    "checksum" | "checksum-during" => { item.bytes = NEWER.to_vec(); item.metadata.entry.size = Some(NEWER.len().to_string()); item.metadata.entry.content_revision = Some(format!("{:x}", Sha256::digest(NEWER))); },
                    "capability" | "capability-during" => item.metadata.can_edit = false,
                    "placement" => item.metadata.entry.parents = vec!["elsewhere".into()],
                    _ => unreachable!(),
                }
                cloud.persist(&state);
            }
            cloud.release.notify_one();
        }
        let result = tokio::time::timeout(Duration::from_secs(5), resolving).await.unwrap().unwrap();
        if change.starts_with("version") {
            if let Err(error) = result { assert!(engine.shutdown().await); panic!("version-only upload maturation must resolve on path {path}: {error:#}"); }
            let snapshot = resolved(&engine, "alice").await;
            if path == 1 { assert_both(&engine, &cloud, &mount, LOCAL).await; }
            for remote in cloud.items("alice").into_iter().filter(|i| i.metadata.revision.ends_with("-mature")) {
                assert_eq!(account(&snapshot, "alice").remote_files.iter().find(|r| r.entry.id == remote.metadata.entry.id), Some(&remote.metadata));
                assert_eq!(read(mount.join(&remote.metadata.entry.name)).await, remote.bytes);
            }
            assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
            let files = cloud.named("alice", "existing.bin");
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].bytes, LOCAL);
        } else {
            assert!(result.is_err(), "{change} on path {path} must retain the conflict");
            let snapshot = pending(&engine, "alice").await;
            assert!(!account(&snapshot, "alice").conflicts.is_empty());
            assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
            if change == "bytes" { assert_ne!(cloud.item("alice", changed_id.as_deref().unwrap()).bytes, if path == 1 { DRIVE } else { LOCAL }); }
            if change.starts_with("checksum") { assert_eq!(cloud.item("alice", changed_id.as_deref().unwrap()).bytes, NEWER); }
            if change == "review" && path != 2 { assert_eq!(cloud.item("alice", "existing").bytes, DRIVE); }
        }
        assert!(engine.shutdown().await);
    }}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keep_both_avoids_remote_and_unuploaded_local_dated_name_collisions() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(None, None);
    let date = utc_date();
    let first = dated_name(&date, 1);
    let second = dated_name(&date, 2);
    cloud.add("alice", "remote-collision", &first, b"existing remote collision");
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    conflict(&engine, &cloud, &mount, "alice").await;
    cloud.fail_upload.store(true, Ordering::SeqCst);
    save(mount.join(&second), b"existing local collision").await;
    let token = review(&engine, "alice").await;
    cloud.fail_upload.store(false, Ordering::SeqCst);
    choose(&engine, "alice", token, ConflictChoice::KeepBoth).await;
    resolved(&engine, "alice").await;
    sync(&engine, "alice").await;
    wait_for(&engine, |_| cloud.named("alice", &second).len() == 1).await;
    let third = dated_name(&date, 3);
    for (name, bytes) in [(&first, b"existing remote collision".as_slice()), (&second, b"existing local collision".as_slice()), (&third, DRIVE)] {
        let items = cloud.named("alice", name);
        assert_eq!(items.len(), 1, "collision must never create duplicate sibling names");
        assert_eq!(items[0].bytes, bytes);
        assert_eq!(read(mount.join(name)).await, bytes);
    }
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    assert_eq!(cloud.item("alice", "existing").bytes, LOCAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_choice_rejects_new_remote_content_or_name_and_refreshes_the_review() {
    if !fuse_enabled() { return; }
    for renamed in [false, true] {
        for choice in [ConflictChoice::KeepLocal, ConflictChoice::KeepDrive, ConflictChoice::KeepBoth] {
            let temp = tempfile::tempdir().unwrap();
            let cloud = Cloud::new(None, None);
            let engine = open(&temp.path().join("state.sqlite"), &cloud);
            let mount = temp.path().join("drive");
            connect(&engine, "alice", &mount).await;
            conflict(&engine, &cloud, &mount, "alice").await;
            let old = review(&engine, "alice").await;
            cloud.edit("alice", "existing", if renamed { DRIVE } else { NEWER }, renamed.then_some("renamed-on-Drive.bin"));
            let before = cloud.item("alice", "existing");
            let _ = engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: old.clone(), choice }).await;
            let snapshot = pending(&engine, "alice").await;
            let refreshed = account(&snapshot, "alice").conflicts.iter().find(|c| c.entry_id == "existing").unwrap().review.as_ref().expect("stale review must refresh the panel");
            assert_ne!(refreshed.remote.revision, old.remote.revision);
            assert_eq!(refreshed.remote, before.metadata);
            assert_eq!(cloud.item("alice", "existing").bytes, before.bytes);
            assert_eq!(cloud.item("alice", "existing").metadata, before.metadata);
            assert_eq!(cloud.items("alice").len(), 3);
            assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
            assert!(engine.shutdown().await, "shutdown refused: {:?}", engine.command(Command::Snapshot).await.unwrap().notice);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_uses_latest_acknowledged_pre_hold_save_and_rejects_writes_while_pending() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(None, None);
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    cloud.fail_upload.store(true, Ordering::SeqCst);
    save(mount.join("existing.bin"), LOCAL).await;
    save(mount.join("existing.bin"), NEWER).await;
    cloud.edit("alice", "existing", DRIVE, None);
    cloud.fail_upload.store(false, Ordering::SeqCst);
    sync(&engine, "alice").await;
    pending(&engine, "alice").await;
    let token = review(&engine, "alice").await;
    assert_eq!(token.local_digest, {
        use sha2::Digest;
        format!("{:x}", sha2::Sha256::digest(NEWER))
    });
    let error = try_save(mount.join("existing.bin"), b"unacknowledged later save").await.unwrap_err();
    assert_eq!(error.raw_os_error(), Some(libc::EBUSY), "pending hold must explicitly reject rather than silently accept a lost save");
    assert_eq!(read(mount.join("existing.bin")).await, NEWER);
    assert_eq!(cloud.item("alice", "existing").bytes, DRIVE);
    choose(&engine, "alice", token, ConflictChoice::KeepLocal).await;
    resolved(&engine, "alice").await;
    assert_eq!(cloud.item("alice", "existing").bytes, NEWER);
    assert_eq!(read(mount.join("existing.bin")).await, NEWER);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_save_during_resolution_is_either_serialized_or_retained_as_new_pending_work() {
    if !fuse_enabled() { return; }
    for choice in [ConflictChoice::KeepLocal, ConflictChoice::KeepDrive, ConflictChoice::KeepBoth] {
        let temp = tempfile::tempdir().unwrap();
        let cloud = Cloud::new(None, None);
        let engine = Arc::new(open(&temp.path().join("state.sqlite"), &cloud));
        let mount = temp.path().join("drive");
        connect(&engine, "alice", &mount).await;
        conflict(&engine, &cloud, &mount, "alice").await;
        let token = review(&engine, "alice").await;
        let expected = if matches!(choice, ConflictChoice::KeepDrive) { DRIVE } else { LOCAL };
        cloud.gate.store(if matches!(choice, ConflictChoice::KeepDrive | ConflictChoice::KeepBoth) { DOWNLOAD } else { BEFORE_UPDATE }, Ordering::SeqCst);
        let resolving = tokio::spawn({ let engine = engine.clone(); async move {
            engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: token, choice }).await
        }});
        tokio::time::timeout(Duration::from_secs(5), cloud.entered.notified()).await.expect("resolution did not reach the controlled provider boundary");
        let mut saving = tokio::spawn(try_save(mount.join("existing.bin"), NEWER));
        // Publication may serialize a write, or the explicit conflict hold may
        // reject it. Only successful saves are acknowledged and must survive.
        let early_result = match tokio::time::timeout(Duration::from_millis(100), &mut saving).await {
            Ok(result) => Some(result.unwrap()),
            Err(_) => None,
        };
        cloud.release.notify_one();
        let _ = tokio::time::timeout(Duration::from_secs(5), resolving).await.unwrap().unwrap();
        let saved = match early_result {
            Some(result) => result,
            None => tokio::time::timeout(Duration::from_secs(5), saving).await.unwrap().unwrap(),
        };
        if let Err(error) = saved {
            assert!(matches!(error.raw_os_error(), Some(libc::EBUSY) | Some(libc::ESTALE)), "unexpected write failure: {error}");
            assert_eq!(read(mount.join("existing.bin")).await, expected);
        } else {
            assert_eq!(read(mount.join("existing.bin")).await, NEWER);
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            assert!(cloud.item("alice", "existing").bytes == NEWER || !account(&snapshot, "alice").conflicts.is_empty() || account(&snapshot, "alice").uploads.iter().any(|u| u.entry_id == "existing" && u.state != UploadState::Uploaded), "acknowledged newer bytes must be uploaded or visibly pending");
        }
        assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn persistent_conflict_holds_only_the_affected_entry_and_restart_allows_unrelated_uploads() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(None, None);
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let engine = open(&database, &cloud);
    connect(&engine, "alice", &mount).await;
    conflict(&engine, &cloud, &mount, "alice").await;
    let before = review(&engine, "alice").await;
    assert!(engine.shutdown().await);
    drop(engine);
    let restarted = open(&database, &cloud);
    let retained = pending(&restarted, "alice").await;
    let token = account(&retained, "alice").conflicts.iter().find(|c| c.entry_id == "existing").unwrap().review.as_ref().unwrap();
    assert_eq!(token.local_digest, before.local_digest);
    assert_eq!(token.remote, before.remote);
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted, "alice").await;
    save(mount.join("safe.bin"), SAFE).await;
    save(mount.join("new-safe.bin"), b"new unrelated file").await;
    sync(&restarted, "alice").await;
    wait_for(&restarted, |_| cloud.item("alice", "safe").bytes == SAFE && cloud.named("alice", "new-safe.bin").first().is_some_and(|i| i.bytes == b"new unrelated file")).await;
    pending(&restarted, "alice").await;
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    assert_eq!(cloud.item("alice", "existing").bytes, DRIVE);
    let current = review(&restarted, "alice").await;
    choose(&restarted, "alice", current, ConflictChoice::KeepBoth).await;
    assert_both(&restarted, &cloud, &mount, LOCAL).await;
    assert!(restarted.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn provider_failure_before_or_after_mutation_retains_work_and_retries_without_duplicates() {
    if !fuse_enabled() { return; }
    for ambiguous in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let cloud = Cloud::new(None, None);
        let database = temp.path().join("state.sqlite");
        let mount = temp.path().join("drive");
        let engine = open(&database, &cloud);
        connect(&engine, "alice", &mount).await;
        conflict(&engine, &cloud, &mount, "alice").await;
        let token = review(&engine, "alice").await;
        cloud.fail_upload.store(!ambiguous, Ordering::SeqCst);
        cloud.ambiguous_upload.store(ambiguous, Ordering::SeqCst);
        let _ = engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: token, choice: ConflictChoice::KeepBoth }).await;
        let snapshot = pending(&engine, "alice").await;
        assert!(account(&snapshot, "alice").conflicts.iter().any(|c| !c.reason.is_empty()), "remaining work must have a visible explanation");
        assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
        assert!(cloud.items("alice").iter().any(|i| i.bytes == DRIVE));
        if !ambiguous { assert_eq!(cloud.items("alice").len(), 3); }
        // Shutdown can interrupt an automatic discovery refresh. Force that
        // ordering instead of depending on the background worker's timing.
        cloud.gate.store(ROOT_REFRESH, Ordering::SeqCst);
        engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), cloud.entered.notified()).await.unwrap();
        assert!(engine.shutdown().await);
        drop(engine);
        cloud.fail_upload.store(false, Ordering::SeqCst);
        cloud.hide_files.store(false, Ordering::SeqCst);
        let restarted = open(&database, &cloud);
        restarted.resume_mounts().await.unwrap();
        mounted(&restarted, "alice").await;
        let held = restarted.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: "existing".into() }).await.unwrap_err();
        assert!(held.to_string().contains("Discovery or access uncertainty"));
        restarted.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
        let recovered = support::settled(&restarted).await;
        assert!(!account(&recovered, "alice").discovery_holds.contains_key("root"));
        assert_eq!(account(&recovered, "alice").listings.iter().find(|listing| listing.folder_id == "root").unwrap().state, Discovery::Complete);
        let token = review(&restarted, "alice").await;
        choose(&restarted, "alice", token, ConflictChoice::KeepBoth).await;
        assert_both(&restarted, &cloud, &mount, LOCAL).await;
        assert!(restarted.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn missing_access_deleted_identity_or_replacement_never_authorize_a_destructive_choice() {
    if !fuse_enabled() { return; }
    for change in ["access", "deleted", "replacement"] {
        for choice in [ConflictChoice::KeepLocal, ConflictChoice::KeepDrive, ConflictChoice::KeepBoth] {
            let temp = tempfile::tempdir().unwrap();
            let cloud = Cloud::new(None, None);
            let engine = open(&temp.path().join("state.sqlite"), &cloud);
            let mount = temp.path().join("drive");
            connect(&engine, "alice", &mount).await;
            conflict(&engine, &cloud, &mount, "alice").await;
            let token = review(&engine, "alice").await;
            if change == "access" { cloud.denied.store(true, Ordering::SeqCst); }
            else {
                cloud.remove("alice", "existing");
                if change == "replacement" { cloud.add("alice", "replacement", "existing.bin", NEWER); }
            }
            let _ = engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: token, choice }).await;
            pending(&engine, "alice").await;
            assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
            assert_eq!(cloud.items("alice").len(), if change == "deleted" { 2 } else { 3 });
            if change == "replacement" {
                assert_eq!(cloud.item("alice", "replacement").bytes, NEWER);
                assert_eq!(cloud.named("alice", "existing.bin").len(), 1);
            } else if change == "access" { assert_eq!(cloud.item("alice", "existing").bytes, DRIVE); }
            assert_eq!(cloud.item("bob", "existing").bytes, ORIGINAL);
            assert!(engine.shutdown().await);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_account_and_cross_account_review_tokens_cannot_mutate_other_accounts() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(None, None);
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let alice = temp.path().join("alice");
    let bob = temp.path().join("bob");
    connect(&engine, "alice", &alice).await;
    connect(&engine, "bob", &bob).await;
    conflict(&engine, &cloud, &alice, "alice").await;
    let token = review(&engine, "alice").await;
    for id in ["missing-account", "bob"] {
        let _ = engine.command(Command::ReviewConflict { account_id: id.into(), entry_id: "existing".into() }).await;
        for choice in [ConflictChoice::KeepLocal, ConflictChoice::KeepDrive, ConflictChoice::KeepBoth] {
            let _ = engine.command(Command::ResolveConflict { account_id: id.into(), entry_id: "existing".into(), review: token.clone(), choice }).await;
            assert_eq!(read(alice.join("existing.bin")).await, LOCAL);
            assert_eq!(read(bob.join("existing.bin")).await, ORIGINAL);
            assert_eq!(cloud.item("alice", "existing").bytes, DRIVE);
            assert_eq!(cloud.item("bob", "existing").bytes, ORIGINAL);
            assert_eq!(cloud.items("alice").len(), 3);
            assert_eq!(cloud.items("bob").len(), 3);
            pending(&engine, "alice").await;
        }
    }
    assert!(engine.shutdown().await);
}

// Invoked in a separate process only by the crash acceptance below. The parent
// kills at external I/O boundaries; neither shutdown nor private engine state is used.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_resolution_child() {
    let Some(directory) = std::env::var_os("SYNCJETTY_CONFLICT_CRASH_CHILD") else { return; };
    let directory = PathBuf::from(directory);
    let stage: usize = std::env::var("SYNCJETTY_CONFLICT_CRASH_STAGE").unwrap().parse().unwrap();
    let cloud = Cloud::new(Some(directory.join("provider.json")), Some(directory.join("provider-boundary")));
    let engine = open(&directory.join("state.sqlite"), &cloud);
    let mount = directory.join("drive");
    connect(&engine, "alice", &mount).await;
    conflict(&engine, &cloud, &mount, "alice").await;
    let token = review(&engine, "alice").await;
    cloud.gate.store(stage, Ordering::SeqCst);
    choose(&engine, "alice", token, ConflictChoice::KeepBoth).await;
    panic!("resolution unexpectedly escaped the controlled crash boundary");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn process_death_after_download_copy_creation_or_original_update_recovers_both_exact_versions() {
    if !fuse_enabled() { return; }
    for stage in [DOWNLOAD, CREATED, UPDATED] {
        let temp = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "interrupted_resolution_child", "--nocapture"])
            .env("SYNCJETTY_CONFLICT_CRASH_CHILD", temp.path())
            .env("SYNCJETTY_CONFLICT_CRASH_STAGE", stage.to_string())
            .spawn().unwrap();
        let reached = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if temp.path().join("provider-boundary").exists() { return; }
                if let Some(status) = child.try_wait().unwrap() { panic!("resolution child exited before its provider boundary: {status}"); }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await;
        child.kill().unwrap();
        assert!(!child.wait().unwrap().success(), "must kill, not gracefully stop, the resolution process");
        let unmount = std::process::Command::new("fusermount3").args(["-u", "-z"]).arg(temp.path().join("drive")).status().unwrap();
        assert!(unmount.success(), "remove only the killed process's dead mount");
        reached.expect("resolution never reached its meaningful crash boundary");
        let cloud = Cloud::new(Some(temp.path().join("provider.json")), None);
        let before = cloud.items("alice");
        assert!(before.iter().any(|i| i.bytes == DRIVE), "the surviving Drive version must still exist at the crash boundary");
        let restarted = open(&temp.path().join("state.sqlite"), &cloud);
        let retained = pending(&restarted, "alice").await;
        assert!(account(&retained, "alice").conflicts.iter().any(|c| c.entry_id == "existing"), "interrupted provider response cannot be reported as resolved");
        restarted.resume_mounts().await.unwrap();
        mounted(&restarted, "alice").await;
        assert_eq!(read(temp.path().join("drive/existing.bin")).await, LOCAL);
        let token = review(&restarted, "alice").await;
        choose(&restarted, "alice", token, ConflictChoice::KeepBoth).await;
        assert_both(&restarted, &cloud, &temp.path().join("drive"), LOCAL).await;
        assert_eq!(cloud.item("bob", "existing").bytes, ORIGINAL);
        assert!(restarted.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_conflict_after_a_completed_choice_requires_a_new_review_and_choice() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(None, None);
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    conflict(&engine, &cloud, &mount, "alice").await;
    let first = review(&engine, "alice").await;
    choose(&engine, "alice", first.clone(), ConflictChoice::KeepLocal).await;
    resolved(&engine, "alice").await;
    cloud.fail_upload.store(true, Ordering::SeqCst);
    save(mount.join("existing.bin"), NEWER).await;
    cloud.edit("alice", "existing", b"second independent Drive edit", None);
    cloud.fail_upload.store(false, Ordering::SeqCst);
    sync(&engine, "alice").await;
    pending(&engine, "alice").await;
    let _ = engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: first, choice: ConflictChoice::KeepDrive }).await;
    pending(&engine, "alice").await;
    assert_eq!(read(mount.join("existing.bin")).await, NEWER);
    assert_eq!(cloud.item("alice", "existing").bytes, b"second independent Drive edit");
    let second = review(&engine, "alice").await;
    choose(&engine, "alice", second, ConflictChoice::KeepDrive).await;
    resolved(&engine, "alice").await;
    assert_eq!(read(mount.join("existing.bin")).await, b"second independent Drive edit");
    assert_eq!(cloud.item("alice", "existing").bytes, b"second independent Drive edit");
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_writable_descriptor_cannot_acknowledge_a_save_into_an_orphaned_resolved_inode() {
    use std::io::{Seek, SeekFrom};
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(None, None);
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    let descriptor = tokio::task::spawn_blocking({ let path = mount.join("existing.bin"); move || {
        std::fs::OpenOptions::new().write(true).open(path).unwrap()
    }}).await.unwrap();
    conflict(&engine, &cloud, &mount, "alice").await;
    let token = review(&engine, "alice").await;
    choose(&engine, "alice", token, ConflictChoice::KeepDrive).await;
    resolved(&engine, "alice").await;
    cloud.fail_upload.store(true, Ordering::SeqCst);
    let result = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let mut descriptor = descriptor;
        descriptor.seek(SeekFrom::Start(0))?;
        descriptor.write_all(NEWER)?;
        descriptor.set_len(NEWER.len() as u64)?;
        descriptor.sync_all()
    }).await.unwrap();
    if result.is_ok() {
        assert_eq!(read(mount.join("existing.bin")).await, NEWER, "an acknowledged save through an old fd cannot disappear into an orphaned inode");
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        assert!(account(&snapshot, "alice").uploads.iter().any(|u| u.entry_id == "existing" && u.state != UploadState::Uploaded));
    } else {
        let error = result.unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ESTALE), "a descriptor referring to the replaced inode must be explicitly stale");
        assert_eq!(read(mount.join("existing.bin")).await, DRIVE, "a rejected stale descriptor cannot overwrite the resolved file");
    }
    assert_eq!(cloud.item("alice", "existing").bytes, DRIVE);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conditional_update_rejects_a_drive_edit_arriving_after_resolution_validation() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(None, None);
    let engine = Arc::new(open(&temp.path().join("state.sqlite"), &cloud));
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    conflict(&engine, &cloud, &mount, "alice").await;
    let token = review(&engine, "alice").await;
    cloud.gate.store(BEFORE_UPDATE, Ordering::SeqCst);
    let resolving = tokio::spawn({ let engine = engine.clone(); async move {
        engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: token, choice: ConflictChoice::KeepLocal }).await
    }});
    tokio::time::timeout(Duration::from_secs(5), cloud.entered.notified()).await.unwrap();
    cloud.edit("alice", "existing", NEWER, None);
    cloud.release.notify_one();
    let response = tokio::time::timeout(Duration::from_secs(5), resolving).await.unwrap().unwrap();
    let published = engine.command(Command::Snapshot).await.unwrap();
    let refreshed = account(&published, "alice").conflicts.iter().find(|c| c.entry_id == "existing").unwrap().review.as_ref().expect("conditional-write failure must immediately refresh public review without a manual review command");
    assert_eq!(refreshed.remote, cloud.item("alice", "existing").metadata);
    if let Ok(response) = response {
        assert_eq!(account(&response, "alice").conflicts.iter().find(|c| c.entry_id == "existing").unwrap().review.as_ref().unwrap().remote, refreshed.remote);
    }
    assert_eq!(cloud.item("alice", "existing").bytes, NEWER);
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn actual_keyboard_tui_applies_keep_drive_and_keep_both_to_real_mounted_files() {
    if !fuse_enabled() { return; }
    if let Some(directory) = std::env::var_os("SYNCJETTY_CONFLICT_TUI_CHILD") {
        let directory = PathBuf::from(directory);
        let choice = std::env::var("SYNCJETTY_CONFLICT_TUI_CHOICE").unwrap();
        let cloud = Cloud::new(None, None);
        let daemon = ipc::Daemon::acquire().unwrap();
        let engine = open(daemon.state_path(), &cloud);
        let mount = directory.join("drive");
        connect(&engine, "alice", &mount).await;
        conflict(&engine, &cloud, &mount, "alice").await;
        let shutdown = engine.clone();
        let serving = tokio::spawn(daemon.serve(engine));
        tui::run(ipc::Client::new().unwrap()).await.unwrap();
        let snapshot = ipc::Client::new().unwrap().request(Command::Snapshot).await.unwrap();
        assert!(account(&snapshot, "alice").conflicts.is_empty(), "keyboard confirmation must really resolve, not only close the panel");
        if choice == "d" {
            assert_eq!(read(mount.join("existing.bin")).await, DRIVE);
            assert_eq!(cloud.item("alice", "existing").bytes, DRIVE);
            assert_eq!(cloud.items("alice").len(), 3);
        } else {
            assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
            assert_eq!(cloud.item("alice", "existing").bytes, LOCAL);
            let copies: Vec<_> = cloud.items("alice").into_iter().filter(|i| i.metadata.entry.name.starts_with("existing.bin (Drive conflict ")).collect();
            assert_eq!(copies.len(), 1);
            assert_eq!(copies[0].bytes, DRIVE);
            assert_eq!(read(mount.join(&copies[0].metadata.entry.name)).await, DRIVE);
        }
        assert_eq!(cloud.item("bob", "existing").bytes, ORIGINAL);
        assert!(shutdown.shutdown().await);
        serving.abort();
        let _ = serving.await;
        return;
    }
    for choice in ["d", "b"] {
        let temp = tempfile::tempdir().unwrap();
        let executable = std::env::current_exe().unwrap();
        let directory = temp.path().to_owned();
        let output = tokio::task::spawn_blocking(move || {
            std::process::Command::new("python").arg("tests/support/conflicts.py")
                .arg(executable).arg(directory).arg(choice).output().unwrap()
        }).await.unwrap();
        assert!(output.status.success(), "actual TUI {choice} choice failed:\n{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewed_drive_rename_keeps_drive_path_or_restores_local_original_name_for_keep_both() {
    if !fuse_enabled() { return; }
    for choice in [ConflictChoice::KeepDrive, ConflictChoice::KeepBoth] {
        let temp = tempfile::tempdir().unwrap();
        let cloud = Cloud::new(None, None);
        let engine = open(&temp.path().join("state.sqlite"), &cloud);
        let mount = temp.path().join("drive");
        connect(&engine, "alice", &mount).await;
        conflict(&engine, &cloud, &mount, "alice").await;
        cloud.edit("alice", "existing", DRIVE, Some("renamed-on-Drive.bin"));
        let token = review(&engine, "alice").await;
        assert_eq!(token.local.name, "existing.bin");
        assert_eq!(token.remote.entry.name, "renamed-on-Drive.bin");
        let keep_drive = matches!(choice, ConflictChoice::KeepDrive);
        choose(&engine, "alice", token, choice).await;
        resolved(&engine, "alice").await;
        if keep_drive {
            assert_eq!(read(mount.join("renamed-on-Drive.bin")).await, DRIVE);
            assert_eq!(cloud.item("alice", "existing").metadata.entry.name, "renamed-on-Drive.bin");
            assert_eq!(cloud.item("alice", "existing").bytes, DRIVE);
            let old = mount.join("existing.bin");
            assert!(tokio::task::spawn_blocking(move || !old.exists()).await.unwrap());
        } else {
            assert_both(&engine, &cloud, &mount, LOCAL).await;
        }
        assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn keep_both_cannot_restore_original_name_over_another_remote_identity() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(None, None);
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    conflict(&engine, &cloud, &mount, "alice").await;
    cloud.edit("alice", "existing", DRIVE, Some("renamed-on-Drive.bin"));
    cloud.add("alice", "new-owner-of-original-name", "existing.bin", NEWER);
    let token = review(&engine, "alice").await;
    let _ = engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: token, choice: ConflictChoice::KeepBoth }).await;
    pending(&engine, "alice").await;
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    assert_eq!(cloud.item("alice", "new-owner-of-original-name").bytes, NEWER);
    assert_eq!(cloud.named("alice", "existing.bin").len(), 1);
    assert_eq!(cloud.item("alice", "existing").bytes, DRIVE);
    assert_eq!(cloud.item("alice", "existing").metadata.entry.name, "renamed-on-Drive.bin");
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edit_permission_revoked_after_review_keeps_both_versions_pending_without_remote_writes() {
    if !fuse_enabled() { return; }
    for choice in [ConflictChoice::KeepLocal, ConflictChoice::KeepBoth] {
        let temp = tempfile::tempdir().unwrap();
        let cloud = Cloud::new(None, None);
        let engine = open(&temp.path().join("state.sqlite"), &cloud);
        let mount = temp.path().join("drive");
        connect(&engine, "alice", &mount).await;
        conflict(&engine, &cloud, &mount, "alice").await;
        let token = review(&engine, "alice").await;
        cloud.revoke_edit("alice", "existing");
        let _ = engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: token, choice }).await;
        pending(&engine, "alice").await;
        assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
        assert_eq!(cloud.item("alice", "existing").bytes, DRIVE);
        assert_eq!(cloud.items("alice").len(), 3);
        assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn newer_drive_edit_after_partial_keep_both_is_not_replayed_over_or_forgotten() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(None, None);
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let engine = open(&database, &cloud);
    connect(&engine, "alice", &mount).await;
    conflict(&engine, &cloud, &mount, "alice").await;
    let token = review(&engine, "alice").await;
    cloud.ambiguous_upload.store(true, Ordering::SeqCst);
    let _ = engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: token.clone(), choice: ConflictChoice::KeepBoth }).await;
    pending(&engine, "alice").await;
    let first_copy = cloud.items("alice").into_iter().find(|i| i.metadata.entry.name.starts_with("existing.bin (Drive conflict ")).expect("interrupted KeepBoth must have made its remote copy");
    assert_eq!(first_copy.bytes, DRIVE);
    assert!(engine.shutdown().await);
    drop(engine);
    cloud.edit("alice", "existing", NEWER, None);
    cloud.hide_files.store(false, Ordering::SeqCst);
    let restarted = open(&database, &cloud);
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted, "alice").await;
    let _ = restarted.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: token, choice: ConflictChoice::KeepBoth }).await;
    pending(&restarted, "alice").await;
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    assert_eq!(cloud.item("alice", "existing").bytes, NEWER);
    assert_eq!(cloud.item("alice", &first_copy.metadata.entry.id).bytes, DRIVE);
    let current = review(&restarted, "alice").await;
    assert_eq!(current.remote, cloud.item("alice", "existing").metadata);
    choose(&restarted, "alice", current, ConflictChoice::KeepBoth).await;
    resolved(&restarted, "alice").await;
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    assert_eq!(cloud.item("alice", "existing").bytes, LOCAL);
    let copies: Vec<_> = cloud.items("alice").into_iter().filter(|i| i.metadata.entry.name.starts_with("existing.bin (Drive conflict ")).collect();
    assert_eq!(copies.len(), 2, "each independently reviewed surviving Drive version is kept exactly once");
    assert!(copies.iter().any(|i| i.bytes == DRIVE));
    assert!(copies.iter().any(|i| i.bytes == NEWER));
    assert_ne!(copies[0].metadata.entry.name, copies[1].metadata.entry.name);
    for item in copies {
        assert_eq!(read(mount.join(item.metadata.entry.name)).await, item.bytes);
    }
    assert!(restarted.shutdown().await, "shutdown refused: {:?}", restarted.command(Command::Snapshot).await.unwrap().notice);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retry_of_partial_keep_both_never_replaces_an_acknowledged_edit_to_its_discovered_copy() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(None, None);
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    conflict(&engine, &cloud, &mount, "alice").await;
    let token = review(&engine, "alice").await;
    cloud.ambiguous_upload.store(true, Ordering::SeqCst);
    let _ = engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: token, choice: ConflictChoice::KeepBoth }).await;
    pending(&engine, "alice").await;
    let copy = cloud.items("alice").into_iter().find(|i| i.metadata.entry.name.starts_with("existing.bin (Drive conflict ")).expect("partial resolution must create the Drive copy");
    cloud.hide_files.store(false, Ordering::SeqCst);
    cloud.fail_upload.store(true, Ordering::SeqCst);
    sync(&engine, "alice").await;
    wait_for(&engine, |snapshot| account(snapshot, "alice").listings.iter().any(|listing| {
        listing.entries.iter().any(|entry| entry.id == copy.metadata.entry.id)
    })).await;
    assert_eq!(read(mount.join(&copy.metadata.entry.name)).await, DRIVE);
    save(mount.join(&copy.metadata.entry.name), NEWER).await;
    *cloud.fail_upload_id.lock().unwrap() = Some(copy.metadata.entry.id.clone());
    cloud.fail_upload.store(false, Ordering::SeqCst);
    let before = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&before, "alice").uploads.iter().any(|u| (u.entry_id == copy.metadata.entry.id || u.remote_id.as_deref() == Some(copy.metadata.entry.id.as_str())) && u.state != UploadState::Uploaded));
    let token = review(&engine, "alice").await;
    let _ = engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: token, choice: ConflictChoice::KeepBoth }).await;
    assert_eq!(read(mount.join(&copy.metadata.entry.name)).await, NEWER, "recovery must not reinstall the old Drive snapshot over a newer acknowledged copy save");
    let after = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&after, "alice").uploads.iter().any(|u| (u.entry_id == copy.metadata.entry.id || u.remote_id.as_deref() == Some(copy.metadata.entry.id.as_str())) && u.state != UploadState::Uploaded), "recovery cannot falsely remove the copy's pending upload");
    assert_eq!(read(mount.join("existing.bin")).await, LOCAL);
    *cloud.fail_upload_id.lock().unwrap() = None;
    sync(&engine, "alice").await;
    wait_for(&engine, |_| cloud.item("alice", &copy.metadata.entry.id).bytes == NEWER).await;
    assert_eq!(read(mount.join(&copy.metadata.entry.name)).await, NEWER);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_conflict_transfer_does_not_block_safe_uploads_in_either_account() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(None, None);
    let engine = Arc::new(open(&temp.path().join("state.sqlite"), &cloud));
    let alice = temp.path().join("alice");
    let bob = temp.path().join("bob");
    connect(&engine, "alice", &alice).await;
    connect(&engine, "bob", &bob).await;
    conflict(&engine, &cloud, &alice, "alice").await;
    let token = review(&engine, "alice").await;
    cloud.gate.store(DOWNLOAD, Ordering::SeqCst);
    let resolving = tokio::spawn({ let engine = engine.clone(); async move {
        engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review: token, choice: ConflictChoice::KeepDrive }).await
    }});
    tokio::time::timeout(Duration::from_secs(5), cloud.entered.notified()).await.unwrap();
    save(alice.join("safe.bin"), SAFE).await;
    save(bob.join("safe.bin"), NEWER).await;
    let syncing = tokio::spawn({ let engine = engine.clone(); async move {
        sync(&engine, "alice").await;
        sync(&engine, "bob").await;
    }});
    let uploaded_while_stalled = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if cloud.item("alice", "safe").bytes == SAFE && cloud.item("bob", "safe").bytes == NEWER { return; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;
    cloud.release.notify_one();
    let _ = tokio::time::timeout(Duration::from_secs(5), resolving).await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(5), syncing).await.unwrap().unwrap();
    uploaded_while_stalled.expect("safe uploads across both accounts must complete while the conflict provider transfer remains blocked");
    assert_eq!(read(alice.join("safe.bin")).await, SAFE);
    assert_eq!(read(bob.join("safe.bin")).await, NEWER);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewed_remote_edit_and_in_scope_move_supports_all_three_choices() {
    if !fuse_enabled() { return; }
    for choice in [ConflictChoice::KeepLocal, ConflictChoice::KeepDrive, ConflictChoice::KeepBoth] {
        let temp = tempfile::tempdir().unwrap();
        let cloud = Cloud::new(None, None);
        cloud.add_folder("alice");
        let engine = open(&temp.path().join("state.sqlite"), &cloud);
        let mount = temp.path().join("drive");
        connect(&engine, "alice", &mount).await;
        engine.command(Command::Browse { account_id: "alice".into(), folder_id: "folder".into(), more: false }).await.unwrap();
        support::settled(&engine).await;
        conflict(&engine, &cloud, &mount, "alice").await;
        cloud.move_to_folder("alice", "existing");
        sync(&engine, "alice").await;
        let token = review(&engine, "alice").await;
        assert_eq!(token.remote.entry.parents, ["folder"]);
        assert_eq!(token.local.parents, ["root"]);
        // Keep the destination's last-known namespace readable while its
        // refresh is blocked at the provider boundary.
        support::settled(&engine).await;
        cloud.gate.store(FOLDER_REFRESH, Ordering::SeqCst);
        engine.command(Command::Browse { account_id: "alice".into(), folder_id: "folder".into(), more: false }).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), cloud.entered.notified()).await.unwrap();
        let keep_drive = matches!(choice, ConflictChoice::KeepDrive);
        let keep_both = matches!(choice, ConflictChoice::KeepBoth);
        choose(&engine, "alice", token, choice).await;
        resolved(&engine, "alice").await;
        if keep_drive {
            assert_eq!(read(mount.join("Folder/existing.bin")).await, DRIVE);
            assert_eq!(cloud.item("alice", "existing").metadata.entry.parents, ["folder"]);
            assert_eq!(cloud.item("alice", "existing").bytes, DRIVE);
            let old = mount.join("existing.bin");
            assert!(tokio::task::spawn_blocking(move || !old.exists()).await.unwrap());
        } else {
            assert_eq!(read(mount.join("Folder/existing.bin")).await, LOCAL);
            assert_eq!(cloud.item("alice", "existing").metadata.entry.parents, ["folder"]);
            assert_eq!(cloud.item("alice", "existing").bytes, LOCAL);
            if keep_both {
                let copies: Vec<_> = cloud.items("alice").into_iter().filter(|i| i.metadata.entry.name.starts_with("existing.bin (Drive conflict ")).collect();
                assert_eq!(copies.len(), 1);
                assert_eq!(copies[0].bytes, DRIVE);
                assert_eq!(copies[0].metadata.entry.parents, ["folder"]);
                assert_eq!(read(mount.join("Folder").join(&copies[0].metadata.entry.name)).await, DRIVE);
            }
        }
        cloud.release.notify_one();
        support::settled(&engine).await;
        assert!(engine.shutdown().await);
    }
}

async fn deletion_review(engine: &Engine) -> DeletionReview {
    let snapshot = engine.command(Command::ReviewDeletionConflict { account_id: "alice".into(), entry_id: "existing".into() }).await.unwrap();
    account(&snapshot, "alice").conflicts.iter().find(|c| c.entry_id == "existing").unwrap().deletion_review.clone().unwrap()
}
async fn deletion_choose(engine: &Engine, review: DeletionReview, choice: DeletionChoice) -> anyhow::Result<Snapshot> {
    engine.command(Command::ResolveDeletionConflict { account_id: "alice".into(), entry_id: "existing".into(), review, choice }).await
}
async fn deletion_fixture(engine: &Engine, cloud: &Cloud, mount: &Path, direction: usize) {
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    if direction == 0 {
        let from = mount.join("existing.bin"); let outside = mount.parent().unwrap().join("moved-out.bin");
        tokio::task::spawn_blocking({ let outside = outside.clone(); move || { std::fs::copy(&from, &outside).unwrap(); std::fs::remove_file(from).unwrap(); } }).await.unwrap();
        assert_eq!(std::fs::read(outside).unwrap(), ORIGINAL);
        cloud.edit("alice", "existing", DRIVE, None);
    } else {
        assert_eq!(direction, 1);
        save(mount.join("existing.bin"), LOCAL).await;
        cloud.trash("alice", "existing");
    }
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    sync(engine, "alice").await; pending(engine, "alice").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deletion_choices_cover_offline_local_removal_and_remote_trash_with_repeated_restart() {
    if !fuse_enabled() { return; }
    for direction in 0..2 { for choice in [DeletionChoice::DeleteBoth, DeletionChoice::KeepEdited] {
        let temp = tempfile::tempdir().unwrap(); let cloud = Cloud::new(None, None); let database = temp.path().join("state.sqlite"); let mount = temp.path().join("drive");
        let mut engine = open(&database, &cloud); connect(&engine, "alice", &mount).await;
        deletion_fixture(&engine, &cloud, &mount, direction).await;
        for _ in 0..2 {
            assert!(engine.shutdown().await); drop(engine); engine = open(&database, &cloud);
            engine.resume_mounts().await.unwrap(); mounted(&engine, "alice").await; pending(&engine, "alice").await;
            sync(&engine, "alice").await;
        }
        if direction != 0 { assert_eq!(read(mount.join("existing.bin")).await, LOCAL); }
        save(mount.join("safe.bin"), SAFE).await; sync(&engine, "alice").await;
        wait_for(&engine, |_| cloud.item("alice", "safe").bytes == SAFE).await;
        let token = deletion_review(&engine).await; assert_eq!(token.local_deleted, direction == 0);
        assert!(engine.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: "existing".into() }).await.is_err(), "two-version path cannot resolve deletion states");
        deletion_choose(&engine, token, choice).await.unwrap(); resolved(&engine, "alice").await;
        let state = engine.command(Command::Snapshot).await.unwrap(); assert!(account(&state, "alice").namespace_changes.is_empty());
        if choice == DeletionChoice::KeepEdited {
            let bytes = if direction == 0 { DRIVE } else { LOCAL };
            assert_eq!(read(mount.join("existing.bin")).await, bytes);
            let files = cloud.named("alice", "existing.bin"); assert_eq!(files.len(), 1); assert_eq!(files[0].bytes, bytes); assert_eq!(files[0].metadata.entry.parents, ["root"]);
        } else {
            let path = mount.join("existing.bin"); assert!(tokio::task::spawn_blocking(move || !path.exists()).await.unwrap());
            assert!(cloud.named("alice", "existing.bin").is_empty());
            assert!(!cloud.state.lock().unwrap().trash.get("alice").is_some_and(|items| items.contains_key("existing")));
        }
        assert_eq!(cloud.item("bob", "existing").bytes, ORIGINAL); assert_eq!(cloud.item("alice", "safe").bytes, SAFE);
        assert!(engine.shutdown().await);
    }}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deletion_stale_permissions_and_uncertain_delete_never_discard_survivors_or_claim_completion() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Cloud::new(None, None); let database = temp.path().join("state.sqlite"); let mount = temp.path().join("drive");
    let engine = open(&database, &cloud); connect(&engine, "alice", &mount).await; deletion_fixture(&engine, &cloud, &mount, 0).await;
    let token = deletion_review(&engine).await; cloud.edit("alice", "existing", NEWER, None);
    assert!(deletion_choose(&engine, token, DeletionChoice::DeleteBoth).await.is_err()); assert_eq!(cloud.item("alice", "existing").bytes, NEWER);
    let token = deletion_review(&engine).await; cloud.denied.store(true, Ordering::SeqCst);
    assert!(deletion_choose(&engine, token, DeletionChoice::DeleteBoth).await.is_err()); cloud.denied.store(false, Ordering::SeqCst);
    assert_eq!(cloud.item("alice", "existing").bytes, NEWER); pending(&engine, "alice").await;
    let token = deletion_review(&engine).await; cloud.ambiguous_upload.store(true, Ordering::SeqCst);
    assert!(deletion_choose(&engine, token, DeletionChoice::DeleteBoth).await.is_err()); pending(&engine, "alice").await;
    assert!(engine.shutdown().await); drop(engine);
    let engine = open(&database, &cloud); pending(&engine, "alice").await;
    assert!(engine.command(Command::ReviewDeletionConflict { account_id: "alice".into(), entry_id: "existing".into() }).await.is_err(), "404 cannot prove permanent deletion completion");
    let state = engine.command(Command::Snapshot).await.unwrap(); let journal = account(&state, "alice").conflicts[0].deletion_journal.as_ref().unwrap();
    assert_eq!(std::fs::read(temp.path().join("state.cache").join(&journal.source)).unwrap(), NEWER); assert!(!journal.deleted);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deletion_partial_restore_reuses_reserved_identity_after_restart() {
    if !fuse_enabled() { return; }
    for remove_original in [false, true] {
        let direction = 1;
        let temp = tempfile::tempdir().unwrap(); let cloud = Cloud::new(None, None); let database = temp.path().join("state.sqlite"); let mount = temp.path().join("drive");
        let engine = open(&database, &cloud); connect(&engine, "alice", &mount).await; deletion_fixture(&engine, &cloud, &mount, direction).await;
        let token = deletion_review(&engine).await; cloud.ambiguous_upload.store(true, Ordering::SeqCst);
        assert!(deletion_choose(&engine, token, DeletionChoice::KeepEdited).await.is_err()); pending(&engine, "alice").await;
        assert!(engine.shutdown().await); drop(engine); cloud.hide_files.store(false, Ordering::SeqCst);
        let engine = open(&database, &cloud); engine.resume_mounts().await.unwrap(); mounted(&engine, "alice").await;
        sync(&engine, "alice").await;
        let held = pending(&engine, "alice").await;
        assert!(account(&held, "alice").listings.iter().flat_map(|l| &l.entries).filter(|e| e.name == "existing.bin").all(|e| e.id == "existing"), "discovery must not expose a second writable restoration alias");
        let token = deletion_review(&engine).await;
        let restored_id = token.restored.as_ref().expect("replacement must be part of the review").entry.id.clone();
        cloud.edit("alice", &restored_id, NEWER, None);
        if remove_original { cloud.state.lock().unwrap().trash.get_mut("alice").unwrap().remove("existing"); }
        assert!(deletion_choose(&engine, token, DeletionChoice::KeepEdited).await.is_err(), "newer restored edit rejects stale approval");
        assert_eq!(cloud.item("alice", &restored_id).bytes, NEWER);
        let refreshed = deletion_review(&engine).await;
        assert_eq!(refreshed.restored.as_ref().unwrap(), &cloud.item("alice", &restored_id).metadata);
        deletion_choose(&engine, refreshed, DeletionChoice::KeepEdited).await.unwrap();
        assert_eq!(read(mount.join("existing.bin")).await, LOCAL); let files = cloud.named("alice", "existing.bin"); assert_eq!(files.len(), 1); assert_eq!(files[0].bytes, LOCAL);
        assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn actual_keyboard_tui_resolves_deletion_conflicts_with_separate_confirmation() {
    if !fuse_enabled() { return; }
    if let Some(directory) = std::env::var_os("SYNCJETTY_DELETION_TUI_CHILD") {
        let directory = PathBuf::from(directory); let choice = std::env::var("SYNCJETTY_DELETION_TUI_CHOICE").unwrap();
        let direction: usize = std::env::var("SYNCJETTY_DELETION_TUI_DIRECTION").unwrap().parse().unwrap();
        let cloud = Cloud::new(None, None); let daemon = ipc::Daemon::acquire().unwrap(); let engine = open(daemon.state_path(), &cloud); let mount = directory.join("drive");
        connect(&engine, "alice", &mount).await; deletion_fixture(&engine, &cloud, &mount, direction).await;
        let shutdown = engine.clone(); let serving = tokio::spawn(daemon.serve(engine));
        tui::run(ipc::Client::new().unwrap()).await.unwrap();
        let snapshot = ipc::Client::new().unwrap().request(Command::Snapshot).await.unwrap();
        assert!(account(&snapshot, "alice").conflicts.is_empty());
        if choice == "k" {
            let bytes = if direction == 0 { DRIVE } else { LOCAL };
            assert_eq!(read(mount.join("existing.bin")).await, bytes);
            let files = cloud.named("alice", "existing.bin"); assert_eq!(files.len(), 1); assert_eq!(files[0].bytes, bytes);
        } else {
            assert!(cloud.named("alice", "existing.bin").is_empty());
            let path = mount.join("existing.bin"); assert!(tokio::task::spawn_blocking(move || !path.exists()).await.unwrap());
        }
        assert_eq!(cloud.item("bob", "existing").bytes, ORIGINAL); assert!(shutdown.shutdown().await); serving.abort(); let _ = serving.await; return;
    }
    for direction in [0, 1] { for choice in ["x", "k"] {
        let temp = tempfile::tempdir().unwrap(); let executable = std::env::current_exe().unwrap(); let directory = temp.path().to_owned();
        let output = tokio::task::spawn_blocking(move || std::process::Command::new("python3").arg("tests/support/deletion_conflicts.py").arg(executable).arg(directory).arg(choice).arg(direction.to_string()).output().unwrap()).await.unwrap();
        assert!(output.status.success(), "deletion TUI {direction}/{choice}:\n{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_deletion_resolution_child() {
    let Some(directory) = std::env::var_os("SYNCJETTY_DELETION_CRASH_CHILD") else { return; };
    let directory = PathBuf::from(directory); let stage: usize = std::env::var("SYNCJETTY_DELETION_CRASH_STAGE").unwrap().parse().unwrap();
    let cloud = Cloud::new(Some(directory.join("provider.json")), Some(directory.join("provider-boundary")));
    let engine = open(&directory.join("state.sqlite"), &cloud); let mount = directory.join("drive"); connect(&engine, "alice", &mount).await;
    deletion_fixture(&engine, &cloud, &mount, if stage == DELETED { 0 } else { 1 }).await;
    let token = deletion_review(&engine).await; cloud.gate.store(stage, Ordering::SeqCst);
    deletion_choose(&engine, token, if stage == DELETED { DeletionChoice::DeleteBoth } else { DeletionChoice::KeepEdited }).await.unwrap();
    panic!("resolution unexpectedly escaped crash boundary");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deletion_process_death_preserves_pending_sources_and_recovers_verified_create() {
    if !fuse_enabled() { return; }
    for stage in [CREATED, DELETED] {
        let temp = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "interrupted_deletion_resolution_child", "--nocapture"])
            .env("SYNCJETTY_DELETION_CRASH_CHILD", temp.path()).env("SYNCJETTY_DELETION_CRASH_STAGE", stage.to_string()).spawn().unwrap();
        let reached = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if temp.path().join("provider-boundary").exists() { return; }
                if let Some(status) = child.try_wait().unwrap() { panic!("deletion child exited before boundary: {status}"); }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await;
        child.kill().unwrap(); assert!(!child.wait().unwrap().success());
        assert!(std::process::Command::new("fusermount3").args(["-u", "-z"]).arg(temp.path().join("drive")).status().unwrap().success()); reached.unwrap();
        let cloud = Cloud::new(Some(temp.path().join("provider.json")), None); let engine = open(&temp.path().join("state.sqlite"), &cloud);
        let snapshot = pending(&engine, "alice").await; let journal = account(&snapshot, "alice").conflicts[0].deletion_journal.clone().unwrap();
        assert_eq!(std::fs::read(temp.path().join("state.cache").join(journal.source)).unwrap(), if stage == DELETED { DRIVE } else { LOCAL });
        if stage == CREATED {
            engine.resume_mounts().await.unwrap(); mounted(&engine, "alice").await;
            let token = deletion_review(&engine).await; deletion_choose(&engine, token, DeletionChoice::KeepEdited).await.unwrap();
            assert_eq!(read(temp.path().join("drive/existing.bin")).await, LOCAL); assert_eq!(cloud.named("alice", "existing.bin").len(), 1);
        } else {
            assert!(engine.command(Command::ReviewDeletionConflict { account_id: "alice".into(), entry_id: "existing".into() }).await.is_err()); pending(&engine, "alice").await;
        }
        assert!(engine.shutdown().await);
    }
}
