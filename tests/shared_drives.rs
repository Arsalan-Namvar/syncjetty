mod support;
#[path = "support/discovery.rs"]
mod fixture;

use async_trait::async_trait;
use fixture::*;
use std::{path::Path, sync::{Arc, atomic::{AtomicUsize, Ordering}}};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

struct Workspace {
    cloud: Arc<Cloud>,
    serial: AtomicUsize,
}
impl Workspace {
    fn new() -> Arc<Self> {
        let cloud = Cloud::new();
        for (id, name, parent, folder) in [("team", "Engineering", "root", true), ("other", "Other engineering", "root", true), ("team-folder", "Projects", "team", true), ("team-file", "notes.bin", "team-folder", false), ("other-file", "notes.bin", "other", false)] {
            cloud.0.lock().unwrap().items.insert(id.into(), Item { metadata: RemoteFile { entry: entry(id, name, parent, folder), revision: "etag-1".into(), can_edit: true, can_add_children: folder }, bytes: if folder { vec![] } else { ORIGINAL.to_vec() } });
        }
        Arc::new(Self { cloud, serial: AtomicUsize::new(0) })
    }
    fn edit(&self, id: &str, bytes: &[u8]) {
        self.cloud.edit(id, bytes);
    }
    fn open(self: &Arc<Self>, path: &Path) -> Engine { Engine::open(path, Dependencies { drive: self.clone(), credentials: Arc::new(Vault) }).unwrap() }
}
#[async_trait]
impl Drive for Workspace {
    async fn authorize(&self, c: CancellationToken) -> Result<(Identity, Credentials), ProviderError> { self.cloud.authorize(c).await }
    async fn refresh(&self, c: &Credentials) -> Result<Credentials, ProviderError> { self.cloud.refresh(c).await }
    async fn verify_scope(&self, c: &Credentials, folder: &str) -> Result<(), ProviderError> { self.cloud.verify_scope(c, folder).await }
    async fn list(&self, c: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> { self.cloud.list(c, folder, page).await }
    
    async fn start_changes(&self, c: &Credentials) -> Result<String, ProviderError> { self.cloud.start_changes(c).await }
    async fn changes(&self, c: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> { self.cloud.changes(c, cursor).await }

    async fn inspect(&self, c: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> { self.cloud.inspect(c, id).await }
    async fn download(&self, c: &Credentials, entry: &Entry, path: &Path) -> Result<(), ProviderError> { self.cloud.download(c, entry, path).await }
    async fn reserve_id(&self, _: &Credentials) -> Result<String, ProviderError> { Ok(format!("created-{}", self.serial.fetch_add(1, Ordering::SeqCst))) }
    async fn upload(&self, c: &Credentials, request: &UploadRequest, path: &Path) -> Result<RemoteFile, ProviderError> {
        if self.cloud.0.lock().unwrap().uploads_unavailable { return Err(ProviderError::Unavailable); }
        if request.expected_revision.is_some() {
            if !self.cloud.item(&request.entry.id).metadata.can_edit { return Err(ProviderError::PermissionDenied("Viewer cannot edit".into())); }
            return self.cloud.upload(c, request, path).await;
        }
        let parent = self.cloud.item(&request.entry.parents[0]);
        if !parent.metadata.can_add_children { return Err(ProviderError::PermissionDenied("Viewer cannot create".into())); }
        let bytes = tokio::fs::read(path).await.unwrap();
        let mut entry = request.entry.clone(); entry.version = Some("created".into()); entry.content_revision = Some("created-bytes".into());
        let remote = RemoteFile { entry, revision: "created-etag".into(), can_edit: true, can_add_children: request.entry.is_folder() };
        self.cloud.0.lock().unwrap().items.insert(remote.entry.id.clone(), Item { metadata: remote.clone(), bytes });
        Ok(remote)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mounted_my_drive_folder_bytes_capabilities_pending_saves_conflicts_and_remote_deletion() {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE acceptance by explicit SYNCJETTY_SKIP_FUSE"); return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("mount");
    let engine = cloud.open(&database);
    connect_metadata(&engine, &mount).await; mounted(&engine).await;
    browse(&engine, "root", false).await;
    browse(&engine, "team", false).await;
    browse(&engine, "team-folder", false).await;
    browse(&engine, "other", false).await;
    let path = mount.join("Engineering/Projects/notes.bin");
    assert_eq!(read(path.clone()).await, ORIGINAL);
    let other = mount.join("Other engineering/notes.bin");
    assert_eq!(read(other.clone()).await, ORIGINAL);
    cloud.cloud.0.lock().unwrap().items.get_mut("team-folder").unwrap().metadata.can_add_children = false;
    let denied_create = tokio::task::spawn_blocking({ let parent = path.parent().unwrap().to_owned(); move || std::fs::write(parent.join("denied.bin"), LOCAL).unwrap_err().raw_os_error() }).await.unwrap();
    assert_eq!(denied_create, Some(libc::EACCES));
    let denied_folder = tokio::task::spawn_blocking({ let parent = path.parent().unwrap().to_owned(); move || std::fs::create_dir(parent.join("denied-folder")).unwrap_err().raw_os_error() }).await.unwrap();
    assert_eq!(denied_folder, Some(libc::EACCES));
    assert!(!engine.command(Command::Snapshot).await.unwrap().accounts[0].uploads.iter().any(|upload| upload.entry.name.starts_with("denied")));
    cloud.cloud.0.lock().unwrap().items.get_mut("team-folder").unwrap().metadata.can_add_children = true;
    cloud.edit("team-file", REMOTE);
    browse(&engine, "team-folder", false).await;
    assert_eq!(read(path.clone()).await, REMOTE);
    cloud.cloud.0.lock().unwrap().items.get_mut("team-file").unwrap().metadata.can_edit = false;
    let denied = tokio::task::spawn_blocking({ let path = path.clone(); move || std::fs::OpenOptions::new().write(true).open(path).unwrap_err().raw_os_error() }).await.unwrap();
    assert_eq!(denied, Some(libc::EACCES));
    cloud.cloud.0.lock().unwrap().items.get_mut("team-file").unwrap().metadata.can_edit = true;
    // A denied open accepted no bytes. A separate local create exercises durable pending state.
    assert!(engine.shutdown().await); drop(engine);
    let engine = cloud.open(&database); engine.resume_mounts().await.unwrap(); mounted(&engine).await;
    cloud.cloud.0.lock().unwrap().uploads_unavailable = true;
    let create = mount.join("Engineering/Projects/local.bin");
    tokio::task::spawn_blocking({ let create = create.clone(); move || std::fs::write(create, LOCAL).unwrap() }).await.unwrap();
    assert_eq!(read(create.clone()).await, LOCAL);
    let pending = engine.command(Command::Snapshot).await.unwrap();
    let local_id = pending.accounts[0].uploads.iter().find(|upload| upload.entry.name == "local.bin").unwrap().entry_id.clone();
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    assert_eq!(read(create.clone()).await, LOCAL);
    assert!(engine.shutdown().await); drop(engine);
    let engine = cloud.open(&database); engine.resume_mounts().await.unwrap(); mounted(&engine).await;
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert!(retained.accounts[0].uploads.iter().any(|upload| upload.entry_id == local_id && upload.state != UploadState::Uploaded));
    assert_eq!(read(create.clone()).await, LOCAL);
    cloud.cloud.0.lock().unwrap().uploads_unavailable = false;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let uploaded = wait_for(&engine, |snapshot| snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == local_id && upload.state == UploadState::Uploaded)).await;
    let remote_id = uploaded.accounts[0].uploads.iter().find(|upload| upload.entry_id == local_id).unwrap().remote_id.clone().unwrap();
    assert_eq!(cloud.cloud.item(&remote_id).bytes, LOCAL);
    cloud.cloud.0.lock().unwrap().uploads_unavailable = true;
    save(create.clone(), REMOTE).await;
    cloud.cloud.0.lock().unwrap().items.get_mut(&remote_id).unwrap().metadata.can_edit = false;
    engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    wait_for(&engine, |snapshot| snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == local_id && upload.write_denied)).await;
    assert_eq!(read(create.clone()).await, REMOTE);
    assert_eq!(cloud.cloud.item(&remote_id).bytes, LOCAL);
    cloud.edit(&remote_id, b"independent remote edit");
    browse(&engine, "team-folder", false).await;
    let conflict = engine.command(Command::Snapshot).await.unwrap();
    assert!(conflict.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == local_id));
    assert_eq!(read(create.clone()).await, REMOTE);
    assert_eq!(cloud.cloud.item(&remote_id).bytes, b"independent remote edit");
    cloud.cloud.remove("other-file", true);
    browse(&engine, "other", false).await;
    assert!(tokio::task::spawn_blocking(move || std::fs::read(other)).await.unwrap().is_err());
    assert_eq!(read(create).await, REMOTE);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_my_drive_folder_saves_and_creates_survive_restart_and_resume_scoped_uploads() {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE acceptance by explicit SYNCJETTY_SKIP_FUSE"); return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("mount");
    let engine = cloud.open(&database);
    connect_metadata(&engine, &mount).await; mounted(&engine).await;
    browse(&engine, "root", false).await;
    browse(&engine, "team", false).await;
    let discovered = browse(&engine, "team-folder", false).await;
    let cursor = listing(&discovered, "team-folder").change_cursor.clone();
    let parent = mount.join("Engineering/Projects");
    let existing = parent.join("notes.bin");
    let created = parent.join("offline.bin");
    assert_eq!(read(existing.clone()).await, ORIGINAL);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    save(existing.clone(), LOCAL).await;
    tokio::task::spawn_blocking({ let created = created.clone(); move || std::fs::write(created, REMOTE).unwrap() }).await.unwrap();
    assert_eq!(read(existing.clone()).await, LOCAL);
    assert_eq!(read(created.clone()).await, REMOTE);
    assert_eq!(cloud.cloud.item("team-file").bytes, ORIGINAL);
    let pending = engine.command(Command::Snapshot).await.unwrap();
    let created_id = pending.accounts[0].uploads.iter().find(|upload| upload.entry.name == "offline.bin").unwrap().entry_id.clone();
    assert!(pending.accounts[0].uploads.iter().all(|upload| upload.state != UploadState::Uploaded));
    assert!(engine.shutdown().await); drop(engine);
    let restarted = cloud.open(&database);
    restarted.resume_mounts().await.unwrap(); mounted(&restarted).await;
    let retained = restarted.command(Command::Snapshot).await.unwrap();
    assert!(retained.accounts[0].work_offline);
    assert_eq!(listing(&retained, "team-folder").change_cursor, cursor);
    assert_eq!(read(existing.clone()).await, LOCAL);
    assert_eq!(read(created.clone()).await, REMOTE);
    assert_eq!(cloud.cloud.item("team-file").bytes, ORIGINAL);
    restarted.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    restarted.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap();
    let uploaded = wait_for(&restarted, |snapshot| !snapshot.accounts[0].uploads.is_empty() && snapshot.accounts[0].uploads.iter().all(|upload| upload.state == UploadState::Uploaded)).await;
    let remote_id = uploaded.accounts[0].uploads.iter().find(|upload| upload.entry_id == created_id).unwrap().remote_id.as_ref().unwrap();
    assert_eq!(cloud.cloud.item("team-file").bytes, LOCAL);
    let remote = cloud.cloud.item(remote_id);
    assert_eq!(remote.bytes, REMOTE);
    assert_eq!(remote.metadata.entry.parents, ["team-folder"]);
    assert_eq!(read(existing).await, LOCAL);
    assert_eq!(read(created).await, REMOTE);
    assert!(restarted.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn my_drive_folder_conflict_resolution_preserves_both_versions_until_explicit_choice() {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE acceptance by explicit SYNCJETTY_SKIP_FUSE"); return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("mount");
    let engine = cloud.open(&database);
    connect_metadata(&engine, &mount).await; mounted(&engine).await;
    browse(&engine, "root", false).await;
    browse(&engine, "team", false).await;
    browse(&engine, "team-folder", false).await;
    let path = mount.join("Engineering/Projects/notes.bin");
    assert_eq!(read(path.clone()).await, ORIGINAL);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    save(path.clone(), LOCAL).await;
    cloud.edit("team-file", REMOTE);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    wait_for(&engine, |snapshot| snapshot.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "team-file")).await;
    assert_eq!(read(path.clone()).await, LOCAL);
    assert_eq!(cloud.cloud.item("team-file").bytes, REMOTE);
    let reviewed = engine.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: "team-file".into() }).await.unwrap();
    let review = reviewed.accounts[0].conflicts.iter().find(|conflict| conflict.entry_id == "team-file").unwrap().review.clone().unwrap();
    engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "team-file".into(), review, choice: ConflictChoice::KeepLocal }).await.unwrap();
    assert!(engine.command(Command::Snapshot).await.unwrap().accounts[0].conflicts.is_empty());
    assert_eq!(cloud.cloud.item("team-file").bytes, LOCAL);
    assert_eq!(read(path).await, LOCAL);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn my_drive_folder_refresh_after_resolution_preserves_current_contents() {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE acceptance by explicit SYNCJETTY_SKIP_FUSE"); return; }
    let temp = tempfile::tempdir().unwrap();
    let cloud = Workspace::new();
    let engine = cloud.open(&temp.path().join("state.sqlite"));
    let mount = temp.path().join("mount");
    connect_metadata(&engine, &mount).await; mounted(&engine).await;
    engine.command(Command::SetPaused { account_id: "alice".into(), paused: true }).await.unwrap();
    browse(&engine, "root", false).await;
    browse(&engine, "team", false).await;
    browse(&engine, "team-folder", false).await;
    let path = mount.join("Engineering/Projects/notes.bin");
    assert_eq!(read(path.clone()).await, ORIGINAL);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: true }).await.unwrap();
    save(path.clone(), LOCAL).await;
    cloud.edit("team-file", REMOTE);
    engine.command(Command::SetOffline { account_id: "alice".into(), offline: false }).await.unwrap();
    let conflict = browse(&engine, "team-folder", false).await;
    assert!(conflict.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "team-file"));
    let reviewed = engine.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: "team-file".into() }).await.unwrap();
    let review = reviewed.accounts[0].conflicts.iter().find(|conflict| conflict.entry_id == "team-file").unwrap().review.clone().unwrap();
    engine.command(Command::ResolveConflict { account_id: "alice".into(), entry_id: "team-file".into(), review, choice: ConflictChoice::KeepLocal }).await.unwrap();
    // This folder still has a cursor from before the conflicting edit. Replaying
    // it after resolution must observe the current file, not obsolete bytes.
    browse(&engine, "team", false).await;
    assert_eq!(read(path).await, LOCAL);
    assert_eq!(cloud.cloud.item("team-file").bytes, LOCAL);
    assert!(engine.shutdown().await);
}
