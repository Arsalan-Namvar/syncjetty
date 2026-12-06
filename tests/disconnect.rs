#[path = "support/account_controls.rs"]
mod controls;
use controls::*;
use syncjetty::*;
use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}};

#[derive(Default)]
struct Secrets {
    values: Mutex<HashMap<String, Credentials>>,
    fail_remove: AtomicBool,
    remove_gate: Mutex<Option<Arc<RemovalGate>>>,
}
struct RemovalGate {
    entered: tokio::sync::Notify,
    released: (Mutex<bool>, std::sync::Condvar),
}
impl CredentialStore for Secrets {
    fn load(&self, id: &str) -> anyhow::Result<Credentials> { self.values.lock().unwrap().get(id).cloned().ok_or_else(|| anyhow::anyhow!("credential absent")) }
    fn save(&self, id: &str, value: &Credentials) -> anyhow::Result<()> { self.values.lock().unwrap().insert(id.into(), value.clone()); Ok(()) }
    fn remove(&self, id: &str) -> anyhow::Result<()> {
        if self.fail_remove.load(Ordering::SeqCst) { anyhow::bail!("controlled locked keyring"); }
        if let Some(gate) = self.remove_gate.lock().unwrap().take() {
            gate.entered.notify_one();
            let mut released = gate.released.0.lock().unwrap();
            while !*released { released = gate.released.1.wait(released).unwrap(); }
        }
        self.values.lock().unwrap().remove(id); Ok(())
    }
}
fn open_with_secrets(database: &Path, cloud: &Arc<Cloud>, secrets: &Arc<Secrets>) -> Engine {
    Engine::open(database, Dependencies { drive: cloud.clone(), credentials: secrets.clone() }).unwrap()
}

fn reviewed(snapshot: &Snapshot, id: &str) -> DisconnectReview {
    snapshot.disconnect_reviews.iter().find(|review| review.identity.id == id).unwrap().clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mounted_offline_pending_bytes_require_durable_export_and_spare_other_account() {
    assert!(std::env::var_os("SYNCJETTY_SKIP_FUSE").is_none(), "disconnect acceptance requires real FUSE");
    let root = tempfile::tempdir().unwrap();
    let database = root.path().join("state.sqlite");
    let cloud = Cloud::new();
    let secrets = Arc::new(Secrets::default());
    let engine = open_with_secrets(&database, &cloud, &secrets);
    connect(&engine, "alice", &root.path().join("alice")).await;
    connect(&engine, "bob", &root.path().join("bob")).await;
    assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), ORIGINAL);
    offline(&engine, "alice", true).await;
    save(root.path().join("alice/file.bin"), SAVED).await;
    let review = reviewed(&engine.command(Command::ReviewDisconnect { account_id: "alice".into() }).await.unwrap(), "alice");
    assert_eq!(review.identity.email, "alice@example.test");
    assert_eq!(review.pending_uploads, 1);
    assert!(engine.command(Command::Disconnect { account_id: "alice".into(), review: review.revision.clone() }).await.is_err());
    assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), SAVED);
    let destination = root.path().join("export");
    let exported = engine.command(Command::ExportDisconnect { account_id: "alice".into(), review: review.revision.clone(), destination: destination.clone() }).await.unwrap();
    let receipt = reviewed(&exported, "alice").export.unwrap();
    assert_eq!(receipt.destination, destination);
    let manifest: DisconnectManifest = serde_json::from_slice(&std::fs::read(destination.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest.identity.id, "alice");
    let local = manifest.contents.iter().find(|copy| copy.entry.id == "file" && copy.role == "local pending contents").unwrap();
    assert_eq!(local.entry.name, "file.bin");
    assert_eq!(std::fs::read(destination.join(&local.file)).unwrap(), SAVED);
    let before = cloud.effects("alice");
    engine.command(Command::Disconnect { account_id: "alice".into(), review: review.revision }).await.unwrap();
    let after = engine.command(Command::Snapshot).await.unwrap();
    assert!(!after.accounts.iter().any(|account| account.identity.id == "alice"));
    assert_eq!(read(root.path().join("bob/file.bin")).await.unwrap(), ORIGINAL);
    assert_eq!(cloud.effects("alice"), before, "disconnect must make no provider request");
    assert_eq!(cloud.bytes("alice", "file"), ORIGINAL);
    assert_eq!(std::fs::read(destination.join(&local.file)).unwrap(), SAVED);
    engine.command(Command::Quit).await.unwrap();
    drop(engine);
    assert!(secrets.load("alice").is_err());
    assert_eq!(secrets.load("bob").unwrap().access_token, "bob");
    let restarted = open_with_secrets(&database, &cloud, &secrets);
    assert!(!restarted.command(Command::Snapshot).await.unwrap().accounts.iter().any(|account| account.identity.id == "alice"));
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted, "bob").await;
    assert_eq!(read(root.path().join("bob/file.bin")).await.unwrap(), ORIGINAL);
    restarted.command(Command::Quit).await.unwrap();
}

async fn review(engine: &Engine, id: &str) -> DisconnectReview {
    reviewed(&engine.command(Command::ReviewDisconnect { account_id: id.into() }).await.unwrap(), id)
}
async fn export(engine: &Engine, review: &DisconnectReview, destination: &Path) -> anyhow::Result<Snapshot> {
    engine.command(Command::ExportDisconnect { account_id: review.identity.id.clone(), review: review.revision.clone(), destination: destination.into() }).await
}
async fn disconnect(engine: &Engine, review: &DisconnectReview) -> anyhow::Result<Snapshot> {
    engine.command(Command::Disconnect { account_id: review.identity.id.clone(), review: review.revision.clone() }).await
}
fn manifest(destination: &Path) -> DisconnectManifest {
    serde_json::from_slice(&std::fs::read(destination.join("manifest.json")).unwrap()).unwrap()
}
fn assert_recovered(destination: &Path, id: &str, bytes: &[u8]) {
    let manifest = manifest(destination);
    assert_eq!(manifest.identity.id, "alice");
    assert!(manifest.contents.iter().any(|content| content.entry.id == id && std::fs::read(destination.join(&content.file)).unwrap() == bytes), "recoverable {id} contents absent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clean_disconnect_refuses_busy_handles_and_never_touches_other_identity() {
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(); let secrets = Arc::new(Secrets::default());
    let engine = open_with_secrets(&root.path().join("state.sqlite"), &cloud, &secrets);
    connect(&engine, "alice", &root.path().join("alice")).await;
    connect(&engine, "bob", &root.path().join("bob")).await;
    pause(&engine, "alice", true).await; pause(&engine, "bob", true).await;
    let path = root.path().join("alice/file.bin");
    let busy = tokio::task::spawn_blocking(move || std::fs::File::open(path).unwrap()).await.unwrap();
    let reviewed = review(&engine, "alice").await;
    let error = disconnect(&engine, &reviewed).await.unwrap_err().to_string();
    assert!(error.contains("busy") || error.contains("safe unmount"), "{error}");
    assert_eq!(secrets.load("alice").unwrap().access_token, "alice");
    assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), ORIGINAL);
    drop(busy);
    let before = cloud.effects("alice");
    disconnect(&engine, &review(&engine, "alice").await).await.unwrap();
    assert_eq!(cloud.effects("alice"), before);
    assert!(secrets.load("alice").is_err());
    assert_eq!(secrets.load("bob").unwrap().access_token, "bob");
    assert_eq!(read(root.path().join("bob/file.bin")).await.unwrap(), ORIGINAL);
    assert_eq!(cloud.bytes("alice", "file"), ORIGINAL);
    assert_eq!(cloud.bytes("bob", "file"), ORIGINAL);
    engine.command(Command::Quit).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unsafe_failed_or_changed_export_never_authorizes_losing_pending_bytes() {
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(); let secrets = Arc::new(Secrets::default());
    let engine = open_with_secrets(&root.path().join("state.sqlite"), &cloud, &secrets);
    connect(&engine, "alice", &root.path().join("alice")).await;
    assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), ORIGINAL);
    offline(&engine, "alice", true).await;
    save(root.path().join("alice/file.bin"), SAVED).await;
    let reviewed = review(&engine, "alice").await;
    let collision = root.path().join("collision"); std::fs::create_dir(&collision).unwrap();
    let symlink = root.path().join("symlink"); std::os::unix::fs::symlink(&collision, &symlink).unwrap();
    for path in [collision, symlink.clone(), symlink.join("nested"), root.path().join("missing/export"), root.path().join("../unsafe-export"), root.path().join("alice/export"), root.path().join("state.cache/export")] {
        assert!(export(&engine, &reviewed, &path).await.is_err(), "unsafe export accepted: {}", path.display());
        assert!(review(&engine, "alice").await.export.is_none());
        assert!(disconnect(&engine, &reviewed).await.is_err());
        assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), SAVED);
        assert!(secrets.load("alice").is_ok());
    }
    let destination = root.path().join("valid-export"); export(&engine, &reviewed, &destination).await.unwrap();
    let content = manifest(&destination).contents.remove(0);
    std::fs::write(destination.join(&content.file), b"corrupted export").unwrap();
    assert!(disconnect(&engine, &reviewed).await.unwrap_err().to_string().contains("changed"));
    assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), SAVED);
    assert!(secrets.load("alice").is_ok());
    engine.command(Command::Quit).await.unwrap();
}

struct Space(AtomicBool);
impl DiskSpace for Space {
    fn available_bytes(&self, _: &Path) -> std::io::Result<u64> { Ok(if self.0.load(Ordering::SeqCst) { 0 } else { 1024 * 1024 * 1024 }) }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn insufficient_disk_and_new_mounted_work_invalidate_disconnect_approval() {
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(); let secrets = Arc::new(Secrets::default()); let disk = Arc::new(Space(AtomicBool::new(false)));
    let engine = Engine::open_with_disk_space(&root.path().join("state.sqlite"), Dependencies { drive: cloud.clone(), credentials: secrets.clone() }, disk.clone()).unwrap();
    connect(&engine, "alice", &root.path().join("alice")).await;
    assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), ORIGINAL);
    offline(&engine, "alice", true).await; save(root.path().join("alice/file.bin"), SAVED).await;
    let old = review(&engine, "alice").await;
    disk.0.store(true, Ordering::SeqCst);
    assert!(export(&engine, &old, &root.path().join("full")).await.is_err());
    assert!(!root.path().join("full").exists());
    assert!(disconnect(&engine, &old).await.is_err());
    assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), SAVED);
    disk.0.store(false, Ordering::SeqCst);
    let destination = root.path().join("old-export"); export(&engine, &old, &destination).await.unwrap();
    let new_bytes = b"new work after reviewed export\0\xfe";
    save(root.path().join("alice/file.bin"), new_bytes).await;
    assert!(disconnect(&engine, &old).await.unwrap_err().to_string().contains("New work"));
    assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), new_bytes);
    assert_recovered(&destination, "file", SAVED);
    let current = review(&engine, "alice").await;
    assert_ne!(old.revision, current.revision); assert!(current.export.is_none());
    let destination = root.path().join("current-export"); export(&engine, &current, &destination).await.unwrap();
    assert_recovered(&destination, "file", new_bytes);
    disconnect(&engine, &current).await.unwrap();
    assert_eq!(cloud.bytes("alice", "file"), ORIGINAL);
    engine.command(Command::Quit).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conflict_and_namespace_intents_export_real_survivors_without_remote_mutation() {
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new(); let secrets = Arc::new(Secrets::default());
    let engine = open_with_secrets(&root.path().join("state.sqlite"), &cloud, &secrets);
    connect(&engine, "alice", &root.path().join("alice")).await;
    assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), ORIGINAL);
    assert_eq!(read(root.path().join("alice/pin.bin")).await.unwrap(), ORIGINAL);
    offline(&engine, "alice", true).await; save(root.path().join("alice/file.bin"), SAVED).await;
    let from = root.path().join("alice/pin.bin"); let to = root.path().join("alice/renamed.bin");
    tokio::task::spawn_blocking(move || std::fs::rename(from, to).unwrap()).await.unwrap();
    cloud.replace("alice", "file", REMOTE);
    pause(&engine, "alice", true).await; offline(&engine, "alice", false).await;
    check(&engine, "alice").await;
    wait(&engine, |snapshot| !account(snapshot, "alice").conflicts.is_empty()).await;
    engine.command(Command::ReviewConflict { account_id: "alice".into(), entry_id: "file".into() }).await.unwrap();
    offline(&engine, "alice", true).await;
    let reviewed = review(&engine, "alice").await;
    assert!(reviewed.conflicts > 0 && reviewed.namespace_changes > 0);
    assert!(disconnect(&engine, &reviewed).await.is_err());
    let destination = root.path().join("conflict-export"); export(&engine, &reviewed, &destination).await.unwrap();
    assert_recovered(&destination, "file", SAVED);
    let manifest = manifest(&destination);
    assert!(manifest.conflicts.iter().any(|conflict| conflict.entry_id == "file"));
    assert!(manifest.namespace_changes.iter().any(|change| change.entry_id == "pin" && change.desired.as_ref().is_some_and(|entry| entry.name == "renamed.bin")));
    let before = cloud.effects("alice"); disconnect(&engine, &reviewed).await.unwrap();
    assert_eq!(cloud.effects("alice"), before);
    assert_eq!(cloud.bytes("alice", "file"), REMOTE);
    assert_eq!(cloud.bytes("alice", "pin"), ORIGINAL);
    engine.command(Command::Quit).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn interrupted_credential_removal_restarts_fenced_with_identity_and_bytes_intact() {
    let root = tempfile::tempdir().unwrap(); let database = root.path().join("state.sqlite");
    let cloud = Cloud::new(); let secrets = Arc::new(Secrets::default());
    let engine = open_with_secrets(&database, &cloud, &secrets);
    connect(&engine, "alice", &root.path().join("alice")).await;
    connect(&engine, "bob", &root.path().join("bob")).await;
    assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), ORIGINAL);
    offline(&engine, "alice", true).await; save(root.path().join("alice/file.bin"), SAVED).await;
    let reviewed = review(&engine, "alice").await; let destination = root.path().join("recovery");
    export(&engine, &reviewed, &destination).await.unwrap(); secrets.fail_remove.store(true, Ordering::SeqCst);
    assert!(disconnect(&engine, &reviewed).await.unwrap_err().to_string().contains("locked keyring"));
    assert_eq!(secrets.load("alice").unwrap().access_token, "alice");
    assert_eq!(read(root.path().join("bob/file.bin")).await.unwrap(), ORIGINAL);
    let held = engine.command(Command::Snapshot).await.unwrap(); assert_eq!(held.disconnect_removals[0].identity.id, "alice");
    assert!(!held.notifications.problems.iter().any(|problem| problem.account_id == "alice"), "fenced recovery evidence must not project new background problems");
    assert!(engine.command(Command::Mount { account_id: "alice".into() }).await.is_err());
    engine.command(Command::Quit).await.unwrap(); drop(engine);
    let engine = open_with_secrets(&database, &cloud, &secrets); engine.resume_mounts().await.unwrap(); mounted(&engine, "bob").await;
    assert_eq!(read(root.path().join("bob/file.bin")).await.unwrap(), ORIGINAL);
    let held = review(&engine, "alice").await; assert!(held.removing);
    assert_eq!(held.identity.email, "alice@example.test"); assert_recovered(&destination, "file", SAVED);
    assert!(engine.command(Command::Mount { account_id: "alice".into() }).await.is_err());
    secrets.fail_remove.store(false, Ordering::SeqCst); disconnect(&engine, &held).await.unwrap();
    assert!(secrets.load("alice").is_err()); assert_eq!(secrets.load("bob").unwrap().access_token, "bob");
    assert_eq!(cloud.bytes("alice", "file"), ORIGINAL); assert_eq!(cloud.bytes("bob", "file"), ORIGINAL);
    engine.command(Command::Quit).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_control_caller_does_not_cancel_admitted_removal_or_block_other_accounts() {
    let root = tempfile::tempdir().unwrap(); let cloud = Cloud::new(); let secrets = Arc::new(Secrets::default());
    let engine = open_with_secrets(&root.path().join("state.sqlite"), &cloud, &secrets);
    connect(&engine, "alice", &root.path().join("alice")).await; connect(&engine, "bob", &root.path().join("bob")).await;
    let reviewed = review(&engine, "alice").await;
    let gate = Arc::new(RemovalGate { entered: tokio::sync::Notify::new(), released: (Mutex::new(false), std::sync::Condvar::new()) });
    *secrets.remove_gate.lock().unwrap() = Some(gate.clone());
    let caller = tokio::spawn({ let engine = engine.clone(); async move { disconnect(&engine, &reviewed).await } });
    tokio::time::timeout(std::time::Duration::from_secs(8), gate.entered.notified()).await.unwrap();
    caller.abort();
    assert!(secrets.load("alice").is_ok(), "never report removal while keyring is unsettled");
    assert_eq!(read(root.path().join("bob/file.bin")).await.unwrap(), ORIGINAL);
    save(root.path().join("bob/file.bin"), b"other account remains usable").await;
    engine.command(Command::Unmount { account_id: "bob".into() }).await.unwrap();
    wait(&engine, |snapshot| account(snapshot, "bob").mount == MountState::Unmounted).await;
    engine.command(Command::Mount { account_id: "bob".into() }).await.unwrap(); mounted(&engine, "bob").await;
    cloud.next_identity("carol");
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    wait(&engine, |snapshot| !snapshot.authorizing && snapshot.accounts.iter().any(|account| account.identity.id == "carol")).await;
    assert_eq!(secrets.load("carol").unwrap().access_token, "carol");
    let error = engine.command(Command::Quit).await.unwrap_err().to_string();
    assert!(error.contains("in flight"), "{error}");
    assert!(secrets.load("alice").is_ok());
    assert_eq!(read(root.path().join("bob/file.bin")).await.unwrap(), b"other account remains usable");
    { *gate.released.0.lock().unwrap() = true; gate.released.1.notify_one(); }
    wait(&engine, |snapshot| !snapshot.accounts.iter().any(|account| account.identity.id == "alice")).await;
    assert!(secrets.load("alice").is_err()); assert!(secrets.load("bob").is_ok());
    engine.command(Command::Quit).await.unwrap();
}
