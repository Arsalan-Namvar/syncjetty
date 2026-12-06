mod support;

use async_trait::async_trait;
use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::Duration};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

const FOLDER: &str = "application/vnd.google-apps.folder";
const SHORTCUT: &str = "application/vnd.google-apps.shortcut";
const TARGET_BYTES: &[u8] = b"target bytes\0must remain untouched\xff";

#[derive(Default)]
struct Vault(Mutex<HashMap<String, Credentials>>);
impl CredentialStore for Vault {
    fn remove(&self, id: &str) -> anyhow::Result<()> { self.0.lock().unwrap().remove(id); Ok(()) }
    fn load(&self, id: &str) -> anyhow::Result<Credentials> { Ok(self.0.lock().unwrap()[id].clone()) }
    fn save(&self, id: &str, credentials: &Credentials) -> anyhow::Result<()> { self.0.lock().unwrap().insert(id.into(), credentials.clone()); Ok(()) }
}

fn entry(id: &str, name: &str, parent: &str, mime: &str) -> Entry {
    Entry { id: id.into(), name: name.into(), mime_type: mime.into(), parents: if parent.is_empty() { vec![] } else { vec![parent.into()] }, modified_time: None, size: None, version: Some("1".into()), content_revision: None, access: None, shortcut: None }
}

struct Cloud {
    items: Mutex<HashMap<String, (RemoteFile, Vec<u8>)>>,
    denied: AtomicBool,
    ambiguous: AtomicBool,
    mutations: Mutex<Vec<(String, Option<Entry>)>>,
}
impl Cloud {
    fn new() -> Arc<Self> {
        let mut link = entry("link", "original-link", "root", SHORTCUT);
        link.shortcut = Some(ShortcutDetails { target_id: "target".into(), target_mime_type: "application/octet-stream".into(), target_resource_key: Some("original-key".into()) });
        let entries = [entry("root", "Root", "", FOLDER), entry("outside", "Outside", "", FOLDER),
            entry("target", "target.bin", "outside", "application/octet-stream"),
            entry("new-target", "new-target.bin", "outside", "application/octet-stream"), link];
        Arc::new(Self { items: Mutex::new(entries.into_iter().map(|entry| {
            let bytes = if entry.mime_type == "application/octet-stream" { TARGET_BYTES.to_vec() } else { vec![] };
            (entry.id.clone(), (RemoteFile { entry, revision: "\"etag-1\"".into(), can_edit: true, can_add_children: true }, bytes))
        }).collect()), denied: AtomicBool::new(false), ambiguous: AtomicBool::new(false), mutations: Mutex::new(vec![]) })
    }
    fn edit_shortcut(&self, name: &str) -> RemoteFile {
        let mut items = self.items.lock().unwrap();
        let remote = &mut items.get_mut("link").unwrap().0;
        remote.entry.name = name.into();
        remote.entry.parents = vec!["outside".into()];
        remote.entry.shortcut = Some(ShortcutDetails { target_id: "new-target".into(), target_mime_type: "application/octet-stream".into(), target_resource_key: Some("edited-key".into()) });
        remote.entry.version.as_mut().unwrap().push('1');
        remote.revision = format!("\"etag-{}\"", remote.entry.version.as_ref().unwrap());
        remote.clone()
    }
    fn targets(&self) -> Vec<(RemoteFile, Vec<u8>)> {
        let items = self.items.lock().unwrap();
        ["target", "new-target"].iter().map(|id| items[*id].clone()).collect()
    }
}

#[async_trait]
impl Drive for Cloud {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        Ok((Identity { id: "account".into(), email: "account@example.test".into(), name: "Account".into(), root_id: "root".into() }, Credentials { access_token: "account".into(), refresh_token: "refresh".into() }))
    }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> { Ok(credentials.clone()) }
    async fn verify_scope(&self, credentials: &Credentials, id: &str) -> Result<(), ProviderError> {
        if self.inspect(credentials, id).await?.entry.is_folder() { Ok(()) } else { Err(ProviderError::NotFound) }
    }
    async fn list(&self, _: &Credentials, parent: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        Ok(Page { entries: self.items.lock().unwrap().values().filter(|(remote, _)| remote.entry.parents.iter().any(|id| id == parent)).map(|(remote, _)| remote.entry.clone()).collect(), next_page: None, incomplete: false })
    }
    async fn list_shared(&self, _: &Credentials, _: Option<&str>) -> Result<Page, ProviderError> { Ok(Page { entries: vec![], next_page: None, incomplete: false }) }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("cursor".into()) }
    async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> { Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("cursor".into()) }) }
    async fn inspect(&self, _: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        self.items.lock().unwrap().get(id).map(|(remote, _)| remote.clone()).ok_or(ProviderError::NotFound)
    }
    async fn inspect_deletion(&self, _: &Credentials, _: &str) -> Result<DeletionRemote, ProviderError> {
        panic!("shortcut deletion review must inspect the live shortcut, not the ordinary-file deletion adapter")
    }
    async fn download(&self, _: &Credentials, _: &Entry, _: &Path) -> Result<(), ProviderError> { panic!("shortcut conflict resolution must not download the shortcut or target") }
    async fn upload(&self, _: &Credentials, _: &UploadRequest, _: &Path) -> Result<RemoteFile, ProviderError> { panic!("shortcut conflict resolution must not upload the shortcut or target") }
    async fn reserve_id(&self, _: &Credentials) -> Result<String, ProviderError> { panic!("edited shortcut identity must be preserved") }
    async fn shortcut_target(&self, credentials: &Credentials, source: &Entry) -> Result<Entry, ProviderError> {
        self.inspect(credentials, &source.shortcut.as_ref().ok_or(ProviderError::InvalidResponse)?.target_id).await.map(|remote| remote.entry)
    }
    async fn mutate_namespace(&self, _: &Credentials, expected: &RemoteFile, desired: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        assert_eq!(expected.entry.id, "link", "shortcut conflict must never mutate its target");
        if self.denied.load(Ordering::SeqCst) { return Err(ProviderError::PermissionDenied("Shortcut mutation denied by owner".into())); }
        let mut items = self.items.lock().unwrap();
        if &items.get("link").ok_or(ProviderError::NotFound)?.0 != expected { return Err(ProviderError::Conflict); }
        self.mutations.lock().unwrap().push((expected.entry.id.clone(), desired.cloned()));
        let result = if let Some(desired) = desired {
            assert_eq!(desired.id, expected.entry.id);
            assert_eq!(desired.shortcut, expected.entry.shortcut, "namespace restoration must preserve the reviewed edited target details");
            let remote = &mut items.get_mut("link").unwrap().0;
            remote.entry.name = desired.name.clone(); remote.entry.parents = desired.parents.clone();
            remote.revision = "\"restored-etag\"".into();
            Some(remote.clone())
        } else { items.remove("link"); None };
        if self.ambiguous.swap(false, Ordering::SeqCst) { Err(ProviderError::Unavailable) } else { Ok(result) }
    }
}

fn open(path: &Path, cloud: &Arc<Cloud>, vault: &Arc<Vault>) -> Engine { Engine::open(path, Dependencies { drive: cloud.clone(), credentials: vault.clone() }).unwrap() }
fn account(snapshot: &Snapshot) -> &Account { snapshot.accounts.iter().find(|a| a.identity.id == "account").unwrap() }
async fn wait(engine: &Engine, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            if let Some(account) = snapshot.accounts.first() { if let MountState::Failed(error) = &account.mount { panic!("FUSE mount failed: {error}"); } }
            if ready(&snapshot) { return snapshot; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.expect("shortcut deletion state did not settle")
}
async fn mounted(engine: &Engine) { wait(engine, |s| account(s).mount == MountState::Mounted).await; }
async fn connect(engine: &Engine, mount: &Path) {
    engine.command(Command::Connect { reconnect: None }).await.unwrap(); support::settled(engine).await;
    engine.command(Command::Activate { account_id: "account".into(), mount_path: mount.into(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    mounted(engine).await;
    engine.command(Command::Browse { account_id: "account".into(), folder_id: "root".into(), more: false }).await.unwrap(); support::settled(engine).await;
}
async fn sync(engine: &Engine) {
    engine.command(Command::SyncNow { account_id: "account".into() }).await.unwrap();
    wait(engine, |s| account(s).conflicts.iter().any(|c| c.entry_id == "link")).await;
}
async fn fixture(engine: &Engine, cloud: &Cloud, mount: &Path) -> RemoteFile {
    engine.command(Command::SetOffline { account_id: "account".into(), offline: true }).await.unwrap();
    let path = mount.join("original-link");
    tokio::task::spawn_blocking(move || {
        assert!(std::fs::symlink_metadata(&path).unwrap().file_type().is_symlink());
        std::fs::remove_file(path).unwrap();
    }).await.unwrap();
    let edited = cloud.edit_shortcut("edited-remote-link");
    engine.command(Command::SetOffline { account_id: "account".into(), offline: false }).await.unwrap();
    sync(engine).await;
    edited
}
async fn review(engine: &Engine) -> DeletionReview {
    let snapshot = engine.command(Command::ReviewDeletionConflict { account_id: "account".into(), entry_id: "link".into() }).await.unwrap();
    account(&snapshot).conflicts.iter().find(|c| c.entry_id == "link").unwrap().deletion_review.clone().unwrap()
}
async fn choose(engine: &Engine, review: DeletionReview, choice: DeletionChoice) -> anyhow::Result<Snapshot> {
    engine.command(Command::ResolveDeletionConflict { account_id: "account".into(), entry_id: "link".into(), review, choice }).await
}
fn fuse_enabled() -> bool {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE shortcut deletion regressions explicitly; not mount evidence"); false } else { true }
}
async fn assert_resolved(engine: &Engine, cloud: &Cloud, mount: &Path, choice: DeletionChoice, edited: &RemoteFile, targets: &[(RemoteFile, Vec<u8>)]) {
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    let account = account(&snapshot);
    assert!(account.conflicts.is_empty());
    assert!(account.namespace_changes.is_empty());
    assert!(account.uploads.is_empty(), "namespace-only restoration must not create a pending blob upload");
    assert_eq!(cloud.targets(), targets);
    let visible: Vec<_> = account.listings.iter().flat_map(|l| &l.entries).filter(|e| e.id == "link").collect();
    let path = mount.join("original-link");
    if choice == DeletionChoice::KeepEdited {
        let remote = cloud.items.lock().unwrap()["link"].0.clone();
        assert_eq!(remote.entry.id, edited.entry.id);
        assert_eq!(remote.entry.name, "original-link");
        assert_eq!(remote.entry.parents, ["root"]);
        assert_eq!(remote.entry.shortcut, edited.entry.shortcut);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0], &remote.entry);
        tokio::task::spawn_blocking(move || assert!(std::fs::symlink_metadata(path).unwrap().file_type().is_symlink())).await.unwrap();
    } else {
        assert!(!cloud.items.lock().unwrap().contains_key("link"));
        assert!(visible.is_empty());
        tokio::task::spawn_blocking(move || assert_eq!(std::fs::symlink_metadata(path).unwrap_err().raw_os_error(), Some(libc::ENOENT))).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn public_shortcut_deletion_choices_preserve_targets_and_edited_identity_across_restart() {
    if !fuse_enabled() { return; }
    for choice in [DeletionChoice::DeleteBoth, DeletionChoice::KeepEdited] {
        let temp = tempfile::tempdir().unwrap(); let cloud = Cloud::new(); let vault = Arc::new(Vault::default());
        let database = temp.path().join("state.sqlite"); let mount = temp.path().join("drive"); let targets = cloud.targets();
        let engine = open(&database, &cloud, &vault); connect(&engine, &mount).await;
        let edited = fixture(&engine, &cloud, &mount).await;
        assert!(engine.shutdown().await); drop(engine);
        let engine = open(&database, &cloud, &vault); engine.resume_mounts().await.unwrap(); mounted(&engine).await;
        let token = review(&engine).await;
        assert!(token.local_deleted); assert_eq!(token.local_digest, None); assert_eq!(token.remote.file, edited);
        choose(&engine, token, choice).await.unwrap();
        assert_resolved(&engine, &cloud, &mount, choice, &edited, &targets).await;
        assert_eq!(cloud.mutations.lock().unwrap().as_slice(), &[("link".into(), if choice == DeletionChoice::KeepEdited { Some(cloud.items.lock().unwrap()["link"].0.entry.clone()) } else { None })]);
        assert!(engine.shutdown().await); drop(engine);
        let engine = open(&database, &cloud, &vault);
        let snapshot = engine.command(Command::Snapshot).await.unwrap(); assert!(account(&snapshot).conflicts.is_empty()); assert!(account(&snapshot).namespace_changes.is_empty());
        assert_eq!(cloud.targets(), targets); assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_shortcut_deletion_review_requires_fresh_explicit_choice() {
    if !fuse_enabled() { return; }
    for choice in [DeletionChoice::DeleteBoth, DeletionChoice::KeepEdited] {
        let temp = tempfile::tempdir().unwrap(); let cloud = Cloud::new(); let vault = Arc::new(Vault::default()); let mount = temp.path().join("drive"); let targets = cloud.targets();
        let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault); connect(&engine, &mount).await; fixture(&engine, &cloud, &mount).await;
        let stale = review(&engine).await; let newer = cloud.edit_shortcut("newer-remote-link");
        assert!(choose(&engine, stale, choice).await.is_err());
        assert!(cloud.mutations.lock().unwrap().is_empty()); assert_eq!(cloud.items.lock().unwrap()["link"].0, newer); assert_eq!(cloud.targets(), targets);
        let snapshot = engine.command(Command::Snapshot).await.unwrap(); let conflict = account(&snapshot).conflicts.iter().find(|c| c.entry_id == "link").unwrap();
        assert_eq!(conflict.deletion_review.as_ref().unwrap().remote.file, newer); assert!(conflict.deletion_journal.is_none());
        let fresh = review(&engine).await; choose(&engine, fresh, choice).await.unwrap();
        assert_resolved(&engine, &cloud, &mount, choice, &newer, &targets).await; assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn denied_shortcut_resolution_retains_explicit_intent_across_restart() {
    if !fuse_enabled() { return; }
    for choice in [DeletionChoice::DeleteBoth, DeletionChoice::KeepEdited] {
        let temp = tempfile::tempdir().unwrap(); let cloud = Cloud::new(); let vault = Arc::new(Vault::default()); let database = temp.path().join("state.sqlite"); let mount = temp.path().join("drive"); let targets = cloud.targets();
        let engine = open(&database, &cloud, &vault); connect(&engine, &mount).await; let edited = fixture(&engine, &cloud, &mount).await;
        cloud.denied.store(true, Ordering::SeqCst); let token = review(&engine).await;
        assert!(choose(&engine, token, choice).await.is_err());
        let snapshot = engine.command(Command::Snapshot).await.unwrap(); let conflict = account(&snapshot).conflicts.iter().find(|c| c.entry_id == "link").unwrap();
        assert!(conflict.reason.contains("denied")); let journal = conflict.deletion_journal.as_ref().unwrap();
        assert_eq!(journal.choice, choice); assert!(journal.attempted); assert!(!journal.deleted); assert!(journal.source.is_empty()); assert!(journal.digest.is_empty());
        assert_eq!(cloud.items.lock().unwrap()["link"].0, edited); assert_eq!(cloud.targets(), targets);
        assert!(engine.shutdown().await); drop(engine);
        let engine = open(&database, &cloud, &vault); engine.resume_mounts().await.unwrap(); mounted(&engine).await; cloud.denied.store(false, Ordering::SeqCst);
        let opposite = if choice == DeletionChoice::DeleteBoth { DeletionChoice::KeepEdited } else { DeletionChoice::DeleteBoth };
        let token = review(&engine).await; assert!(choose(&engine, token, opposite).await.is_err()); assert!(cloud.mutations.lock().unwrap().is_empty());
        let token = review(&engine).await; choose(&engine, token, choice).await.unwrap();
        assert_resolved(&engine, &cloud, &mount, choice, &edited, &targets).await; assert!(engine.shutdown().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uncertain_shortcut_delete_never_treats_missing_identity_as_success_or_retries_target() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Cloud::new(); let vault = Arc::new(Vault::default()); let database = temp.path().join("state.sqlite"); let mount = temp.path().join("drive"); let targets = cloud.targets();
    let engine = open(&database, &cloud, &vault); connect(&engine, &mount).await; fixture(&engine, &cloud, &mount).await;
    cloud.ambiguous.store(true, Ordering::SeqCst); let token = review(&engine).await;
    assert!(choose(&engine, token, DeletionChoice::DeleteBoth).await.is_err()); assert!(!cloud.items.lock().unwrap().contains_key("link"));
    assert!(engine.shutdown().await); drop(engine);
    let engine = open(&database, &cloud, &vault);
    assert!(engine.command(Command::ReviewDeletionConflict { account_id: "account".into(), entry_id: "link".into() }).await.is_err());
    let snapshot = engine.command(Command::Snapshot).await.unwrap(); let journal = account(&snapshot).conflicts.iter().find(|c| c.entry_id == "link").unwrap().deletion_journal.as_ref().unwrap();
    assert_eq!(journal.choice, DeletionChoice::DeleteBoth); assert!(journal.attempted); assert!(!journal.deleted);
    assert_eq!(cloud.mutations.lock().unwrap().as_slice(), &[("link".into(), None)]); assert_eq!(cloud.targets(), targets); assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uncertain_shortcut_restoration_resumes_without_repeating_remote_mutation() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Cloud::new(); let vault = Arc::new(Vault::default()); let database = temp.path().join("state.sqlite"); let mount = temp.path().join("drive"); let targets = cloud.targets();
    let engine = open(&database, &cloud, &vault); connect(&engine, &mount).await; let edited = fixture(&engine, &cloud, &mount).await;
    cloud.ambiguous.store(true, Ordering::SeqCst); let token = review(&engine).await;
    assert!(choose(&engine, token, DeletionChoice::KeepEdited).await.is_err());
    assert_eq!(cloud.items.lock().unwrap()["link"].0.entry.parents, ["root"]);
    assert!(engine.shutdown().await); drop(engine);
    let engine = open(&database, &cloud, &vault); engine.resume_mounts().await.unwrap(); mounted(&engine).await;
    let token = review(&engine).await; choose(&engine, token, DeletionChoice::KeepEdited).await.unwrap();
    assert_resolved(&engine, &cloud, &mount, DeletionChoice::KeepEdited, &edited, &targets).await;
    assert_eq!(cloud.mutations.lock().unwrap().len(), 1, "fresh reviewed successful placement must not be sent twice"); assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shortcut_deletion_review_rejects_weak_validator_without_remote_effects() {
    if !fuse_enabled() { return; }
    let temp = tempfile::tempdir().unwrap(); let cloud = Cloud::new(); let vault = Arc::new(Vault::default()); let mount = temp.path().join("drive"); let targets = cloud.targets();
    let engine = open(&temp.path().join("state.sqlite"), &cloud, &vault); connect(&engine, &mount).await; fixture(&engine, &cloud, &mount).await;
    cloud.items.lock().unwrap().get_mut("link").unwrap().0.revision = "W/\"weak\"".into();
    assert!(engine.command(Command::ReviewDeletionConflict { account_id: "account".into(), entry_id: "link".into() }).await.is_err());
    let snapshot = engine.command(Command::Snapshot).await.unwrap(); let conflict = account(&snapshot).conflicts.iter().find(|c| c.entry_id == "link").unwrap();
    assert!(conflict.reason.contains("strong fresh validator")); assert!(conflict.deletion_review.is_none()); assert!(conflict.deletion_journal.is_none());
    assert!(cloud.mutations.lock().unwrap().is_empty()); assert_eq!(cloud.targets(), targets); assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn actual_keyboard_tui_resolves_shortcut_deletion_with_reviewed_target_ids() {
    if !fuse_enabled() { return; }
    if let Some(directory) = std::env::var_os("SYNCJETTY_SHORTCUT_DELETION_TUI_CHILD") {
        let directory = PathBuf::from(directory);
        let choice = if std::env::var("SYNCJETTY_SHORTCUT_DELETION_TUI_CHOICE").unwrap() == "x" { DeletionChoice::DeleteBoth } else { DeletionChoice::KeepEdited };
        let cloud = Cloud::new(); let vault = Arc::new(Vault::default()); let targets = cloud.targets();
        let daemon = ipc::Daemon::acquire().unwrap(); let engine = open(daemon.state_path(), &cloud, &vault); let mount = directory.join("drive");
        connect(&engine, &mount).await; let edited = fixture(&engine, &cloud, &mount).await;
        let shutdown = engine.clone(); let serving = tokio::spawn(daemon.serve(engine));
        tui::run(ipc::Client::new().unwrap()).await.unwrap();
        assert_resolved(&shutdown, &cloud, &mount, choice, &edited, &targets).await;
        assert!(shutdown.shutdown().await); serving.abort(); let _ = serving.await; return;
    }
    for choice in ["x", "k"] {
        let temp = tempfile::tempdir().unwrap(); let executable = std::env::current_exe().unwrap(); let directory = temp.path().to_owned();
        let output = tokio::task::spawn_blocking(move || std::process::Command::new("python3").arg("tests/support/shortcut_deletion_conflicts.py").arg(executable).arg(directory).arg(choice).output().unwrap()).await.unwrap();
        assert!(output.status.success(), "shortcut deletion TUI {choice}:\n{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
}
