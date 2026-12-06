mod support;

use async_trait::async_trait;
use std::{
    collections::{BTreeMap, HashSet},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

const IDS: [&str; 4] = ["alice", "bob", "carol", "dave"];

#[derive(Default)]
struct Vault(Mutex<BTreeMap<String, Credentials>>);
impl CredentialStore for Vault {
    fn remove(&self, id: &str) -> anyhow::Result<()> { self.0.lock().unwrap().remove(id); Ok(()) }
    fn load(&self, id: &str) -> anyhow::Result<Credentials> {
        self.0.lock().unwrap().get(id).cloned().ok_or_else(|| anyhow::anyhow!("Missing credentials for {id}"))
    }
    fn save(&self, id: &str, credentials: &Credentials) -> anyhow::Result<()> {
        self.0.lock().unwrap().insert(id.into(), credentials.clone());
        Ok(())
    }
}
fn credentials(id: &str) -> Credentials {
    Credentials { access_token: format!("access:{id}"), refresh_token: format!("refresh:{id}") }
}
fn bytes(id: &str, version: &str) -> Vec<u8> { format!("{id}:{version}\0\u{ff}\n").into_bytes() }

#[derive(Clone)]
struct Item { file: RemoteFile, bytes: Vec<u8> }
struct RemoteAccount {
    items: BTreeMap<String, Item>,
    events: Vec<String>,
    reserved: HashSet<String>,
    denied: bool,
    serial: usize,
}
// Only the external Drive adapter owns these remote objects and credentials.
// IDs and names intentionally collide across all four remote accounts.
struct Cloud {
    accounts: Mutex<BTreeMap<String, RemoteAccount>>,
    authorizations: Mutex<Vec<String>>,
    stalled_upload: Mutex<Option<String>>,
    upload_entered: tokio::sync::Notify,
    upload_release: tokio::sync::Notify,
}
impl Cloud {
    fn new() -> Arc<Self> {
        let accounts = IDS.iter().enumerate().map(|(index, id)| {
            let items = [("root", "Root", true), ("existing", "same.bin", false)].into_iter().map(|(entry_id, name, folder)| {
                let content = if folder { vec![] } else { bytes(id, "original") };
                let revision = format!("{id}:initial");
                let entry = Entry { shortcut: None, id: entry_id.into(), name: name.into(),
                mime_type: if folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(),
                parents: if folder { vec![] } else { vec!["root".into()] },
                modified_time: None, size: (!folder).then(|| content.len().to_string()),
                version: Some(revision.clone()), content_revision: (!folder).then(|| revision.clone()), access: None, };
                (entry_id.into(), Item { file: RemoteFile { entry, revision, can_edit: true, can_add_children: true }, bytes: content })
            }).collect();
            ((*id).into(), RemoteAccount { items, events: vec!["existing".into(); index], reserved: HashSet::new(), denied: false, serial: 0 })
        }).collect();
        Arc::new(Self {
            accounts: Mutex::new(accounts),
            authorizations: Mutex::new(IDS.iter().rev().map(|id| (*id).into()).collect()),
            stalled_upload: Mutex::new(None),
            upload_entered: tokio::sync::Notify::new(),
            upload_release: tokio::sync::Notify::new(),
        })
    }
    fn id<'a>(&self, c: &'a Credentials) -> Result<&'a str, ProviderError> {
        let id = c.access_token.strip_prefix("access:").ok_or(ProviderError::Unauthorized)?;
        if c.refresh_token != format!("refresh:{id}") { return Err(ProviderError::Unauthorized); }
        let accounts = self.accounts.lock().unwrap();
        if accounts.get(id).is_none_or(|a| a.denied) { return Err(ProviderError::Unauthorized); }
        Ok(id)
    }
    fn deny(&self, id: &str, denied: bool) { self.accounts.lock().unwrap().get_mut(id).unwrap().denied = denied; }
    fn item(&self, id: &str, entry: &str) -> Item { self.accounts.lock().unwrap()[id].items[entry].clone() }
    fn named(&self, id: &str, name: &str) -> Vec<Item> {
        self.accounts.lock().unwrap()[id].items.values().filter(|i| i.file.entry.name == name).cloned().collect()
    }
    fn edit(&self, id: &str, content: Vec<u8>) {
        let mut accounts = self.accounts.lock().unwrap();
        let account = accounts.get_mut(id).unwrap();
        account.serial += 1;
        let item = account.items.get_mut("existing").unwrap();
        item.bytes = content;
        item.file.revision = format!("{id}:external:{}", account.serial);
        item.file.entry.version = Some(item.file.revision.clone());
        item.file.entry.content_revision = Some(item.file.revision.clone());
        item.file.entry.size = Some(item.bytes.len().to_string());
        account.events.push("existing".into());
    }
}
#[async_trait]
impl Drive for Cloud {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        let id = self.authorizations.lock().unwrap().pop().ok_or(ProviderError::InvalidResponse)?;
        Ok((Identity { id: id.clone(), name: id.clone(), email: format!("{id}@example.test"), root_id: "root".into() }, credentials(&id)))
    }
    async fn refresh(&self, c: &Credentials) -> Result<Credentials, ProviderError> { self.id(c)?; Ok(c.clone()) }
    async fn verify_scope(&self, c: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if self.inspect(c, folder).await?.entry.is_folder() { Ok(()) } else { Err(ProviderError::InvalidResponse) }
    }
    async fn list(&self, c: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        let id = self.id(c)?;
        let accounts = self.accounts.lock().unwrap();
        Ok(Page { entries: accounts[id].items.values().filter(|i| i.file.entry.parents.iter().any(|p| p == folder)).map(|i| i.file.entry.clone()).collect(), next_page: None, incomplete: false })
    }
    async fn start_changes(&self, c: &Credentials) -> Result<String, ProviderError> {
        let id = self.id(c)?;
        Ok(format!("{id}:{}", self.accounts.lock().unwrap()[id].events.len()))
    }
    async fn changes(&self, c: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> {
        let id = self.id(c)?;
        let offset = cursor.strip_prefix(&format!("{id}:")).ok_or(ProviderError::InvalidResponse)?.parse::<usize>().map_err(|_| ProviderError::InvalidResponse)?;
        let accounts = self.accounts.lock().unwrap();
        let account = &accounts[id];
        let events = account.events.get(offset..).ok_or(ProviderError::InvalidResponse)?;
        Ok(ChangesPage { changes: events.iter().map(|entry_id| MetadataChange { id: entry_id.clone(), removed: false, entry: Some(account.items[entry_id].file.entry.clone()) }).collect(), next_page: None, new_start: Some(format!("{id}:{}", account.events.len())) })
    }
    async fn inspect(&self, c: &Credentials, entry: &str) -> Result<RemoteFile, ProviderError> {
        let id = self.id(c)?;
        self.accounts.lock().unwrap()[id].items.get(entry).map(|i| i.file.clone()).ok_or(ProviderError::NotFound)
    }
    async fn download(&self, c: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        let id = self.id(c)?;
        let content = self.item(id, &entry.id).bytes;
        tokio::fs::write(destination, content).await.map_err(|_| ProviderError::Unavailable)
    }
    async fn reserve_id(&self, c: &Credentials) -> Result<String, ProviderError> {
        let id = self.id(c)?;
        let mut accounts = self.accounts.lock().unwrap();
        let account = accounts.get_mut(id).unwrap();
        account.serial += 1;
        let reserved = format!("new-{}", account.serial);
        account.reserved.insert(reserved.clone());
        Ok(reserved)
    }
    async fn upload(&self, c: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        let id = self.id(c)?;
        let stalled = self.stalled_upload.lock().unwrap().as_deref() == Some(id);
        if stalled {
            self.upload_entered.notify_one();
            self.upload_release.notified().await;
        }
        let content = tokio::fs::read(source).await.map_err(|_| ProviderError::Unavailable)?;
        let mut accounts = self.accounts.lock().unwrap();
        let account = accounts.get_mut(id).unwrap();
        match (account.items.get(&request.entry.id), request.expected_revision.as_deref()) {
            (Some(item), Some(revision)) if item.file.revision == revision => {},
            (None, None) if account.reserved.contains(&request.entry.id) => {},
            _ => return Err(ProviderError::Conflict),
        }
        account.serial += 1;
        let revision = format!("{id}:upload:{}", account.serial);
        let mut entry = request.entry.clone();
        entry.size = Some(content.len().to_string());
        entry.version = Some(revision.clone());
        entry.content_revision = Some(revision.clone());
        let file = RemoteFile { entry, revision, can_edit: true, can_add_children: true };
        account.items.insert(request.entry.id.clone(), Item { file: file.clone(), bytes: content });
        account.events.push(request.entry.id.clone());
        Ok(file)
    }
}
fn account<'a>(s: &'a Snapshot, id: &str) -> &'a Account { s.accounts.iter().find(|a| a.identity.id == id).unwrap() }
fn root(a: &Account) -> &Listing { a.listings.iter().find(|l| l.folder_id == "root").unwrap() }
async fn wait_for(engine: &Engine, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let s = engine.command(Command::Snapshot).await.unwrap();
            if ready(&s) { return s; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("four-account public state did not reach expected outcome")
}
async fn mounted(engine: &Engine, id: &str) {
    wait_for(engine, |s| {
        if let MountState::Failed(reason) = &account(s, id).mount { panic!("real FUSE mount failed for {id}: {reason}"); }
        account(s, id).mount == MountState::Mounted
    }).await;
}
async fn save(path: PathBuf, content: Vec<u8>) {
    tokio::task::spawn_blocking(move || {
        let mut f = std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(path).unwrap();
        f.write_all(&content).unwrap();
        f.sync_all().unwrap();
    }).await.unwrap();
}
async fn read(path: PathBuf) -> Vec<u8> { tokio::task::spawn_blocking(move || std::fs::read(path).unwrap()).await.unwrap() }
async fn offline(engine: &Engine, id: &str, value: bool) {
    engine.command(Command::SetOffline { account_id: id.into(), offline: value }).await.unwrap();
}
async fn sync(engine: &Engine, id: &str) { engine.command(Command::SyncNow { account_id: id.into() }).await.unwrap(); }
fn open(path: &Path, cloud: &Arc<Cloud>, vault: &Arc<Vault>) -> Engine {
    Engine::open(path, Dependencies { drive: cloud.clone(), credentials: vault.clone() }).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_mounted_accounts_preserve_independent_offline_saves_conflicts_and_reconnect_after_restart() {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() {
        eprintln!("SKIPPED real FUSE four-account acceptance by explicit SYNCJETTY_SKIP_FUSE; not mount evidence");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let cloud = Cloud::new();
    let vault = Arc::new(Vault::default());
    let engine = open(&database, &cloud, &vault);
    for (index, id) in IDS.iter().enumerate() {
        engine.command(Command::Connect { reconnect: None }).await.unwrap();
        let s = support::settled(&engine).await;
        assert!(!account(&s, id).activated);
        assert!(account(&s, id).listings.is_empty(), "activation review must precede discovery");
        let mount = temp.path().join(id);
        engine.command(Command::Activate { account_id: (*id).into(), mount_path: mount.clone(), cache_bytes: (index as u64 + 1) * 1024 * 1024, accept_deletion: true }).await.unwrap();
        mounted(&engine, id).await;
        engine.command(Command::Browse { account_id: (*id).into(), folder_id: "root".into(), more: false }).await.unwrap();
        support::settled(&engine).await;
        assert_eq!(read(mount.join("same.bin")).await, bytes(id, "original"));
        offline(&engine, id, true).await;
        save(mount.join("same.bin"), bytes(id, "saved offline")).await;
        save(mount.join("new.bin"), bytes(id, "created offline")).await;
    }
    assert!(engine.command(Command::Connect { reconnect: None }).await.is_err(), "a fifth account must be rejected");
    assert_eq!(engine.command(Command::Snapshot).await.unwrap().accounts.len(), 4);

    cloud.edit("alice", bytes("alice", "external conflict"));
    offline(&engine, "alice", false).await;
    sync(&engine, "alice").await;
    let before = wait_for(&engine, |s| account(s, "alice").conflicts.iter().any(|c| c.entry_id == "existing")).await;
    for id in IDS {
        let a = account(&before, id);
        assert_eq!(a.conflicts.len(), usize::from(id == "alice"));
        assert!(root(a).change_cursor.as_ref().unwrap().starts_with(&format!("{id}:")));
        if id != "alice" {
            assert!(a.uploads.iter().any(|u| u.entry_id == "existing" && u.state != UploadState::Uploaded));
            assert!(a.uploads.iter().any(|u| u.entry.name == "new.bin" && u.state != UploadState::Uploaded));
            assert_eq!(cloud.item(id, "existing").bytes, bytes(id, "original"));
            assert!(cloud.named(id, "new.bin").is_empty());
        }
    }
    // Freeze all accounts so restart checks observe the saved state, not a race
    // with an immediate successful upload or change-log refresh.
    offline(&engine, "alice", true).await;
    let before = engine.command(Command::Snapshot).await.unwrap();
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = open(&database, &cloud, &vault);
    let restored = engine.command(Command::Snapshot).await.unwrap();
    for id in IDS {
        let a = account(&restored, id);
        let old = account(&before, id);
        assert_eq!(a.mount_path, old.mount_path);
        assert_eq!(a.cache_bytes, old.cache_bytes);
        assert!(a.work_offline);
        assert_eq!(root(a).change_cursor, root(old).change_cursor);
        assert_eq!(a.conflicts.len(), old.conflicts.len());
        if id == "alice" {
            assert_eq!(a.conflicts[0].entry_id, "existing");
        } else {
            for name in ["same.bin", "new.bin"] {
                assert!(a.uploads.iter().any(|u| u.entry.name == name && u.state != UploadState::Uploaded));
            }
        }
    }
    engine.resume_mounts().await.unwrap();
    for id in IDS {
        mounted(&engine, id).await;
        assert_eq!(read(temp.path().join(id).join("same.bin")).await, bytes(id, "saved offline"));
        assert_eq!(read(temp.path().join(id).join("new.bin")).await, bytes(id, "created offline"));
    }

    // A revoked credential must not block the other accounts' pending uploads.
    cloud.deny("bob", true);
    for id in IDS { offline(&engine, id, false).await; sync(&engine, id).await; }
    let s = wait_for(&engine, |s| {
        account(s, "bob").needs_reconnect && ["carol", "dave"].iter().all(|id| {
            cloud.item(id, "existing").bytes == bytes(id, "saved offline")
                && cloud.named(id, "new.bin").first().is_some_and(|i| i.bytes == bytes(id, "created offline"))
        })
    }).await;
    for id in ["carol", "dave"] {
        assert!(!account(&s, id).needs_reconnect);
        assert!(account(&s, id).conflicts.is_empty());
        assert!(root(account(&s, id)).last_success.is_some());
    }
    assert_eq!(cloud.item("bob", "existing").bytes, bytes("bob", "original"));
    assert!(cloud.named("bob", "new.bin").is_empty());
    assert_eq!(cloud.item("alice", "existing").bytes, bytes("alice", "external conflict"));
    engine.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: "existing".into() }).await.unwrap();
    let s = wait_for(&engine, |s| account(s, "alice").conflicts.iter().any(|c| c.review.is_some())).await;
    let review = account(&s, "alice").conflicts[0].review.clone().unwrap();
    assert_eq!(review.remote, cloud.item("alice", "existing").file);
    engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "existing".into(), review, choice: ConflictChoice::KeepLocal }).await.unwrap();
    wait_for(&engine, |s| account(s, "alice").conflicts.is_empty() && cloud.item("alice", "existing").bytes == bytes("alice", "saved offline")).await;

    cloud.deny("bob", false);
    cloud.authorizations.lock().unwrap().push("bob".into());
    engine.command(Command::Connect { reconnect: Some("bob".into()) }).await.unwrap();
    support::settled(&engine).await;
    sync(&engine, "bob").await;
    wait_for(&engine, |s| !account(s, "bob").needs_reconnect && IDS.iter().all(|id| {
        cloud.item(id, "existing").bytes == bytes(id, "saved offline")
            && cloud.named(id, "new.bin").first().is_some_and(|i| i.bytes == bytes(id, "created offline"))
    })).await;
    for id in IDS {
        assert_eq!(cloud.named(id, "new.bin").len(), 1, "no duplicate upload for {id}");
        assert_eq!(read(temp.path().join(id).join("same.bin")).await, bytes(id, "saved offline"));
        assert_eq!(read(temp.path().join(id).join("new.bin")).await, bytes(id, "created offline"));
    }

    // Keep an actual upload in flight, then require another account's remote
    // write to finish before releasing it. A fast error alone cannot prove
    // independent scheduling or absence of a cross-account mutation lock.
    offline(&engine, "alice", true).await;
    offline(&engine, "bob", true).await;
    save(temp.path().join("alice/same.bin"), bytes("alice", "stalled upload")).await;
    save(temp.path().join("bob/same.bin"), bytes("bob", "independent upload")).await;
    *cloud.stalled_upload.lock().unwrap() = Some("alice".into());
    offline(&engine, "alice", false).await;
    sync(&engine, "alice").await;
    tokio::time::timeout(Duration::from_secs(5), cloud.upload_entered.notified()).await.expect("Alice upload never reached provider");
    offline(&engine, "bob", false).await;
    sync(&engine, "bob").await;
    wait_for(&engine, |_| cloud.item("bob", "existing").bytes == bytes("bob", "independent upload")).await;
    assert_eq!(cloud.item("alice", "existing").bytes, bytes("alice", "saved offline"));
    *cloud.stalled_upload.lock().unwrap() = None;
    cloud.upload_release.notify_one();
    wait_for(&engine, |_| cloud.item("alice", "existing").bytes == bytes("alice", "stalled upload")).await;

    // Reject shared and nested approved locations even while safely unmounted.
    for id in IDS { engine.command(Command::Unmount { account_id: id.into() }).await.unwrap(); }
    wait_for(&engine, |s| s.accounts.iter().all(|a| a.mount == MountState::Unmounted)).await;
    for path in [temp.path().join("alice"), temp.path().join("alice/nested"), temp.path().to_path_buf()] {
        assert!(engine.command(Command::Activate { account_id: "bob".into(), mount_path: path, cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.is_err());
    }
    let s = engine.command(Command::Snapshot).await.unwrap();
    for (index, id) in IDS.iter().enumerate() {
        assert_eq!(account(&s, id).mount_path, temp.path().join(id));
        assert_eq!(account(&s, id).cache_bytes, (index as u64 + 1) * 1024 * 1024);
    }
    assert!(engine.shutdown().await);
}
