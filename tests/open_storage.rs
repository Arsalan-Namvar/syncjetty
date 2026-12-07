mod support;
use async_trait::async_trait;
use std::{collections::HashMap, os::unix::fs::PermissionsExt, sync::{Arc, Mutex}};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Vault(Mutex<HashMap<String, Credentials>>);
impl CredentialStore for Vault {
    fn remove(&self, id: &str) -> anyhow::Result<()> { self.0.lock().unwrap().remove(id); Ok(()) }
    fn load(&self, id: &str) -> anyhow::Result<Credentials> { self.0.lock().unwrap().get(id).cloned().ok_or_else(|| anyhow::anyhow!("Missing credentials")) }
    fn save(&self, id: &str, value: &Credentials) -> anyhow::Result<()> { self.0.lock().unwrap().insert(id.into(), value.clone()); Ok(()) }
}
#[derive(Default)]
struct Provider(Mutex<usize>);
#[async_trait]
impl Drive for Provider {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        let mut count = self.0.lock().unwrap(); *count += 1;
        let id = format!("account-{count}");
        Ok((Identity { id: id.clone(), email: format!("{id}@example.test"), name: id.clone(), root_id: format!("root-{id}") }, Credentials { access_token: id.clone(), refresh_token: id }))
    }
    async fn refresh(&self, value: &Credentials) -> Result<Credentials, ProviderError> { Ok(value.clone()) }
    async fn verify_scope(&self, _: &Credentials, _: &str) -> Result<(), ProviderError> { Ok(()) }
    async fn list(&self, _: &Credentials, _: &str, _: Option<&str>) -> Result<Page, ProviderError> { Ok(Page { entries: vec![], next_page: None, incomplete: false }) }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("cursor".into()) }
    async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> { Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("cursor".into()) }) }
    async fn inspect(&self, _: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        Ok(RemoteFile {
            entry: Entry { id: id.into(), name: "My Drive".into(), mime_type: "application/vnd.google-apps.folder".into(), parents: vec![], modified_time: None, size: None, version: Some("1".into()), content_revision: None, access: None, shortcut: None },
            revision: "root-revision".into(), can_edit: true, can_add_children: true,
        })
    }
}
async fn mounted(engine: &Engine, id: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            match &snapshot.accounts.iter().find(|a| a.identity.id == id).unwrap().mount {
                MountState::Mounted => break,
                MountState::Failed(error) => panic!("Real FUSE mount required: {error}"),
                _ => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
            }
        }
    }).await.unwrap();
}
async fn notice(engine: &Engine, needle: &str) -> String {
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        loop {
            let notice = engine.command(Command::Snapshot).await.unwrap().notice.unwrap_or_default();
            if notice.contains(needle) { return notice; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.unwrap()
}

// A subprocess owns PATH: no process-global environment mutation races other tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opens_only_selected_live_mount_and_preserves_pending_saves() {
    if std::env::var_os("SYNCJETTY_STORAGE_CHILD").is_none() {
        let temp = tempfile::tempdir().unwrap();
        let opener = temp.path().join("xdg-open");
        std::fs::write(&opener, "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$SYNCJETTY_STORAGE_LOG\"\nif [ -f \"$SYNCJETTY_STORAGE_GATE\" ]; then\n  : > \"$SYNCJETTY_STORAGE_READY\"\n  while [ -f \"$SYNCJETTY_STORAGE_GATE\" ]; do sleep 0.01; done\n  cat \"$1/unsent.txt\" > \"$SYNCJETTY_STORAGE_READ\" || exit 5\nfi\nif [ -f \"$SYNCJETTY_STORAGE_FAIL\" ]; then exit 4; fi\n").unwrap();
        std::fs::set_permissions(&opener, std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "opens_only_selected_live_mount_and_preserves_pending_saves", "--nocapture"])
            .env("SYNCJETTY_STORAGE_CHILD", "1")
            .env("SYNCJETTY_STORAGE_LOG", temp.path().join("opened"))
            .env("SYNCJETTY_STORAGE_FAIL", temp.path().join("fail"))
            .env("SYNCJETTY_STORAGE_GATE", temp.path().join("gate"))
            .env("SYNCJETTY_STORAGE_READY", temp.path().join("ready"))
            .env("SYNCJETTY_STORAGE_READ", temp.path().join("read"))
            .env("PATH", format!("{}:{}", temp.path().display(), std::env::var("PATH").unwrap_or_default()))
            .output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state");
    let dependencies = Dependencies { drive: Arc::new(Provider::default()), credentials: Arc::new(Vault::default()) };
    let engine = Engine::open(&database, Dependencies { drive: dependencies.drive.clone(), credentials: dependencies.credentials.clone() }).unwrap();
    assert!(engine.command(Command::OpenStorage { account_id: "missing".into() }).await.unwrap_err().to_string().contains("Unknown account"));
    for id in ["account-1", "account-2"] {
        engine.command(Command::Connect { reconnect: None }).await.unwrap(); support::settled(&engine).await;
        assert!(engine.command(Command::OpenStorage { account_id: id.into() }).await.is_err());
        engine.command(Command::Activate { account_id: id.into(), mount_path: temp.path().join(id), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
        mounted(&engine, id).await;
        engine.command(Command::Browse { account_id: id.into(), folder_id: format!("root-{id}"), more: false }).await.unwrap();
        support::settled(&engine).await;
        let root = temp.path().join(id);
        tokio::task::spawn_blocking(move || std::fs::read_dir(root).unwrap().collect::<Vec<_>>()).await.unwrap();
        engine.command(Command::SetOffline { account_id: id.into(), offline: true }).await.unwrap();
    }
    let mount = temp.path().join("account-2");
    let saved = mount.join("unsent.txt");
    tokio::task::spawn_blocking(move || std::fs::write(saved, b"durable pending contents")).await.unwrap().unwrap();
    let pending = serde_json::to_value(engine.command(Command::Snapshot).await.unwrap().accounts[1].uploads.clone()).unwrap();
    assert!(!pending.as_array().unwrap().is_empty());
    let approved = engine.command(Command::Snapshot).await.unwrap().accounts[1].clone();
    let log = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_STORAGE_LOG").unwrap());
    let unmounted = std::process::Command::new("fusermount3").arg("-u").arg(&mount).output().unwrap();
    assert!(unmounted.status.success(), "{}", String::from_utf8_lossy(&unmounted.stderr));
    assert!(engine.command(Command::OpenStorage { account_id: "account-2".into() }).await.is_err());
    assert!(!log.exists(), "The exposed backing directory must never reach the opener");
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !matches!(engine.command(Command::Snapshot).await.unwrap().accounts[1].mount, MountState::Unmounted) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(matches!(snapshot.accounts[0].mount, MountState::Mounted));
    let other_mount = temp.path().join("account-1");
    tokio::task::spawn_blocking(move || std::fs::read_dir(other_mount).unwrap().collect::<Result<Vec<_>, _>>().unwrap()).await.unwrap();
    // Foreign contents in the still-approved directory cannot be adopted or hidden.
    let sentinel = mount.join("foreign.txt");
    std::fs::write(&sentinel, b"unrelated local contents").unwrap();
    engine.command(Command::Mount { account_id: "account-2".into() }).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !matches!(engine.command(Command::Snapshot).await.unwrap().accounts[1].mount, MountState::Failed(_)) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    assert!(engine.command(Command::OpenStorage { account_id: "account-2".into() }).await.is_err());
    assert!(!log.exists());
    assert_eq!(std::fs::read(&sentinel).unwrap(), b"unrelated local contents");
    let refused = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(refused.accounts[1].mount_identity, approved.mount_identity);
    assert_eq!(refused.accounts[1].mount_path, approved.mount_path);
    assert_eq!(refused.accounts[1].activated, approved.activated);
    assert!(refused.accounts[1].work_offline);
    assert_eq!(serde_json::to_value(&refused.accounts[1].uploads).unwrap(), pending);
    std::fs::remove_file(sentinel).unwrap();
    engine.command(Command::Mount { account_id: "account-2".into() }).await.unwrap();
    mounted(&engine, "account-2").await;
    let saved = mount.join("unsent.txt");
    assert_eq!(tokio::task::spawn_blocking(move || std::fs::read(saved)).await.unwrap().unwrap(), b"durable pending contents");
    engine.command(Command::OpenStorage { account_id: "account-2".into() }).await.unwrap();
    notice(&engine, "Open storage requested").await;
    // Only the live, recovered mount may be passed to the opener.
    assert_eq!(std::fs::read_to_string(&log).unwrap(), format!("{}\n", mount.display()));
    std::fs::write(std::env::var_os("SYNCJETTY_STORAGE_FAIL").unwrap(), b"").unwrap();
    let gate = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_STORAGE_GATE").unwrap());
    let ready = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_STORAGE_READY").unwrap());
    std::fs::write(&gate, b"").unwrap();
    engine.command(Command::OpenStorage { account_id: "account-2".into() }).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !ready.exists() { tokio::time::sleep(std::time::Duration::from_millis(5)).await; }
    }).await.unwrap();
    engine.command(Command::Unmount { account_id: "account-2".into() }).await.unwrap();
    notice(&engine, "while its storage opener is running").await;
    assert!(matches!(engine.command(Command::Snapshot).await.unwrap().accounts[1].mount, MountState::Mounted));
    let refused = engine.command(Command::Quit).await.unwrap_err().to_string();
    assert!(refused.contains("account-2") && refused.contains("opener") && refused.contains("remains running"), "{refused}");
    assert!(matches!(engine.command(Command::Snapshot).await.unwrap().accounts[1].mount, MountState::Mounted));
    // A long-running opener must not hold the global lifecycle lock.
    engine.command(Command::Unmount { account_id: "account-1".into() }).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount, MountState::Unmounted) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    std::fs::remove_file(gate).unwrap();
    let failure = notice(&engine, "Open storage failed").await;
    assert!(failure.contains("account-2") && failure.contains("default application"), "{failure}");
    assert_eq!(std::fs::read(std::env::var_os("SYNCJETTY_STORAGE_READ").unwrap()).unwrap(), b"durable pending contents");
    assert_eq!(serde_json::to_value(engine.command(Command::Snapshot).await.unwrap().accounts[1].uploads.clone()).unwrap(), pending);
    let unmounted = std::process::Command::new("fusermount3").arg("-u").arg(&mount).output().unwrap();
    assert!(unmounted.status.success(), "{}", String::from_utf8_lossy(&unmounted.stderr));
    assert!(engine.command(Command::OpenStorage { account_id: "account-2".into() }).await.is_err());
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !matches!(engine.command(Command::Snapshot).await.unwrap().accounts[1].mount, MountState::Unmounted) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    // Replacing an externally unmounted approved directory must not adopt a new identity.
    std::fs::rename(&mount, temp.path().join("old-directory")).unwrap();
    std::fs::create_dir(&mount).unwrap();
    let replacement_sentinel = mount.join("replacement.txt");
    engine.command(Command::Mount { account_id: "account-2".into() }).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if matches!(engine.command(Command::Snapshot).await.unwrap().accounts[1].mount, MountState::Failed(_)) { break; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    std::fs::write(&replacement_sentinel, b"replacement directory contents").unwrap();
    assert!(engine.command(Command::OpenStorage { account_id: "account-2".into() }).await.is_err());
    assert_eq!(std::fs::read_to_string(log).unwrap(), format!("{0}\n{0}\n", mount.display()));
    assert_eq!(std::fs::read(&replacement_sentinel).unwrap(), b"replacement directory contents");
    let refused = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(refused.accounts[1].mount_identity, approved.mount_identity);
    assert_eq!(refused.accounts[1].mount_path, approved.mount_path);
    assert_eq!(refused.accounts[1].activated, approved.activated);
    assert_eq!(serde_json::to_value(&refused.accounts[1].uploads).unwrap(), pending);
    assert!(engine.shutdown().await);
    assert!(engine.command(Command::OpenStorage { account_id: "account-2".into() }).await.is_err());
    drop(engine);
    let engine = Engine::open(&database, dependencies).unwrap();
    assert!(engine.command(Command::OpenStorage { account_id: "account-2".into() }).await.is_err());
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(serde_json::to_value(&retained.accounts[1].uploads).unwrap(), pending);
    assert_eq!(retained.accounts[1].mount_identity, approved.mount_identity);
    assert_eq!(retained.accounts[1].mount_path, approved.mount_path);
    assert_eq!(retained.accounts[1].activated, approved.activated);
    assert_eq!(std::fs::read(&replacement_sentinel).unwrap(), b"replacement directory contents");
    assert!(engine.shutdown().await);
}
