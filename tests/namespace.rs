mod support;
#[path = "support/discovery.rs"]
mod fixture;
use async_trait::async_trait;
use fixture::*;
use std::{path::Path, sync::{Arc, atomic::{AtomicBool, Ordering}}};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

struct NamespaceCloud { cloud: Arc<Cloud>, deny: AtomicBool, uncertain_completion: AtomicBool, block_reserved: AtomicBool }
impl NamespaceCloud { fn new() -> Arc<Self> { Arc::new(Self { cloud: Cloud::new(), deny: AtomicBool::new(false), uncertain_completion: AtomicBool::new(false), block_reserved: AtomicBool::new(false) }) } }
#[async_trait]
impl Drive for NamespaceCloud {
    async fn authorize(&self, cancel: CancellationToken) -> Result<(Identity, Credentials), ProviderError> { self.cloud.authorize(cancel).await }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> { self.cloud.refresh(credentials).await }
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError> { self.cloud.verify_scope(credentials, folder).await }
    async fn list(&self, credentials: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> { self.cloud.list(credentials, folder, page).await }
    async fn list_shared(&self, credentials: &Credentials, page: Option<&str>) -> Result<Page, ProviderError> { self.cloud.list_shared(credentials, page).await }
    async fn start_changes(&self, credentials: &Credentials) -> Result<String, ProviderError> { self.cloud.start_changes(credentials).await }
    async fn changes(&self, credentials: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> { self.cloud.changes(credentials, cursor).await }
    async fn inspect(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> { if id.starts_with("reserved-") && self.block_reserved.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); } self.cloud.inspect(credentials, id).await }
    async fn reserve_id(&self, credentials: &Credentials) -> Result<String, ProviderError> { self.cloud.reserve_id(credentials).await }
    async fn upload(&self, credentials: &Credentials, request: &UploadRequest, source: &Path) -> Result<RemoteFile, ProviderError> {
        let remote = self.cloud.upload(credentials, request, source).await?;
        if self.uncertain_completion.load(Ordering::SeqCst) { self.cloud.0.lock().unwrap().items.get_mut(&remote.entry.id).unwrap().metadata.entry.mime_type = "text/plain".into(); }
        if self.uncertain_completion.swap(false, Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        Ok(remote)
    }
    async fn download(&self, credentials: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> { self.cloud.download(credentials, entry, destination).await }
    async fn mutate_namespace(&self, _: &Credentials, expected: &RemoteFile, desired: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        if self.deny.load(Ordering::SeqCst) { return Err(ProviderError::PermissionDenied("Permanent-delete permission missing; not trashed".into())); }
        let mut state = self.cloud.0.lock().unwrap();
        let item = state.items.get_mut(&expected.entry.id).ok_or(ProviderError::NotFound)?;
        if item.metadata.revision != expected.revision { return Err(ProviderError::Conflict); }
        let result = if let Some(desired) = desired {
            if desired.mime_type != expected.entry.mime_type { return Err(ProviderError::InvalidResponse); }
            item.metadata.entry.name = desired.name.clone(); item.metadata.entry.parents = desired.parents.clone();
            item.metadata.revision = "etag-namespace".into();
            Some(item.metadata.clone())
        } else {
            if expected.entry.is_folder() && state.items.values().any(|item| item.metadata.entry.parents.contains(&expected.entry.id)) { return Err(ProviderError::Conflict); }
            state.items.remove(&expected.entry.id); None
        };
        if self.uncertain_completion.swap(false, Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        Ok(result)
    }
}
fn engine(path: &Path, cloud: &Arc<NamespaceCloud>) -> Engine { Engine::open(path, Dependencies { drive: cloud.clone(), credentials: Arc::new(Vault) }).unwrap() }
async fn setup(engine: &Engine, mount: &Path) { connect_metadata(engine, mount).await; browse(engine, "root", false).await; browse(engine, "folder", false).await; }
async fn offline(engine: &Engine, value: bool) { engine.command(Command::SetOffline { account_id: "alice".into(), offline: value }).await.unwrap(); }
async fn rename(engine: &Engine, id: &str, parent: &str, name: &str, replace: bool) -> anyhow::Result<Snapshot> { engine.command(Command::RenameLocal { account_id: "alice".into(), entry_id: id.into(), parent_id: parent.into(), name: name.into(), replace }).await }
async fn delete(engine: &Engine, id: &str) -> anyhow::Result<Snapshot> { engine.command(Command::DeleteLocal { account_id: "alice".into(), entry_id: id.into() }).await }
async fn sync(engine: &Engine) { engine.command(Command::SyncNow { account_id: "alice".into() }).await.unwrap(); }
async fn namespace_wait(engine: &Engine, label: &str, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        if ready(&snapshot) { return snapshot; }
        assert!(tokio::time::Instant::now() < deadline, "{label}: {snapshot:#?}");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn offline_file_and_folder_moves_reconcile_original_identity_after_restart() {
    let temp = tempfile::tempdir().unwrap(); let cloud = NamespaceCloud::new(); let database = temp.path().join("state.sqlite"); let e = engine(&database, &cloud); setup(&e, &temp.path().join("drive")).await;
    offline(&e, true).await;
    rename(&e, "existing", "folder", "moved.bin", false).await.unwrap(); rename(&e, "folder", "root", "organized", false).await.unwrap();
    assert!(e.shutdown().await); drop(e);
    let e = engine(&database, &cloud); let snapshot = e.command(Command::Snapshot).await.unwrap();
    assert_eq!(snapshot.accounts[0].namespace_changes.len(), 2);
    assert_eq!(listing(&snapshot, "folder").entries.iter().find(|entry| entry.id == "existing").unwrap().name, "moved.bin");
    offline(&e, false).await;
    wait_for(&e, |s| s.accounts[0].namespace_changes.is_empty()).await;
    assert_eq!(cloud.cloud.item("existing").metadata.entry.parents, ["folder"]);
    assert_eq!(cloud.cloud.item("existing").metadata.entry.name, "moved.bin"); assert_eq!(cloud.cloud.item("existing").bytes, ORIGINAL);
    assert_eq!(cloud.cloud.item("folder").metadata.entry.name, "organized"); assert!(e.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deletes_hold_remote_edits_and_explicit_current_review_can_preserve_drive() {
    let temp = tempfile::tempdir().unwrap(); let cloud = NamespaceCloud::new(); let e = engine(&temp.path().join("state.sqlite"), &cloud); setup(&e, &temp.path().join("drive")).await;
    offline(&e, true).await; delete(&e, "existing").await.unwrap(); cloud.cloud.edit("existing", REMOTE); offline(&e, false).await;
    let held = wait_for(&e, |s| s.accounts[0].namespace_changes.iter().any(|change| change.observed.is_some())).await;
    assert_eq!(cloud.cloud.item("existing").bytes, REMOTE); assert!(held.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "existing"));
    let reviewed = e.command(Command::ReviewDeletionConflict { account_id: "alice".into(), entry_id: "existing".into() }).await.unwrap();
    let token = reviewed.accounts[0].conflicts[0].deletion_review.clone().unwrap();
    cloud.cloud.edit("existing", b"newer remote bytes");
    assert!(e.command(Command::ResolveDeletionConflict { account_id: "alice".into(), entry_id: "existing".into(), review: token, choice: DeletionChoice::DeleteBoth }).await.is_err());
    assert_eq!(cloud.cloud.item("existing").bytes, b"newer remote bytes");
    let reviewed = e.command(Command::ReviewDeletionConflict { account_id: "alice".into(), entry_id: "existing".into() }).await.unwrap();
    e.command(Command::ResolveDeletionConflict { account_id: "alice".into(), entry_id: "existing".into(), review: reviewed.accounts[0].conflicts[0].deletion_review.clone().unwrap(), choice: DeletionChoice::KeepEdited }).await.unwrap();
    let restored = e.command(Command::Snapshot).await.unwrap();
    assert!(restored.accounts[0].namespace_changes.is_empty()); assert!(restored.accounts[0].conflicts.is_empty());
    assert!(listing(&restored, "root").entries.iter().any(|entry| entry.id == "existing"));
    assert!(e.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirmed_large_deletion_batch_is_permanent_without_an_approval_threshold() {
    let temp = tempfile::tempdir().unwrap(); let cloud = NamespaceCloud::new();
    for number in 0..256 { cloud.cloud.add(&format!("batch-{number}"), &format!("batch-{number}.bin")); }
    let e = engine(&temp.path().join("state.sqlite"), &cloud); setup(&e, &temp.path().join("drive")).await; offline(&e, true).await;
    for number in 0..256 { delete(&e, &format!("batch-{number}")).await.unwrap(); }
    assert_eq!(e.command(Command::Snapshot).await.unwrap().accounts[0].namespace_changes.len(), 256);
    offline(&e, false).await;
    wait_for(&e, |s| s.accounts[0].namespace_changes.is_empty()).await;
    assert!(cloud.cloud.0.lock().unwrap().items.keys().all(|id| !id.starts_with("batch-"))); assert_eq!(cloud.cloud.item("safe").bytes, ORIGINAL);
    assert!(std::fs::read_dir(temp.path().join("state.cache")).unwrap().next().is_none(), "no local recovery copy"); assert!(e.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn permission_root_loss_and_ambiguous_disappearance_retain_explained_durable_intent() {
    let temp = tempfile::tempdir().unwrap(); let cloud = NamespaceCloud::new(); let database = temp.path().join("state.sqlite"); let e = engine(&database, &cloud); setup(&e, &temp.path().join("drive")).await;
    offline(&e, true).await; delete(&e, "existing").await.unwrap(); cloud.deny.store(true, Ordering::SeqCst); offline(&e, false).await;
    namespace_wait(&e, "permission hold", |s| s.accounts[0].namespace_changes.iter().any(|change| change.error.as_ref().is_some_and(|error| error.contains("permission missing")))).await;
    assert_eq!(cloud.cloud.item("existing").bytes, ORIGINAL);
    offline(&e, true).await; cloud.deny.store(false, Ordering::SeqCst); cloud.cloud.0.lock().unwrap().scope_error = Some(ProviderError::PermissionDenied("root access lost".into())); offline(&e, false).await;
    namespace_wait(&e, "root hold", |s| s.accounts[0].discovery_holds.values().any(|reason| reason.contains("root access lost")) && s.accounts[0].namespace_changes.iter().any(|change| change.error.as_ref().is_some_and(|error| error.contains("scope unavailable")))).await;
    assert_eq!(cloud.cloud.item("existing").bytes, ORIGINAL);
    offline(&e, true).await; cloud.cloud.0.lock().unwrap().scope_error = None; cloud.cloud.remove("existing", false); offline(&e, false).await; sync(&e).await;
    let held = wait_for(&e, |s| !s.accounts[0].discovery_holds.is_empty()).await;
    assert_eq!(held.accounts[0].namespace_changes.len(), 1); assert!(e.shutdown().await); drop(e);
    let e = engine(&database, &cloud); assert_eq!(e.command(Command::Snapshot).await.unwrap().accounts[0].namespace_changes.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn namespace_retry_after_uncertain_rename_completion_does_not_recreate_identity() {
    let temp = tempfile::tempdir().unwrap(); let cloud = NamespaceCloud::new(); let e = engine(&temp.path().join("state.sqlite"), &cloud); setup(&e, &temp.path().join("drive")).await;
    cloud.uncertain_completion.store(true, Ordering::SeqCst); rename(&e, "existing", "folder", "renamed.bin", false).await.unwrap(); sync(&e).await;
    wait_for(&e, |s| s.accounts[0].namespace_changes.iter().any(|change| change.attempted && change.error.is_some())).await;
    sync(&e).await; wait_for(&e, |s| s.accounts[0].namespace_changes.is_empty()).await;
    assert_eq!(cloud.cloud.item("existing").bytes, ORIGINAL); assert_eq!(cloud.cloud.item("existing").metadata.entry.name, "renamed.bin"); assert!(e.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn namespace_rejects_cycles_nonempty_folders_and_unapproved_replacement() {
    let temp = tempfile::tempdir().unwrap(); let cloud = NamespaceCloud::new(); let e = engine(&temp.path().join("state.sqlite"), &cloud); setup(&e, &temp.path().join("drive")).await; offline(&e, true).await;
    assert!(rename(&e, "folder", "folder", "cycle", false).await.is_err()); assert!(rename(&e, "existing", "root", "safe.bin", false).await.is_err());
    rename(&e, "existing", "folder", "nested", false).await.unwrap(); assert!(delete(&e, "folder").await.is_err()); assert_eq!(cloud.cloud.item("safe").bytes, ORIGINAL); assert!(e.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn namespace_crash_child() {
    let Some(directory) = std::env::var_os("SYNCJETTY_NAMESPACE_CRASH_CHILD") else { return; };
    let directory = std::path::PathBuf::from(directory); let cloud = NamespaceCloud::new(); let e = engine(&directory.join("state.sqlite"), &cloud);
    setup(&e, &directory.join("drive")).await; offline(&e, true).await;
    rename(&e, "existing", "folder", "saved-placement.bin", false).await.unwrap(); delete(&e, "safe").await.unwrap();
    std::fs::write(directory.join("namespace-acknowledged"), b"ready").unwrap(); std::future::pending::<()>().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acknowledged_namespace_intents_survive_sigkill_and_reconcile_after_reopen() {
    let temp = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "namespace_crash_child", "--nocapture"]).env("SYNCJETTY_NAMESPACE_CRASH_CHILD", temp.path()).spawn().unwrap();
    let ready = tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            if temp.path().join("namespace-acknowledged").exists() { return; }
            if let Some(status) = child.try_wait().unwrap() { panic!("namespace child exited before acknowledgement: {status}"); }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await;
    child.kill().unwrap(); assert!(!child.wait().unwrap().success());
    // Only the disposable child's mount is eligible for stale-mount cleanup.
    let mounted = std::fs::read_to_string("/proc/self/mountinfo").unwrap().lines().any(|line| line.split_whitespace().nth(4) == temp.path().join("drive").to_str());
    if mounted { assert!(std::process::Command::new("fusermount3").args(["-u", "-z"]).arg(temp.path().join("drive")).status().unwrap().success()); }
    ready.unwrap();
    let cloud = NamespaceCloud::new(); let e = engine(&temp.path().join("state.sqlite"), &cloud);
    let recovered = e.command(Command::Snapshot).await.unwrap(); assert_eq!(recovered.accounts[0].namespace_changes.len(), 2);
    assert_eq!(listing(&recovered, "folder").entries.iter().find(|entry| entry.id == "existing").unwrap().name, "saved-placement.bin");
    offline(&e, false).await; wait_for(&e, |s| s.accounts[0].namespace_changes.is_empty()).await;
    assert_eq!(cloud.cloud.item("existing").bytes, ORIGINAL); assert_eq!(cloud.cloud.item("existing").metadata.entry.parents, ["folder"]);
    assert!(!cloud.cloud.0.lock().unwrap().items.contains_key("safe")); assert!(e.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn explicitly_confirmed_delete_uses_current_review_and_preserves_unrelated_content() {
    let temp = tempfile::tempdir().unwrap(); let cloud = NamespaceCloud::new(); let e = engine(&temp.path().join("state.sqlite"), &cloud); setup(&e, &temp.path().join("drive")).await;
    offline(&e, true).await; delete(&e, "existing").await.unwrap(); cloud.cloud.edit("existing", REMOTE); offline(&e, false).await;
    wait_for(&e, |s| s.accounts[0].namespace_changes.iter().any(|change| change.observed.is_some())).await;
    let reviewed = e.command(Command::ReviewDeletionConflict { account_id: "alice".into(), entry_id: "existing".into() }).await.unwrap();
    e.command(Command::ResolveDeletionConflict { account_id: "alice".into(), entry_id: "existing".into(), review: reviewed.accounts[0].conflicts[0].deletion_review.clone().unwrap(), choice: DeletionChoice::DeleteBoth }).await.unwrap();
    sync(&e).await; wait_for(&e, |s| s.accounts[0].namespace_changes.is_empty()).await;
    assert!(!cloud.cloud.0.lock().unwrap().items.contains_key("existing")); assert_eq!(cloud.cloud.item("safe").bytes, ORIGINAL); assert!(e.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replacement_waits_for_conflicting_destination_without_deleting_source() {
    let temp = tempfile::tempdir().unwrap(); let cloud = NamespaceCloud::new(); let e = engine(&temp.path().join("state.sqlite"), &cloud); setup(&e, &temp.path().join("drive")).await;
    offline(&e, true).await; rename(&e, "existing", "root", "safe.bin", true).await.unwrap(); cloud.cloud.edit("safe", REMOTE); offline(&e, false).await;
    wait_for(&e, |s| s.accounts[0].conflicts.iter().any(|conflict| conflict.entry_id == "safe")).await;
    assert_eq!(cloud.cloud.item("safe").bytes, REMOTE); assert_eq!(cloud.cloud.item("existing").metadata.entry.name, "existing.bin"); assert_eq!(cloud.cloud.item("existing").bytes, ORIGINAL); assert!(e.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uncertain_delete_completion_remains_pending_instead_of_treating_404_as_authority() {
    let temp = tempfile::tempdir().unwrap(); let cloud = NamespaceCloud::new(); let e = engine(&temp.path().join("state.sqlite"), &cloud); setup(&e, &temp.path().join("drive")).await;
    cloud.uncertain_completion.store(true, Ordering::SeqCst); delete(&e, "existing").await.unwrap(); sync(&e).await;
    wait_for(&e, |s| s.accounts[0].namespace_changes.iter().any(|change| change.attempted && change.error.is_some())).await;
    sync(&e).await;
    let held = wait_for(&e, |s| s.accounts[0].namespace_changes.iter().any(|change| change.error.as_ref().is_some_and(|error| error.contains("missing")))).await;
    assert_eq!(held.accounts[0].namespace_changes.len(), 1); assert_eq!(cloud.cloud.item("safe").bytes, ORIGINAL); assert!(e.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reserved_and_uncertain_creates_reconcile_rename_without_duplicate_identity() {
    for attempted in [false, true] {
        let temp = tempfile::tempdir().unwrap(); let cloud = NamespaceCloud::new(); let e = engine(&temp.path().join("state.sqlite"), &cloud); let mount = temp.path().join("drive"); setup(&e, &mount).await; mounted(&e).await;
        offline(&e, true).await;
        tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::write(mount.join("new.bin"), b"new local bytes").unwrap() }).await.unwrap();
        if attempted { cloud.uncertain_completion.store(true, Ordering::SeqCst); } else { cloud.block_reserved.store(true, Ordering::SeqCst); }
        offline(&e, false).await;
        let pending = namespace_wait(&e, "reserved create failure", |s| s.accounts[0].uploads.iter().any(|u| u.remote_id.is_some() && matches!(u.state, UploadState::Failed(_)))).await;
        let upload = pending.accounts[0].uploads[0].clone(); assert_eq!(upload.attempt_generation.is_some(), attempted);
        offline(&e, true).await; rename(&e, &upload.entry_id, "root", "renamed-new.bin", false).await.unwrap();
        cloud.block_reserved.store(false, Ordering::SeqCst); offline(&e, false).await;
        namespace_wait(&e, "renamed create", |s| s.accounts[0].namespace_changes.is_empty() && s.accounts[0].uploads.iter().any(|u| u.entry_id == upload.entry_id && matches!(u.state, UploadState::Uploaded))).await;
        let remote = cloud.cloud.item(upload.remote_id.as_deref().unwrap()); assert_eq!(remote.bytes, b"new local bytes"); assert_eq!(remote.metadata.entry.name, "renamed-new.bin");
        assert_eq!(cloud.cloud.0.lock().unwrap().items.keys().filter(|id| id.starts_with("reserved-")).count(), 1); assert!(e.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn offline_replacement_remains_readable_while_destination_conflict_is_replayed() {
    let temp = tempfile::tempdir().unwrap(); let cloud = NamespaceCloud::new(); let e = engine(&temp.path().join("state.sqlite"), &cloud); let mount = temp.path().join("drive"); setup(&e, &mount).await; mounted(&e).await;
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || assert_eq!(std::fs::read(mount.join("existing.bin")).unwrap(), ORIGINAL) }).await.unwrap();
    offline(&e, true).await;
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || { std::fs::rename(mount.join("existing.bin"), mount.join("safe.bin")).unwrap(); assert_eq!(std::fs::read(mount.join("safe.bin")).unwrap(), ORIGINAL); } }).await.unwrap();
    cloud.cloud.edit("safe", REMOTE); offline(&e, false).await;
    namespace_wait(&e, "destination conflict", |s| s.accounts[0].conflicts.iter().any(|c| c.entry_id == "safe")).await;
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || assert_eq!(std::fs::read(mount.join("safe.bin")).unwrap(), ORIGINAL) }).await.unwrap();
    assert_eq!(cloud.cloud.item("safe").bytes, REMOTE); assert!(e.shutdown().await);
}
