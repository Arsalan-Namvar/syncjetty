mod support;

use async_trait::async_trait;
use std::{
    collections::HashMap,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}},
    time::Duration,
};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

const ORIGINAL: &[u8] = b"original cloud bytes\0\xff\n";
const SAVED: &[u8] = b"durable local save\0\xfe\nexact bytes";

#[derive(Default)]
struct Vault;
impl CredentialStore for Vault {
    fn remove(&self, _: &str) -> anyhow::Result<()> { anyhow::bail!("Stateless upload fixture does not support account removal") }
    fn load(&self, id: &str) -> anyhow::Result<Credentials> {
        Ok(Credentials { access_token: id.into(), refresh_token: id.into() })
    }
    fn save(&self, _: &str, _: &Credentials) -> anyhow::Result<()> { Ok(()) }
}

#[derive(Clone)]
struct CloudItem { metadata: RemoteFile, bytes: Vec<u8> }

// A private external provider, not an engine/database/cache inspection seam.
struct Cloud {
    items: Mutex<HashMap<(String, String), CloudItem>>,
    accounts: AtomicUsize,
    reconnect_as: Mutex<Option<String>>,
    revoked: AtomicBool,
    ids: AtomicUsize,
    offline: AtomicBool,
    fail_upload: AtomicBool,
    pause_upload: AtomicBool,
    pause_download: AtomicBool,
    partial_download: AtomicBool,
    ambiguous_success: AtomicBool,
    normalize_create_mime: AtomicBool,
    provide_checksum: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    download_entered: tokio::sync::Notify,
    download_release: tokio::sync::Notify,
}
fn entry(id: &str, name: &str, parent: &str, folder: bool) -> Entry {
    Entry { shortcut: None, id: id.into(), name: name.into(),
    mime_type: if folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(),
    parents: if parent.is_empty() { vec![] } else { vec![parent.into()] },
    modified_time: None, size: (!folder).then(|| ORIGINAL.len().to_string()), version: Some("1".into()),
    content_revision: None,
    access: None, }
}
impl Cloud {
    fn new() -> Self {
        let mut items = HashMap::new();
        for account in ["alice", "bob"] {
            for (id, name, parent, folder, editable) in [
                ("root", "Root", "", true, true),
                ("existing", "existing.bin", "root", false, true),
                ("denied", "denied.bin", "root", false, false),
            ] {
                items.insert((account.into(), id.into()), CloudItem {
                    metadata: RemoteFile { entry: entry(id, name, parent, folder), revision: "etag-1".into(), can_edit: editable, can_add_children: editable },
                    bytes: if folder { vec![] } else { ORIGINAL.to_vec() },
                });
            }
        }
        Self { items: Mutex::new(items), accounts: AtomicUsize::new(0), reconnect_as: Mutex::new(None), revoked: AtomicBool::new(false), ids: AtomicUsize::new(0), offline: AtomicBool::new(false), fail_upload: AtomicBool::new(false), pause_upload: AtomicBool::new(false), pause_download: AtomicBool::new(false), partial_download: AtomicBool::new(false), ambiguous_success: AtomicBool::new(false), normalize_create_mime: AtomicBool::new(false), provide_checksum: AtomicBool::new(false), entered: tokio::sync::Notify::new(), release: tokio::sync::Notify::new(), download_entered: tokio::sync::Notify::new(), download_release: tokio::sync::Notify::new() }
    }
    fn item(&self, account: &str, id: &str) -> CloudItem {
        self.items.lock().unwrap().get(&(account.into(), id.into())).unwrap().clone()
    }
    fn named(&self, account: &str, name: &str) -> Vec<CloudItem> {
        self.items.lock().unwrap().iter().filter(|((owner, _), item)| owner == account && item.metadata.entry.name == name).map(|(_, item)| item.clone()).collect()
    }
    fn edit_remotely(&self, account: &str, id: &str, bytes: &[u8]) {
        let mut items = self.items.lock().unwrap();
        let item = items.get_mut(&(account.into(), id.into())).unwrap();
        item.bytes = bytes.to_vec();
        item.metadata.revision = "etag-external-edit".into();
        item.metadata.entry.version = Some("external-edit".into());
        item.metadata.entry.size = Some(bytes.len().to_string());
    }
}
#[async_trait]
impl Drive for Cloud {
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if self.inspect(credentials, folder).await?.entry.is_folder() { Ok(()) } else { Err(ProviderError::InvalidResponse) }
    }
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        let id = self.reconnect_as.lock().unwrap().take().unwrap_or_else(|| {
            if self.accounts.fetch_add(1, Ordering::SeqCst) == 0 { "alice".into() } else { "bob".into() }
        });
        self.revoked.store(false, Ordering::SeqCst);
        Ok((Identity { id: id.clone(), email: format!("{id}@example.test"), name: id.clone(), root_id: "root".into() }, Credentials { access_token: id.clone(), refresh_token: id }))
    }
    async fn refresh(&self, value: &Credentials) -> Result<Credentials, ProviderError> {
        if self.revoked.load(Ordering::SeqCst) { return Err(ProviderError::Unauthorized); }
        Ok(value.clone())
    }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> {
        if self.revoked.load(Ordering::SeqCst) { return Err(ProviderError::Unauthorized); }
        Ok("start".into())
    }
    async fn changes(&self, credentials: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        if self.revoked.load(Ordering::SeqCst) { return Err(ProviderError::Unauthorized); }
        if self.offline.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        let changes = self.items.lock().unwrap().iter().filter(|((owner, _), _)| owner == &credentials.access_token)
            .map(|(_, item)| MetadataChange { id: item.metadata.entry.id.clone(), entry: Some(item.metadata.entry.clone()), removed: false }).collect();
        Ok(ChangesPage { changes, next_page: None, new_start: Some("next".into()) })
    }
    async fn list(&self, credentials: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        if self.revoked.load(Ordering::SeqCst) { return Err(ProviderError::Unauthorized); }
        if self.offline.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        let entries = self.items.lock().unwrap().iter().filter(|((owner, _), item)| owner == &credentials.access_token && item.metadata.entry.parents.iter().any(|parent| parent == folder)).map(|(_, item)| item.metadata.entry.clone()).collect();
        Ok(Page { entries, next_page: None, incomplete: false })
    }
    async fn inspect(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        if self.revoked.load(Ordering::SeqCst) { return Err(ProviderError::Unauthorized); }
        if self.offline.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        self.items.lock().unwrap().get(&(credentials.access_token.clone(), id.into())).map(|item| item.metadata.clone()).ok_or(ProviderError::NotFound)
    }
    async fn shortcut_target(&self, credentials: &Credentials, shortcut: &Entry) -> Result<Entry, ProviderError> {
        let details = shortcut.shortcut.as_ref().ok_or(ProviderError::InvalidResponse)?;
        self.inspect(credentials, &details.target_id).await.map(|file| file.entry)
    }
    async fn reserve_id(&self, _: &Credentials) -> Result<String, ProviderError> {
        if self.revoked.load(Ordering::SeqCst) { return Err(ProviderError::Unauthorized); }
        if self.offline.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        Ok(format!("reserved-{}", self.ids.fetch_add(1, Ordering::SeqCst)))
    }
    async fn download(&self, credentials: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        if self.revoked.load(Ordering::SeqCst) { return Err(ProviderError::Unauthorized); }
        if self.offline.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        let bytes = self.items.lock().unwrap().get(&(credentials.access_token.clone(), entry.id.clone())).map(|item| item.bytes.clone()).ok_or(ProviderError::NotFound)?;
        if self.partial_download.swap(false, Ordering::SeqCst) {
            tokio::fs::write(destination, &bytes[..5]).await.map_err(|_| ProviderError::Unavailable)?;
            self.download_entered.notify_one();
            self.download_release.notified().await;
        }
        tokio::fs::write(destination, bytes).await.map_err(|_| ProviderError::Unavailable)?;
        if self.pause_download.swap(false, Ordering::SeqCst) {
            self.download_entered.notify_one();
            self.download_release.notified().await;
        }
        Ok(())
    }
    async fn upload(&self, credentials: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        if self.revoked.load(Ordering::SeqCst) { return Err(ProviderError::Unauthorized); }
        if self.offline.load(Ordering::SeqCst) || self.fail_upload.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        if self.pause_upload.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        let bytes = if request.entry.is_folder() { vec![] } else { tokio::fs::read(source).await.map_err(|_| ProviderError::Unavailable)? };
        let mut items = self.items.lock().unwrap();
        let key = (credentials.access_token.clone(), request.entry.id.clone());
        match (items.get(&key), request.expected_revision.as_deref()) {
            (Some(item), Some(revision)) if item.metadata.revision == revision && item.metadata.can_edit => {},
            (None, None) => {},
            (Some(item), _) if !item.metadata.can_edit => return Err(ProviderError::PermissionDenied("Owner forbids editing".into())),
            _ => return Err(ProviderError::Conflict),
        }
        if request.entry.parents.len() != 1 { return Err(ProviderError::InvalidResponse); }
        let parent = items.get(&(credentials.access_token.clone(), request.entry.parents[0].clone())).ok_or(ProviderError::NotFound)?;
        if !parent.metadata.entry.is_folder() || !parent.metadata.can_add_children { return Err(ProviderError::PermissionDenied("Cannot add children".into())); }
        let mut metadata = RemoteFile { entry: request.entry.clone(), revision: format!("etag-upload-{}", self.ids.fetch_add(1, Ordering::SeqCst)), can_edit: true, can_add_children: true };
        if request.expected_revision.is_none() && !request.entry.is_folder() && self.normalize_create_mime.load(Ordering::SeqCst) {
            metadata.entry.mime_type = "text/plain".into();
        }
        metadata.entry.version = Some(metadata.revision.clone());
        if !request.entry.is_folder() && self.provide_checksum.load(Ordering::SeqCst) {
            use sha2::{Digest, Sha256};
            metadata.entry.content_revision = Some(format!("{:x}", Sha256::digest(&bytes)));
        }
        metadata.entry.size = (!metadata.entry.is_folder()).then(|| bytes.len().to_string());
        items.insert(key, CloudItem { metadata: metadata.clone(), bytes });
        if self.ambiguous_success.swap(false, Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        Ok(metadata)
    }
}

fn fuse_enabled() -> bool {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() {
        eprintln!("SKIPPED real FUSE acceptance by explicit SYNCJETTY_SKIP_FUSE; not mount evidence");
        false
    } else { true }
}
fn open(database: &Path, cloud: &Arc<Cloud>) -> Engine {
    Engine::open(database, Dependencies { drive: cloud.clone(), credentials: Arc::new(Vault) }).unwrap()
}
async fn wait_for(engine: &Engine, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            if ready(&snapshot) { return snapshot; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("public state did not reach the expected outcome")
}
async fn mounted(engine: &Engine, account: &str) {
    wait_for(engine, |snapshot| {
        let account = snapshot.accounts.iter().find(|a| a.identity.id == account).unwrap();
        if let MountState::Failed(error) = &account.mount { panic!("real FUSE mount failed: {error}"); }
        account.mount == MountState::Mounted
    }).await;
}
async fn connect(engine: &Engine, account: &str, mount: &Path) {
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    support::settled(engine).await;
    engine.command(Command::Activate { account_id: account.into(), mount_path: mount.into(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    mounted(engine, account).await;
    engine.command(Command::Browse { account_id: account.into(), folder_id: "root".into(), more: false }).await.unwrap();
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
async fn synced(engine: &Engine, account: &str) -> Snapshot {
    wait_for(engine, |snapshot| {
        let a = snapshot.accounts.iter().find(|a| a.identity.id == account).unwrap();
        !a.uploads.is_empty() && a.uploads.iter().all(|u| u.state == UploadState::Uploaded)
    }).await
}
async fn retry(engine: &Engine, account: &str) {
    engine.command(Command::SyncNow { account_id: account.into() }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_save_survives_restart_and_only_completes_after_remote_confirmation() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let engine = open(&database, &cloud);
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    cloud.offline.store(true, Ordering::SeqCst);
    save(mount.join("existing.bin"), SAVED).await;
    assert_eq!(read(mount.join("existing.bin")).await, SAVED);
    let pending = engine.command(Command::Snapshot).await.unwrap();
    assert!(pending.accounts[0].uploads.iter().any(|u| u.entry_id == "existing" && u.state != UploadState::Uploaded));
    assert_eq!(cloud.item("alice", "existing").bytes, ORIGINAL);
    assert!(engine.shutdown().await);
    drop(engine);
    let restarted = open(&database, &cloud);
    let retained = restarted.command(Command::Snapshot).await.unwrap();
    assert!(retained.accounts[0].uploads.iter().any(|u| u.entry_id == "existing" && u.state != UploadState::Uploaded));
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted, "alice").await;
    assert_eq!(read(mount.join("existing.bin")).await, SAVED);
    cloud.offline.store(false, Ordering::SeqCst);
    retry(&restarted, "alice").await;
    synced(&restarted, "alice").await;
    assert_eq!(cloud.item("alice", "existing").bytes, SAVED);
    assert_eq!(cloud.item("bob", "existing").bytes, ORIGINAL);
    assert!(restarted.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nested_offline_creates_upload_to_the_correct_account_and_reserved_parent_identity() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let alice = temp.path().join("alice");
    let bob = temp.path().join("bob");
    connect(&engine, "alice", &alice).await;
    connect(&engine, "bob", &bob).await;
    cloud.offline.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let alice = alice.clone(); move || std::fs::create_dir(alice.join("Notes")).unwrap() }).await.unwrap();
    save(alice.join("Notes/nested.bin"), SAVED).await;
    save(bob.join("separate.bin"), b"bob's own bytes").await;
    assert_eq!(read(alice.join("Notes/nested.bin")).await, SAVED);
    let pending = engine.command(Command::Snapshot).await.unwrap();
    for a in &pending.accounts {
        assert!(a.uploads.iter().any(|u| u.entry_id.starts_with("local-") && u.state != UploadState::Uploaded));
    }
    cloud.offline.store(false, Ordering::SeqCst);
    retry(&engine, "alice").await;
    retry(&engine, "bob").await;
    synced(&engine, "alice").await;
    synced(&engine, "bob").await;
    let folders = cloud.named("alice", "Notes");
    assert_eq!(folders.len(), 1);
    assert_eq!(folders[0].metadata.entry.parents, ["root"]);
    let files = cloud.named("alice", "nested.bin");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].bytes, SAVED);
    assert_eq!(files[0].metadata.entry.parents, [folders[0].metadata.entry.id.clone()]);
    assert_eq!(cloud.named("bob", "separate.bin")[0].bytes, b"bob's own bytes");
    assert!(cloud.named("bob", "Notes").is_empty());
    assert!(cloud.named("alice", "separate.bin").is_empty());
    retry(&engine, "alice").await;
    synced(&engine, "alice").await;
    assert_eq!(cloud.named("alice", "nested.bin").len(), 1, "retry must not duplicate a create");
    assert_eq!(read(alice.join("Notes/nested.bin")).await, SAVED);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_after_offline_remote_edit_holds_persistent_conflict_without_blocking_safe_creates() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let engine = open(&database, &cloud);
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    cloud.edit_remotely("alice", "existing", b"remote author's newer bytes");
    save(mount.join("existing.bin"), SAVED).await;
    save(mount.join("safe.bin"), b"unrelated safe work").await;
    assert_eq!(read(mount.join("existing.bin")).await, SAVED);
    assert!(cloud.named("alice", "safe.bin").is_empty());
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    retry(&engine, "alice").await;
    wait_for(&engine, |s| s.accounts[0].conflicts.iter().any(|c| c.entry_id == "existing" && !c.reason.is_empty())).await;
    wait_for(&engine, |_| !cloud.named("alice", "safe.bin").is_empty()).await;
    assert_eq!(cloud.named("alice", "safe.bin")[0].bytes, b"unrelated safe work");
    assert_eq!(cloud.item("alice", "existing").bytes, b"remote author's newer bytes");
    assert_eq!(read(mount.join("existing.bin")).await, SAVED);
    assert!(engine.shutdown().await);
    drop(engine);
    let restarted = open(&database, &cloud);
    let snapshot = restarted.command(Command::Snapshot).await.unwrap();
    assert!(snapshot.accounts[0].conflicts.iter().any(|c| c.entry_id == "existing"));
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted, "alice").await;
    retry(&restarted, "alice").await;
    assert_eq!(read(mount.join("existing.bin")).await, SAVED);
    assert_eq!(cloud.item("alice", "existing").bytes, b"remote author's newer bytes");
    assert!(restarted.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failed_upload_keeps_local_bytes_pending_instead_of_claiming_cloud_completion() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    cloud.fail_upload.store(true, Ordering::SeqCst);
    save(mount.join("existing.bin"), SAVED).await;
    wait_for(&engine, |s| s.accounts[0].uploads.iter().any(|u| u.entry_id == "existing" && matches!(u.state, UploadState::Failed(_)))).await;
    assert_eq!(read(mount.join("existing.bin")).await, SAVED);
    assert_eq!(cloud.item("alice", "existing").bytes, ORIGINAL);
    cloud.fail_upload.store(false, Ordering::SeqCst);
    retry(&engine, "alice").await;
    synced(&engine, "alice").await;
    assert_eq!(cloud.item("alice", "existing").bytes, SAVED);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn save_during_an_active_upload_is_not_cleared_by_the_older_completion() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    cloud.pause_upload.store(true, Ordering::SeqCst);
    save(mount.join("existing.bin"), b"first generation").await;
    tokio::time::timeout(Duration::from_secs(3), cloud.entered.notified()).await.unwrap();
    let first = engine.command(Command::Snapshot).await.unwrap();
    let generation = first.accounts[0].uploads.iter().find(|u| u.entry_id == "existing").unwrap().generation;
    // This save must finish without waiting for the network request to return.
    let saving = tokio::time::timeout(Duration::from_secs(2), save(mount.join("existing.bin"), SAVED)).await;
    cloud.release.notify_one();
    saving.expect("local save blocked behind an in-flight network upload");
    let next = wait_for(&engine, |s| s.accounts[0].uploads.iter().any(|u| u.entry_id == "existing" && u.generation > generation)).await;
    assert!(next.accounts[0].conflicts.is_empty());
    synced(&engine, "alice").await;
    assert_eq!(read(mount.join("existing.bin")).await, SAVED);
    assert_eq!(cloud.item("alice", "existing").bytes, SAVED);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn known_permission_denial_and_symbolic_links_are_rejected_without_remote_mutation() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("denied.bin")).await, ORIGINAL);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || {
        let error = std::fs::write(mount.join("denied.bin"), b"must not save").unwrap_err();
        assert!(matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)));
        assert!(std::os::unix::fs::symlink("/etc/passwd", mount.join("link")).is_err());
        assert!(!mount.join("link").exists());
    }}).await.unwrap();
    assert_eq!(read(mount.join("denied.bin")).await, ORIGINAL);
    assert_eq!(cloud.item("alice", "denied").bytes, ORIGINAL);
    assert!(cloud.named("alice", "link").is_empty());
    assert!(engine.shutdown().await);
}

// Invoked only as a child test process by the crash acceptance below. The parent
// kills it after a real mounted save and fsync acknowledgement, never shutdown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn crash_writer_child() {
    let Some(directory) = std::env::var_os("SYNCJETTY_UPLOAD_CRASH_CHILD") else { return; };
    let directory = PathBuf::from(directory);
    let cloud = Arc::new(Cloud::new());
    let engine = open(&directory.join("state.sqlite"), &cloud);
    let mount = directory.join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    cloud.offline.store(true, Ordering::SeqCst);
    save(mount.join("existing.bin"), SAVED).await;
    save(mount.join("created.bin"), b"created before abrupt death\0\xff").await;
    assert_eq!(read(mount.join("created.bin")).await, b"created before abrupt death\0\xff");
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(snapshot.accounts[0].uploads.iter().any(|u| u.entry_id.starts_with("local-") && u.state != UploadState::Uploaded));
    std::fs::write(directory.join("save-acknowledged"), b"ready").unwrap();
    std::future::pending::<()>().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn acknowledged_existing_and_created_file_saves_survive_process_death() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "crash_writer_child", "--nocapture"])
        .env("SYNCJETTY_UPLOAD_CRASH_CHILD", temp.path())
        .spawn().unwrap();
    let ready = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if temp.path().join("save-acknowledged").exists() { return; }
            if let Some(status) = child.try_wait().unwrap() { panic!("crash writer exited before acknowledging saves: {status}"); }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await;
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success(), "the writer must die rather than shut down gracefully");
    // Restart must recover the disconnected approved mount itself, without
    // the harness masking it through a force/lazy unmount.
    ready.expect("child did not acknowledge its mounted saves");
    let cloud = Arc::new(Cloud::new());
    cloud.offline.store(true, Ordering::SeqCst);
    let restarted = open(&temp.path().join("state.sqlite"), &cloud);
    let snapshot = restarted.command(Command::Snapshot).await.unwrap();
    assert!(snapshot.accounts[0].uploads.iter().any(|u| u.entry_id == "existing" && u.state != UploadState::Uploaded));
    assert!(snapshot.accounts[0].uploads.iter().any(|u| u.entry_id.starts_with("local-") && u.state != UploadState::Uploaded));
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted, "alice").await;
    assert_eq!(read(temp.path().join("drive/existing.bin")).await, SAVED);
    assert_eq!(read(temp.path().join("drive/created.bin")).await, b"created before abrupt death\0\xff");
    assert_eq!(cloud.item("alice", "existing").bytes, ORIGINAL);
    assert!(restarted.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ambiguous_create_success_reconciles_reserved_identity_without_duplicate_files() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    cloud.normalize_create_mime.store(true, Ordering::SeqCst);
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    cloud.offline.store(true, Ordering::SeqCst);
    save(mount.join("ambiguous.bin"), SAVED).await;
    cloud.ambiguous_success.store(true, Ordering::SeqCst);
    cloud.offline.store(false, Ordering::SeqCst);
    retry(&engine, "alice").await;
    wait_for(&engine, |s| !cloud.named("alice", "ambiguous.bin").is_empty() && s.accounts[0].uploads.iter().any(|u| matches!(u.state, UploadState::Failed(_)))).await;
    let files = cloud.named("alice", "ambiguous.bin");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].bytes, SAVED);
    let reserved = files[0].metadata.entry.id.clone();
    assert_eq!(read(mount.join("ambiguous.bin")).await, SAVED);
    retry(&engine, "alice").await;
    synced(&engine, "alice").await;
    let confirmed = cloud.named("alice", "ambiguous.bin");
    assert_eq!(confirmed.len(), 1);
    assert_eq!(confirmed[0].metadata.entry.id, reserved);
    assert_eq!(confirmed[0].bytes, SAVED);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(snapshot.accounts[0].uploads[0].entry.mime_type, "text/plain");
    assert_eq!(snapshot.accounts[0].listings[0].entries.iter().find(|e| e.name == "ambiguous.bin").unwrap().mime_type, "text/plain");
    save(mount.join("ambiguous.bin"), b"second save").await;
    retry(&engine, "alice").await;
    synced(&engine, "alice").await;
    assert_eq!(cloud.named("alice", "ambiguous.bin")[0].bytes, b"second save");
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn normalized_create_mime_becomes_the_baseline_for_later_saves() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    cloud.normalize_create_mime.store(true, Ordering::SeqCst);
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    cloud.offline.store(true, Ordering::SeqCst);
    save(mount.join("normalized.txt"), SAVED).await;
    cloud.offline.store(false, Ordering::SeqCst);
    retry(&engine, "alice").await;
    let snapshot = synced(&engine, "alice").await;
    assert_eq!(snapshot.accounts[0].uploads[0].entry.mime_type, "text/plain");
    assert_eq!(snapshot.accounts[0].listings[0].entries.iter().find(|e| e.name == "normalized.txt").unwrap().mime_type, "text/plain");
    let id = cloud.named("alice", "normalized.txt")[0].metadata.entry.id.clone();
    save(mount.join("normalized.txt"), b"second save").await;
    retry(&engine, "alice").await;
    synced(&engine, "alice").await;
    let files = cloud.named("alice", "normalized.txt");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].metadata.entry.id, id);
    assert_eq!(files[0].bytes, b"second save");
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ambiguous_normalized_create_still_rejects_changed_bytes_and_native_conversion() {
    if !fuse_enabled() { return; }
    for native in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let cloud = Arc::new(Cloud::new());
        cloud.normalize_create_mime.store(true, Ordering::SeqCst);
        let engine = open(&temp.path().join("state.sqlite"), &cloud);
        let mount = temp.path().join("drive");
        connect(&engine, "alice", &mount).await;
        cloud.offline.store(true, Ordering::SeqCst);
        save(mount.join("ambiguous.txt"), SAVED).await;
        cloud.ambiguous_success.store(true, Ordering::SeqCst);
        cloud.offline.store(false, Ordering::SeqCst);
        retry(&engine, "alice").await;
        wait_for(&engine, |s| s.accounts[0].uploads.iter().any(|u| matches!(u.state, UploadState::Failed(_)))).await;
        let id = cloud.named("alice", "ambiguous.txt")[0].metadata.entry.id.clone();
        if native {
            cloud.items.lock().unwrap().get_mut(&("alice".into(), id)).unwrap().metadata.entry.mime_type = "application/vnd.google-apps.document".into();
        } else {
            cloud.edit_remotely("alice", &id, b"different cloud bytes");
        }
        retry(&engine, "alice").await;
        wait_for(&engine, |s| !s.accounts[0].conflicts.is_empty()).await;
        assert_eq!(read(mount.join("ambiguous.txt")).await, SAVED);
        assert_eq!(cloud.named("alice", "ambiguous.txt").len(), 1);
        assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn version_maturation_requires_the_same_tag_and_unchanged_baseline_metadata() {
    if !fuse_enabled() { return; }
    for change in ["version", "version-before-save", "tag", "name", "mime", "parents", "size", "modified"] {
        let temp = tempfile::tempdir().unwrap();
        let cloud = Arc::new(Cloud::new());
        cloud.normalize_create_mime.store(true, Ordering::SeqCst);
        cloud.provide_checksum.store(change == "version-before-save", Ordering::SeqCst);
        let engine = open(&temp.path().join("state.sqlite"), &cloud);
        let mount = temp.path().join("drive");
        connect(&engine, "alice", &mount).await;
        cloud.offline.store(true, Ordering::SeqCst);
        save(mount.join("maturing.txt"), SAVED).await;
        cloud.offline.store(false, Ordering::SeqCst);
        retry(&engine, "alice").await;
        synced(&engine, "alice").await;
        let id = cloud.named("alice", "maturing.txt")[0].metadata.entry.id.clone();
        cloud.offline.store(true, Ordering::SeqCst);
        if change != "version-before-save" { save(mount.join("maturing.txt"), b"next local save").await; }
        {
            let mut items = cloud.items.lock().unwrap();
            if change == "parents" {
                items.insert(("alice".into(), "other-parent".into()), CloudItem {
                    metadata: RemoteFile { entry: entry("other-parent", "Other folder", "root", true), revision: "etag-parent".into(), can_edit: true, can_add_children: true }, bytes: vec![],
                });
            }
            let item = items.get_mut(&("alice".into(), id.clone())).unwrap();
            item.metadata.entry.version = Some("matured-version".into());
            match change {
                "tag" => item.metadata.revision = "different-tag".into(),
                "name" => item.metadata.entry.name = "other.txt".into(),
                "mime" => item.metadata.entry.mime_type = "application/octet-stream".into(),
                "parents" => item.metadata.entry.parents = vec!["other-parent".into()],
                "size" => item.metadata.entry.size = Some("999".into()),
                "modified" => item.metadata.entry.modified_time = Some("later".into()),
                _ => {},
            }
        }
        if change == "version-before-save" {
            cloud.offline.store(false, Ordering::SeqCst);
            engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
            support::settled(&engine).await;
            engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
            save(mount.join("maturing.txt"), b"next local save").await;
            assert_eq!(read(mount.join("maturing.txt")).await, b"next local save");
            assert_eq!(cloud.item("alice", &id).bytes, SAVED);
            engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
        }
        cloud.offline.store(false, Ordering::SeqCst);
        if change == "version" {
            engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
            support::settled(&engine).await;
            assert!(engine.command(Command::Snapshot).await.unwrap().accounts[0].conflicts.is_empty());
        }
        retry(&engine, "alice").await;
        if change == "version" || change == "version-before-save" {
            synced(&engine, "alice").await;
            assert_eq!(cloud.item("alice", &id).bytes, b"next local save");
        } else {
            wait_for(&engine, |s| !s.accounts[0].conflicts.is_empty()).await;
            assert_eq!(cloud.item("alice", &id).bytes, SAVED);
        }
        assert_eq!(read(mount.join("maturing.txt")).await, b"next local save");
        assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_edit_between_inspection_and_upload_is_not_overwritten() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    cloud.pause_upload.store(true, Ordering::SeqCst);
    save(mount.join("existing.bin"), SAVED).await;
    tokio::time::timeout(Duration::from_secs(3), cloud.entered.notified()).await.unwrap();
    cloud.edit_remotely("alice", "existing", b"remote edit during request");
    cloud.release.notify_one();
    wait_for(&engine, |s| s.accounts[0].conflicts.iter().any(|c| c.entry_id == "existing")).await;
    assert_eq!(cloud.item("alice", "existing").bytes, b"remote edit during request");
    assert_eq!(read(mount.join("existing.bin")).await, SAVED);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn saving_a_shared_remote_id_changes_only_the_selected_accounts_pending_state_and_bytes() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let alice = temp.path().join("alice");
    let bob = temp.path().join("bob");
    connect(&engine, "alice", &alice).await;
    connect(&engine, "bob", &bob).await;
    assert_eq!(read(alice.join("existing.bin")).await, ORIGINAL);
    assert_eq!(read(bob.join("existing.bin")).await, ORIGINAL);
    cloud.offline.store(true, Ordering::SeqCst);
    save(bob.join("existing.bin"), SAVED).await;
    let pending = engine.command(Command::Snapshot).await.unwrap();
    let alice_state = pending.accounts.iter().find(|a| a.identity.id == "alice").unwrap();
    let bob_state = pending.accounts.iter().find(|a| a.identity.id == "bob").unwrap();
    assert!(alice_state.uploads.is_empty(), "Bob's save must not create Alice's pending work");
    assert!(bob_state.uploads.iter().any(|u| u.entry_id == "existing" && u.state != UploadState::Uploaded));
    let alice_entry = alice_state.listings.iter().flat_map(|l| &l.entries).find(|e| e.id == "existing").unwrap();
    let bob_entry = bob_state.listings.iter().flat_map(|l| &l.entries).find(|e| e.id == "existing").unwrap();
    assert_eq!(alice_entry.size, Some(ORIGINAL.len().to_string()));
    assert_eq!(bob_entry.size, Some(SAVED.len().to_string()));
    assert_eq!(read(alice.join("existing.bin")).await, ORIGINAL);
    assert_eq!(read(bob.join("existing.bin")).await, SAVED);
    cloud.offline.store(false, Ordering::SeqCst);
    retry(&engine, "bob").await;
    synced(&engine, "bob").await;
    assert_eq!(cloud.item("alice", "existing").bytes, ORIGINAL);
    assert_eq!(cloud.item("bob", "existing").bytes, SAVED);
    assert_eq!(read(alice.join("existing.bin")).await, ORIGINAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refreshed_remote_bytes_replace_clean_uploaded_contents_and_become_the_next_edit_baseline() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    save(mount.join("existing.bin"), SAVED).await;
    synced(&engine, "alice").await;
    assert_eq!(cloud.item("alice", "existing").bytes, SAVED);
    cloud.edit_remotely("alice", "existing", b"remote change after completed upload");
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
    support::settled(&engine).await;
    assert_eq!(read(mount.join("existing.bin")).await, b"remote change after completed upload");
    save(mount.join("existing.bin"), b"new local edit against refreshed remote state").await;
    wait_for(&engine, |s| s.accounts[0].uploads.iter().all(|u| u.state == UploadState::Uploaded)
        && cloud.item("alice", "existing").bytes == b"new local edit against refreshed remote state").await;
    assert!(engine.command(Command::Snapshot).await.unwrap().accounts[0].conflicts.is_empty());
    assert_eq!(read(mount.join("existing.bin")).await, b"new local edit against refreshed remote state");
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refreshed_permission_denial_rejects_edits_even_when_an_older_upload_completed() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    save(mount.join("existing.bin"), SAVED).await;
    synced(&engine, "alice").await;
    cloud.edit_remotely("alice", "existing", b"owner published read-only replacement");
    cloud.items.lock().unwrap().get_mut(&("alice".into(), "existing".into())).unwrap().metadata.can_edit = false;
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
    support::settled(&engine).await;
    assert_eq!(read(mount.join("existing.bin")).await, b"owner published read-only replacement");
    tokio::task::spawn_blocking({ let path = mount.join("existing.bin"); move || {
        let error = std::fs::write(path, b"forbidden edit after upload").unwrap_err();
        assert!(matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)));
    }}).await.unwrap();
    assert_eq!(read(mount.join("existing.bin")).await, b"owner published read-only replacement");
    assert_eq!(cloud.item("alice", "existing").bytes, b"owner published read-only replacement");
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(snapshot.accounts[0].uploads.iter().all(|u| u.state == UploadState::Uploaded));
    assert!(snapshot.accounts[0].conflicts.is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn held_duplicate_remote_names_cannot_be_reused_by_local_creates() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    {
        let mut items = cloud.items.lock().unwrap();
        for (id, bytes) in [("duplicate-one", b"first owner's bytes".as_slice()), ("duplicate-two", b"second owner's bytes".as_slice())] {
            let mut metadata = RemoteFile { entry: entry(id, "duplicate.bin", "root", false), revision: "etag-duplicate".into(), can_edit: true, can_add_children: true };
            metadata.entry.size = Some(bytes.len().to_string());
            items.insert(("alice".into(), id.into()), CloudItem { metadata, bytes: bytes.to_vec() });
        }
    }
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
    let discovered = support::settled(&engine).await;
    let listing = discovered.accounts[0].listings.iter().find(|l| l.entries.iter().any(|e| e.id == "duplicate-one")).unwrap();
    let duplicates = listing.entries.iter().filter(|e| e.name == "duplicate.bin").collect::<Vec<_>>();
    assert_eq!(duplicates.len(), 2);
    assert!(duplicates.iter().all(|entry| listing.hold_reason(entry).is_some()));
    tokio::task::spawn_blocking({ let path = mount.join("duplicate.bin"); move || {
        let error = std::fs::OpenOptions::new().write(true).create_new(true).open(path).unwrap_err();
        assert!(matches!(error.raw_os_error(), Some(libc::EEXIST) | Some(libc::EACCES) | Some(libc::EPERM)), "held name must be refused: {error}");
    }}).await.unwrap();
    let refused = engine.command(Command::Snapshot).await.unwrap();
    assert!(refused.accounts[0].uploads.is_empty(), "a refused create must not queue an upload");
    let remote_duplicates = cloud.named("alice", "duplicate.bin");
    assert_eq!(remote_duplicates.len(), 2);
    assert_eq!(cloud.item("alice", "duplicate-one").bytes, b"first owner's bytes");
    assert_eq!(cloud.item("alice", "duplicate-two").bytes, b"second owner's bytes");
    save(mount.join("unique.bin"), SAVED).await;
    synced(&engine, "alice").await;
    assert_eq!(read(mount.join("unique.bin")).await, SAVED);
    let unique = cloud.named("alice", "unique.bin");
    assert_eq!(unique.len(), 1);
    assert_eq!(unique[0].bytes, SAVED);
    assert_eq!(cloud.named("alice", "duplicate.bin").len(), 2);
    assert_eq!(cloud.item("alice", "duplicate-one").bytes, b"first owner's bytes");
    assert_eq!(cloud.item("alice", "duplicate-two").bytes, b"second owner's bytes");
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shortcuts_to_uploaded_local_files_share_pending_bytes_and_writes() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    save(mount.join("created.bin"), SAVED).await;
    synced(&engine, "alice").await;
    // Upload completion no longer waits for the account metadata check.
    support::settled(&engine).await;
    let target = cloud.named("alice", "created.bin")[0].metadata.entry.clone();
    let mut link = entry("created-link", "created-link", "root", false);
    link.mime_type = "application/vnd.google-apps.shortcut".into();
    link.shortcut = Some(ShortcutDetails { target_id: target.id.clone(), target_mime_type: target.mime_type.clone(), target_resource_key: None });
    cloud.items.lock().unwrap().insert(("alice".into(), link.id.clone()), CloudItem {
        metadata: RemoteFile { entry: link, revision: "shortcut-etag".into(), can_edit: true, can_add_children: false }, bytes: vec![],
    });
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
    support::settled(&engine).await;
    assert_eq!(read(mount.join("created-link")).await, SAVED);
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    {
        let mut items = cloud.items.lock().unwrap();
        let item = items.get_mut(&("alice".into(), target.id.clone())).unwrap();
        item.metadata.entry.access = Some(EntryAccess { shared_with_me: false, owners: vec![], can_edit: false, can_add_children: false });
        item.metadata.can_edit = false;
    }
    engine.command(Command::ResolveShortcut { account_id: "alice".into(), entry_id: "created-link".into() }).await.unwrap();
    let denied = tokio::task::spawn_blocking({ let path = mount.join("created-link"); move || std::fs::OpenOptions::new().write(true).open(path).err().expect("observed read-only target must reject writes") }).await.unwrap();
    assert_eq!(denied.raw_os_error(), Some(libc::EACCES));
    assert_eq!(read(mount.join("created.bin")).await, SAVED);
    {
        let mut items = cloud.items.lock().unwrap();
        let item = items.get_mut(&("alice".into(), target.id.clone())).unwrap();
        item.metadata.entry.access = Some(EntryAccess { shared_with_me: false, owners: vec![], can_edit: true, can_add_children: true });
        item.metadata.can_edit = true;
    }
    engine.command(Command::ResolveShortcut { account_id: "alice".into(), entry_id: "created-link".into() }).await.unwrap();
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    save(mount.join("created.bin"), b"pending direct save").await;
    assert_eq!(read(mount.join("created-link")).await, b"pending direct save");
    save(mount.join("created-link"), b"pending shortcut save").await;
    assert_eq!(read(mount.join("created.bin")).await, b"pending shortcut save");
    assert_eq!(cloud.item("alice", &target.id).bytes, SAVED);
    engine.command(Command::PinShortcut { account_id: "alice".into(), entry_id: "created-link".into(), pinned: true }).await.unwrap();
    let snapshot = wait_for(&engine, |snapshot| snapshot.accounts[0].pins.iter().any(|pin| pin.entry_id == "created-link" && matches!(pin.state, PinState::Available { bytes: 21 }))).await;
    assert_eq!(read(mount.join("created-link")).await, b"pending shortcut save");
    assert_eq!(snapshot.accounts[0].uploads.iter().filter(|upload| upload.remote_id.as_deref() == Some(target.id.as_str())).count(), 1);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uploaded_local_folder_and_file_aliases_keep_their_remote_identities_after_refresh() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    cloud.offline.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let path = mount.join("Notes"); move || std::fs::create_dir(path).unwrap() }).await.unwrap();
    save(mount.join("Notes/created.bin"), SAVED).await;
    cloud.offline.store(false, Ordering::SeqCst);
    retry(&engine, "alice").await;
    let uploaded = synced(&engine, "alice").await;
    let folder_alias = uploaded.accounts[0].listings.iter().flat_map(|listing| &listing.entries).find(|entry| entry.name == "Notes").unwrap().id.clone();
    let file_alias = uploaded.accounts[0].listings.iter().find(|listing| listing.folder_id == folder_alias).unwrap().entries.iter().find(|entry| entry.name == "created.bin").unwrap().id.clone();
    assert!(folder_alias.starts_with("local-"));
    assert!(file_alias.starts_with("local-"));
    let folders = cloud.named("alice", "Notes");
    let files = cloud.named("alice", "created.bin");
    assert_eq!(folders.len(), 1);
    assert_eq!(files.len(), 1);
    let remote_folder = folders[0].metadata.entry.id.clone();
    let remote_file = files[0].metadata.entry.id.clone();
    assert_ne!(remote_folder, folder_alias);
    assert_ne!(remote_file, file_alias);
    assert_eq!(files[0].metadata.entry.parents, [remote_folder.clone()]);
    assert_eq!(files[0].bytes, SAVED);

    // A later create must authorize and upload against the folder's remote ID,
    // even though applications continue to address the mounted local alias.
    save(mount.join("Notes/later.bin"), b"created after folder upload").await;
    synced(&engine, "alice").await;
    let later = cloud.named("alice", "later.bin");
    assert_eq!(later.len(), 1);
    assert_eq!(later[0].metadata.entry.parents, [remote_folder.clone()]);
    assert_eq!(later[0].bytes, b"created after folder upload");

    // A remote-only child makes a Browse that accidentally lists local-* fail
    // observably rather than merely retaining already-known uploaded children.
    {
        let bytes = b"discovered from the uploaded folder";
        let mut metadata = RemoteFile { entry: entry("remote-child", "remote.bin", &remote_folder, false), revision: "etag-remote-child".into(), can_edit: true, can_add_children: true };
        metadata.entry.size = Some(bytes.len().to_string());
        cloud.items.lock().unwrap().insert(("alice".into(), "remote-child".into()), CloudItem { metadata, bytes: bytes.to_vec() });
    }
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: folder_alias.clone(), more: false }).await.unwrap();
    let discovered = support::settled(&engine).await;
    let listing = discovered.accounts[0].listings.iter().find(|listing| listing.folder_id == folder_alias).unwrap();
    assert_eq!(listing.state, Discovery::Complete);
    assert_eq!(listing.entries.iter().filter(|entry| entry.name == "created.bin").count(), 1);
    assert_eq!(listing.entries.iter().find(|entry| entry.name == "created.bin").unwrap().id, file_alias);
    assert_eq!(listing.entries.iter().find(|entry| entry.name == "remote.bin").unwrap().parents, [folder_alias.clone()]);
    assert_eq!(read(mount.join("Notes/remote.bin")).await, b"discovered from the uploaded folder");

    cloud.edit_remotely("alice", &remote_file, b"new cloud bytes for the originally created file");
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: folder_alias.clone(), more: false }).await.unwrap();
    support::settled(&engine).await;
    assert_eq!(read(mount.join("Notes/created.bin")).await, b"new cloud bytes for the originally created file");
    save(mount.join("Notes/created.bin"), b"local edit after created file refresh").await;
    synced(&engine, "alice").await;
    let edited = cloud.named("alice", "created.bin");
    assert_eq!(edited.len(), 1, "editing the mounted alias must update, not recreate, its remote file");
    assert_eq!(edited[0].metadata.entry.id, remote_file);
    assert_eq!(edited[0].metadata.entry.parents, [remote_folder.clone()]);
    assert_eq!(edited[0].bytes, b"local edit after created file refresh");
    assert_eq!(read(mount.join("Notes/created.bin")).await, b"local edit after created file refresh");
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(snapshot.accounts[0].conflicts.is_empty());
    let listing = snapshot.accounts[0].listings.iter().find(|listing| listing.folder_id == folder_alias).unwrap();
    let created = listing.entries.iter().find(|entry| entry.name == "created.bin").unwrap();
    assert_eq!(created.id, file_alias);
    assert_eq!(created.parents, [folder_alias]);
    assert_eq!(cloud.named("alice", "Notes").len(), 1);
    assert!(cloud.named("bob", "Notes").is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn permission_inspection_of_a_newer_version_cannot_authorize_overwriting_it_with_downloaded_old_bytes() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    cloud.pause_download.store(true, Ordering::SeqCst);
    let reading = tokio::spawn(read(mount.join("existing.bin")));
    tokio::time::timeout(Duration::from_secs(3), cloud.download_entered.notified()).await.unwrap();
    // The read has downloaded v1, but its following permission inspection sees
    // v2. That inspection must not attach v2's upload precondition to v1 bytes.
    cloud.edit_remotely("alice", "existing", b"v2 published while v1 was downloading");
    cloud.download_release.notify_one();
    assert_eq!(reading.await.unwrap(), ORIGINAL);
    let attempted_bytes = b"local edit based on downloaded v1";
    let result = tokio::task::spawn_blocking({ let path = mount.join("existing.bin"); move || -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(path)?;
        file.write_all(attempted_bytes)?;
        file.sync_all()
    }}).await.unwrap();
    match result {
        Ok(()) => {
            let held = wait_for(&engine, |snapshot| snapshot.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "existing")).await;
            assert!(held.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && upload.state != UploadState::Uploaded));
            assert_eq!(read(mount.join("existing.bin")).await, attempted_bytes);
        }
        Err(error) => {
            assert_eq!(error.raw_os_error(), Some(libc::EBUSY), "unreviewed newer bytes must be held clearly: {error}");
            assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
            assert!(engine.command(Command::Snapshot).await.unwrap().accounts[0].uploads.is_empty(), "a refused edit must not claim an uploaded save");
        }
    }
    assert_eq!(cloud.item("alice", "existing").bytes, b"v2 published while v1 was downloading");
    assert_eq!(cloud.item("alice", "existing").metadata.entry.version.as_deref(), Some("external-edit"));
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upload_permission_denial_blocks_new_opens_and_existing_handle_writes_without_losing_the_accepted_save() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    cloud.offline.store(true, Ordering::SeqCst);
    save(mount.join("existing.bin"), SAVED).await;
    let mut already_open = tokio::task::spawn_blocking({ let path = mount.join("existing.bin"); move || std::fs::OpenOptions::new().write(true).open(path).unwrap() }).await.unwrap();
    assert_eq!(read(mount.join("existing.bin")).await, SAVED);
    cloud.items.lock().unwrap().get_mut(&("alice".into(), "existing".into())).unwrap().metadata.can_edit = false;
    cloud.offline.store(false, Ordering::SeqCst);
    retry(&engine, "alice").await;
    let denied = wait_for(&engine, |snapshot| snapshot.accounts[0].remote_files.iter().any(|remote| remote.entry.id == "existing" && !remote.can_edit)
        && snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == "existing" && matches!(upload.state, UploadState::Failed(_)))).await;
    let generation = denied.accounts[0].uploads.iter().find(|upload| upload.entry_id == "existing").unwrap().generation;
    tokio::task::spawn_blocking({ let path = mount.join("existing.bin"); move || {
        let error = std::fs::OpenOptions::new().write(true).truncate(true).open(path).unwrap_err();
        assert!(matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)), "known denied open must be refused before truncation: {error}");
    }}).await.unwrap();
    tokio::task::spawn_blocking(move || {
        let error = already_open.write_all(b"forbidden later overwrite").unwrap_err();
        assert!(matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)), "known denied write must be refused even on an older handle: {error}");
    }).await.unwrap();
    assert_eq!(read(mount.join("existing.bin")).await, SAVED);
    assert_eq!(cloud.item("alice", "existing").bytes, ORIGINAL);
    let retained = engine.command(Command::Snapshot).await.unwrap();
    let upload = retained.accounts[0].uploads.iter().find(|upload| upload.entry_id == "existing").unwrap();
    assert_eq!(upload.generation, generation, "refused operations must not mutate the accepted local generation");
    assert!(matches!(upload.state, UploadState::Failed(_)));
    assert!(retained.accounts[0].conflicts.is_empty());
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn denied_new_upload_preserves_accepted_bytes_and_blocks_file_and_parent_writes_across_restart() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let engine = open(&database, &cloud);
    connect(&engine, "alice", &mount).await;
    cloud.offline.store(true, Ordering::SeqCst);
    save(mount.join("new.bin"), SAVED).await;
    let mut already_open = tokio::task::spawn_blocking({ let path = mount.join("new.bin"); move || std::fs::OpenOptions::new().write(true).open(path).unwrap() }).await.unwrap();
    assert_eq!(read(mount.join("new.bin")).await, SAVED);
    assert!(cloud.named("alice", "new.bin").is_empty());

    // The target has no remote baseline or metadata yet. Revoke only the
    // parent's add-children permission after the create upload has begun.
    cloud.pause_upload.store(true, Ordering::SeqCst);
    cloud.offline.store(false, Ordering::SeqCst);
    retry(&engine, "alice").await;
    tokio::time::timeout(Duration::from_secs(3), cloud.entered.notified()).await.unwrap();
    cloud.items.lock().unwrap().get_mut(&("alice".into(), "root".into())).unwrap().metadata.can_add_children = false;
    cloud.release.notify_one();
    let denied = wait_for(&engine, |snapshot| snapshot.accounts[0].uploads.iter().any(|upload| matches!(&upload.state, UploadState::Failed(reason) if reason.contains("Permission denied")))).await;
    assert_eq!(denied.accounts[0].uploads.len(), 1);
    let entry_id = denied.accounts[0].uploads[0].entry_id.clone();
    let generation = denied.accounts[0].uploads[0].generation;
    assert!(entry_id.starts_with("local-"));
    assert!(denied.accounts[0].uploads[0].baseline.is_none());
    cloud.offline.store(true, Ordering::SeqCst);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || {
        let error = std::fs::OpenOptions::new().write(true).truncate(true).open(mount.join("new.bin")).unwrap_err();
        assert!(matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)), "denied create target must reject a new truncating open: {error}");
        let error = already_open.write_all(b"must not replace the accepted new file").unwrap_err();
        assert!(matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)), "denied create target must reject an older handle's write: {error}");
        let error = std::fs::OpenOptions::new().write(true).create_new(true).open(mount.join("sibling.bin")).unwrap_err();
        assert!(matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)), "denied parent must reject sibling creation: {error}");
        assert!(!mount.join("sibling.bin").exists());
    }}).await.unwrap();
    assert_eq!(read(mount.join("new.bin")).await, SAVED);
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(retained.accounts[0].uploads.len(), 1, "refused sibling creation must not queue work");
    assert_eq!(retained.accounts[0].uploads[0].generation, generation);
    assert_ne!(retained.accounts[0].uploads[0].state, UploadState::Uploaded);
    assert!(retained.accounts[0].conflicts.is_empty());
    assert!(engine.shutdown().await);
    drop(engine);

    // Stay offline so refusal after restart must come from the persisted denial,
    // not a fresh provider inspection of the parent or nonexistent target.
    let restarted = open(&database, &cloud);
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted, "alice").await;
    assert_eq!(read(mount.join("new.bin")).await, SAVED);
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || {
        let error = std::fs::OpenOptions::new().write(true).truncate(true).open(mount.join("new.bin")).unwrap_err();
        assert!(matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)), "target denial must survive restart offline: {error}");
        let error = std::fs::OpenOptions::new().write(true).create_new(true).open(mount.join("sibling-after-restart.bin")).unwrap_err();
        assert!(matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM)), "parent denial must survive restart offline: {error}");
        assert!(!mount.join("sibling-after-restart.bin").exists());
    }}).await.unwrap();
    assert_eq!(read(mount.join("new.bin")).await, SAVED);
    let retained = restarted.command(Command::Snapshot).await.unwrap();
    assert_eq!(retained.accounts[0].uploads.len(), 1);
    assert_eq!(retained.accounts[0].uploads[0].entry_id, entry_id);
    assert_eq!(retained.accounts[0].uploads[0].generation, generation);
    assert_ne!(retained.accounts[0].uploads[0].state, UploadState::Uploaded);
    assert!(retained.accounts[0].conflicts.is_empty());
    for name in ["new.bin", "sibling.bin", "sibling-after-restart.bin"] {
        assert!(cloud.named("alice", name).is_empty(), "denied create must not appear remotely: {name}");
    }

    // A retry may recover the accepted create only after the provider confirms
    // that its real parent permits new children again.
    cloud.items.lock().unwrap().get_mut(&("alice".into(), "root".into())).unwrap().metadata.can_add_children = true;
    cloud.offline.store(false, Ordering::SeqCst);
    retry(&restarted, "alice").await;
    let recovered = synced(&restarted, "alice").await;
    assert_eq!(recovered.accounts[0].uploads.len(), 1);
    assert_eq!(recovered.accounts[0].uploads[0].entry_id, entry_id);
    assert_eq!(recovered.accounts[0].uploads[0].generation, generation);
    let created = cloud.named("alice", "new.bin");
    assert_eq!(created.len(), 1, "permission recovery must upload the original pending create once");
    assert_eq!(created[0].metadata.entry.parents, ["root"]);
    assert_eq!(created[0].bytes, SAVED);
    assert_eq!(read(mount.join("new.bin")).await, SAVED);
    save(mount.join("sibling-after-restart.bin"), b"new sibling after verified permission recovery").await;
    let completed = synced(&restarted, "alice").await;
    let siblings = cloud.named("alice", "sibling-after-restart.bin");
    assert_eq!(siblings.len(), 1);
    assert_eq!(siblings[0].metadata.entry.parents, ["root"]);
    assert_eq!(siblings[0].bytes, b"new sibling after verified permission recovery");
    assert_eq!(read(mount.join("sibling-after-restart.bin")).await, b"new sibling after verified permission recovery");
    assert_eq!(cloud.named("alice", "new.bin").len(), 1);
    assert!(cloud.named("alice", "sibling.bin").is_empty());
    assert!(completed.accounts[0].conflicts.is_empty());
    assert!(restarted.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn explicit_offline_mode_is_account_scoped_and_retains_cached_directories_and_nested_saves() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let database = temp.path().join("state.sqlite");
    let alice = temp.path().join("alice");
    let bob = temp.path().join("bob");
    let engine = open(&database, &cloud);
    connect(&engine, "alice", &alice).await;
    connect(&engine, "bob", &bob).await;
    assert_eq!(read(alice.join("existing.bin")).await, ORIGINAL);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
    tokio::task::spawn_blocking({ let alice = alice.clone(); move || {
        let names: Vec<_> = std::fs::read_dir(&alice).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(names.iter().any(|name| name == "existing.bin"));
        assert!(names.iter().any(|name| name == "denied.bin"));
        std::fs::create_dir(alice.join("Notes")).unwrap();
        std::fs::create_dir(alice.join("Notes/Nested")).unwrap();
    }}).await.unwrap();
    let error = tokio::time::timeout(Duration::from_secs(1), tokio::task::spawn_blocking({
        let path = alice.join("denied.bin"); move || std::fs::read(path).unwrap_err()
    })).await.expect("offline uncached read waited for a provider").unwrap();
    assert_eq!(error.raw_os_error(), Some(libc::ENETDOWN));
    save(alice.join("existing.bin"), SAVED).await;
    save(alice.join("Notes/Nested/created.bin"), b"nested offline bytes\0\xff").await;
    save(bob.join("online.bin"), b"bob stays online").await;
    synced(&engine, "bob").await;
    assert_eq!(cloud.named("bob", "online.bin")[0].bytes, b"bob stays online");
    assert_eq!(cloud.item("alice", "existing").bytes, ORIGINAL);
    assert!(cloud.named("alice", "Notes").is_empty());
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(snapshot.accounts.iter().find(|a| a.identity.id == "alice").unwrap().work_offline);
    assert!(!snapshot.accounts.iter().find(|a| a.identity.id == "bob").unwrap().work_offline);
    assert!(engine.shutdown().await);
    drop(engine);
    let restarted = open(&database, &cloud);
    let snapshot = restarted.command(Command::Snapshot).await.unwrap();
    let account = snapshot.accounts.iter().find(|a| a.identity.id == "alice").unwrap();
    assert!(account.work_offline);
    assert!(account.uploads.iter().any(|u| u.entry_id == "existing" && u.state != UploadState::Uploaded));
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted, "alice").await;
    assert_eq!(read(alice.join("existing.bin")).await, SAVED);
    assert_eq!(read(alice.join("Notes/Nested/created.bin")).await, b"nested offline bytes\0\xff");
    assert!(cloud.named("alice", "Notes").is_empty());
    restarted.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    retry(&restarted, "alice").await;
    synced(&restarted, "alice").await;
    assert_eq!(cloud.item("alice", "existing").bytes, SAVED);
    let notes = cloud.named("alice", "Notes");
    let nested = cloud.named("alice", "Nested");
    let files = cloud.named("alice", "created.bin");
    assert_eq!((notes.len(), nested.len(), files.len()), (1, 1, 1));
    assert_eq!(nested[0].metadata.entry.parents, [notes[0].metadata.entry.id.clone()]);
    assert_eq!(files[0].metadata.entry.parents, [nested[0].metadata.entry.id.clone()]);
    assert_eq!(files[0].bytes, b"nested offline bytes\0\xff");
    assert!(cloud.named("bob", "Notes").is_empty());
    assert!(restarted.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoked_authorization_pauses_pending_saves_until_explicit_same_account_reconnect() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    let mount = temp.path().join("drive");
    connect(&engine, "alice", &mount).await;
    assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    save(mount.join("existing.bin"), SAVED).await;
    save(mount.join("pending.bin"), b"pending authorization\0\xff").await;
    cloud.revoked.store(true, Ordering::SeqCst);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    wait_for(&engine, |s| s.accounts[0].needs_reconnect).await;
    assert_eq!(read(mount.join("existing.bin")).await, SAVED);
    assert_eq!(read(mount.join("pending.bin")).await, b"pending authorization\0\xff");
    assert_eq!(cloud.item("alice", "existing").bytes, ORIGINAL);
    assert!(cloud.named("alice", "pending.bin").is_empty());
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(snapshot.accounts[0].uploads.iter().all(|u| u.state != UploadState::Uploaded));
    *cloud.reconnect_as.lock().unwrap() = Some("alice".into());
    engine.command(Command::Connect { reconnect: Some("alice".into()) }).await.unwrap();
    support::settled(&engine).await;
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(snapshot.accounts.len(), 1);
    assert_eq!(snapshot.accounts[0].identity.id, "alice");
    assert!(!snapshot.accounts[0].needs_reconnect);
    retry(&engine, "alice").await;
    synced(&engine, "alice").await;
    assert_eq!(cloud.item("alice", "existing").bytes, SAVED);
    assert_eq!(cloud.named("alice", "pending.bin").len(), 1);
    assert_eq!(cloud.named("alice", "pending.bin")[0].bytes, b"pending authorization\0\xff");
    assert_eq!(cloud.item("bob", "existing").bytes, ORIGINAL);
    assert!(cloud.named("bob", "pending.bin").is_empty());
    assert!(engine.shutdown().await);
}

// The provider signals only after writing a partial download or entering upload.
// The parent kills this process at that boundary, without Engine::shutdown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_transfer_child() {
    let Some(directory) = std::env::var_os("SYNCJETTY_TRANSFER_CRASH_CHILD") else { return; };
    let directory = PathBuf::from(directory);
    let cloud = Arc::new(Cloud::new());
    let engine = open(&directory.join("state.sqlite"), &cloud);
    let mount = directory.join("drive");
    connect(&engine, "alice", &mount).await;
    if std::env::var("SYNCJETTY_TRANSFER_KIND").unwrap() == "download" {
        cloud.partial_download.store(true, Ordering::SeqCst);
        engine.command(Command::Open { account_id: "alice".into(), entry_id: "existing".into() }).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), cloud.download_entered.notified()).await.unwrap();
    } else {
        assert_eq!(read(mount.join("existing.bin")).await, ORIGINAL);
        cloud.pause_upload.store(true, Ordering::SeqCst);
        save(mount.join("existing.bin"), SAVED).await;
        tokio::time::timeout(Duration::from_secs(3), cloud.entered.notified()).await.unwrap();
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        assert!(snapshot.accounts[0].uploads.iter().any(|u| u.entry_id == "existing" && u.state != UploadState::Uploaded));
    }
    std::fs::write(directory.join("transfer-entered"), b"ready").unwrap();
    std::future::pending::<()>().await;
}

async fn kill_during_transfer(directory: &Path, kind: &str) {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "interrupted_transfer_child", "--nocapture"])
        .env("SYNCJETTY_TRANSFER_CRASH_CHILD", directory)
        .env("SYNCJETTY_TRANSFER_KIND", kind)
        .spawn().unwrap();
    let ready = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if directory.join("transfer-entered").exists() { return; }
            if let Some(status) = child.try_wait().unwrap() { panic!("transfer child exited before interruption: {status}"); }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await;
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    ready.expect("child did not enter its controlled transfer");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn partial_download_is_not_readable_offline_after_process_death_and_can_be_downloaded_again() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    kill_during_transfer(temp.path(), "download").await;
    let cloud = Arc::new(Cloud::new());
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    let path = temp.path().join("drive/existing.bin");
    let error = tokio::time::timeout(Duration::from_secs(1), tokio::task::spawn_blocking({
        let path = path.clone(); move || std::fs::read(path).unwrap_err()
    })).await.expect("partial download was not rejected promptly offline").unwrap();
    assert_eq!(error.raw_os_error(), Some(libc::ENETDOWN));
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    assert_eq!(read(path).await, ORIGINAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn active_upload_process_death_retains_exact_acknowledged_bytes_and_resumes_safely() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap();
    kill_during_transfer(temp.path(), "upload").await;
    let cloud = Arc::new(Cloud::new());
    cloud.offline.store(true, Ordering::SeqCst);
    let engine = open(&temp.path().join("state.sqlite"), &cloud);
    engine.resume_mounts().await.unwrap();
    mounted(&engine, "alice").await;
    assert_eq!(read(temp.path().join("drive/existing.bin")).await, SAVED);
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(snapshot.accounts[0].uploads.iter().any(|u| u.entry_id == "existing" && u.state != UploadState::Uploaded));
    assert_eq!(cloud.item("alice", "existing").bytes, ORIGINAL);
    cloud.offline.store(false, Ordering::SeqCst);
    retry(&engine, "alice").await;
    synced(&engine, "alice").await;
    assert_eq!(cloud.item("alice", "existing").bytes, SAVED);
    assert_eq!(cloud.item("bob", "existing").bytes, ORIGINAL);
    assert!(engine.shutdown().await);
}
