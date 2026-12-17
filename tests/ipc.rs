use async_trait::async_trait;
use std::{sync::Arc, process::Command as Process};
use syncjetty::*;
use tokio_util::sync::CancellationToken;
struct Provider;
#[async_trait]
impl Drive for Provider {
    async fn verify_scope(&self, _: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if folder == "root" { Ok(()) } else { Err(ProviderError::NotFound) }
    }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("baseline".into()) }
    async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("caught-up".into()) })
    }
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        Ok((Identity { id: "account".into(), email: "account@example.test".into(), name: "Account".into(), root_id: "root".into() }, Credentials { access_token: "access".into(), refresh_token: "refresh".into() }))
    }
    async fn refresh(&self, value: &Credentials) -> Result<Credentials, ProviderError> { Ok(value.clone()) }
    async fn list(&self, _: &Credentials, _: &str, page: Option<&str>) -> Result<Page, ProviderError> {
        let page: usize = page.unwrap_or("0").parse().unwrap();
        Ok(Page { entries: (0..1000).map(|index| Entry { shortcut: None, id: format!("{page}-{index}"), name: format!("{page}-{index}-{}", "x".repeat(240)), mime_type: "text/plain".into(), parents: vec!["root".into()], modified_time: None, size: None, version: None, content_revision: None, access: None }).collect(), next_page: (page < 14).then(|| (page + 1).to_string()), incomplete: false })
    }
}
struct Gate {
    armed: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Semaphore,
}
impl Default for Gate {
    fn default() -> Self {
        Self { armed: std::sync::atomic::AtomicBool::new(false), entered: tokio::sync::Notify::new(), release: tokio::sync::Semaphore::new(0) }
    }
}
impl Gate {
    fn arm(&self) { self.armed.store(true, std::sync::atomic::Ordering::SeqCst); }
    async fn pass(&self) {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.acquire().await.unwrap().forget();
        }
    }
}

struct ResponsiveDrive { listing: Gate, download: Gate }
impl ResponsiveDrive {
    fn entry(id: &str) -> Entry {
        Entry { id: id.into(), name: if id == "root" { "My Drive" } else { "saved.bin" }.into(),
            mime_type: if id == "root" { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(),
            parents: if id == "root" { vec![] } else { vec!["root".into()] }, size: Some("5".into()),
            modified_time: None, version: Some("1".into()), content_revision: Some("1".into()), access: None, shortcut: None }
    }
}
#[async_trait]
impl Drive for ResponsiveDrive {
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> { Provider.authorize(CancellationToken::new()).await }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> { Ok(credentials.clone()) }
    async fn verify_scope(&self, _: &Credentials, _: &str) -> Result<(), ProviderError> { Ok(()) }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("baseline".into()) }
    async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> { Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("current".into()) }) }
    async fn list(&self, _: &Credentials, _: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        self.listing.pass().await;
        Ok(Page { entries: vec![Self::entry("file")], next_page: None, incomplete: false })
    }
    async fn inspect(&self, _: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        Ok(RemoteFile { entry: Self::entry(id), revision: "etag-1".into(), can_edit: true, can_add_children: true })
    }
    async fn download(&self, _: &Credentials, _: &Entry, destination: &std::path::Path) -> Result<(), ProviderError> {
        std::fs::write(destination, b"saved").unwrap();
        self.download.pass().await;
        Ok(())
    }
}
struct ResponsiveVault { load: Gate, failed: std::sync::atomic::AtomicBool }
impl CredentialStore for ResponsiveVault {
    fn load(&self, _: &str) -> anyhow::Result<Credentials> {
        tokio::runtime::Handle::current().block_on(self.load.pass());
        anyhow::ensure!(!self.failed.load(std::sync::atomic::Ordering::SeqCst), "Controlled locked credential store; retry after unlocking");
        Ok(Credentials { access_token: "access".into(), refresh_token: "refresh".into() })
    }
    fn save(&self, _: &str, _: &Credentials) -> anyhow::Result<()> { Ok(()) }
    fn remove(&self, _: &str) -> anyhow::Result<()> { Ok(()) }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_stays_responsive_during_gated_mount_discovery_pin_and_credentials() {
    if std::env::var_os("SYNCJETTY_RESPONSIVE_IPC_CHILD").is_none() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = temp.path().join("runtime");
        std::fs::create_dir(&runtime).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = Process::new(std::env::current_exe().unwrap())
            .args(["--exact", "health_stays_responsive_during_gated_mount_discovery_pin_and_credentials", "--nocapture"])
            .env("SYNCJETTY_RESPONSIVE_IPC_CHILD", "1").env("XDG_RUNTIME_DIR", runtime)
            .env("XDG_STATE_HOME", temp.path().join("state")).env("SYNCJETTY_MOUNT", temp.path().join("mount")).output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }
    let drive = Arc::new(ResponsiveDrive { listing: Gate::default(), download: Gate::default() });
    let vault = Arc::new(ResponsiveVault { load: Gate::default(), failed: std::sync::atomic::AtomicBool::new(false) });
    let daemon = ipc::Daemon::acquire().unwrap();
    let cache = daemon.state_path().with_extension("cache");
    let engine = Engine::open(daemon.state_path(), Dependencies { drive: drive.clone(), credentials: vault.clone() }).unwrap();
    let serving = tokio::spawn(daemon.serve(engine));
    let client = ipc::Client::new().unwrap();
    client.request(Command::Connect { reconnect: None }).await.unwrap(); settle(&client).await;
    let mount: std::path::PathBuf = std::env::var_os("SYNCJETTY_MOUNT").unwrap().into();
    vault.load.arm();
    client.request(Command::Activate { account_id: "account".into(), mount_path: mount.clone(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), vault.load.entered.notified()).await.unwrap();
    let health = tokio::time::timeout(std::time::Duration::from_millis(500), client.health()).await.unwrap().unwrap();
    assert_eq!(health["accounts"][0]["mount"], "Mounting");
    let snapshot = tokio::time::timeout(std::time::Duration::from_millis(500), client.request(Command::Snapshot)).await.unwrap().unwrap();
    assert_eq!(snapshot.accounts[0].mount, MountState::Mounting);
    assert!(health["accounts"][0].get("listings").is_none(), "Health transferred the full inventory");
    // Fail the owned mount before FUSE admission; this test needs no /dev/fuse.
    std::fs::remove_dir(&mount).unwrap(); std::fs::write(&mount, b"occupied test mount").unwrap();
    vault.load.release.add_permits(1);
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            if client.health().await.unwrap()["accounts"][0]["mount"].get("Failed").is_some() { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    drive.listing.arm();
    client.request(Command::Browse { account_id: "account".into(), folder_id: "root".into(), more: false }).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), drive.listing.entered.notified()).await.unwrap();
    let snapshot = tokio::time::timeout(std::time::Duration::from_millis(500), client.request(Command::Snapshot)).await.unwrap().unwrap();
    assert_eq!(snapshot.accounts[0].listings[0].state, Discovery::Loading);
    tokio::time::timeout(std::time::Duration::from_millis(500), client.health()).await.unwrap().unwrap();
    drive.listing.release.add_permits(1); settle(&client).await;
    drive.download.arm();
    client.request(Command::PinFile { account_id: "account".into(), entry_id: "file".into(), pinned: true }).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), drive.download.entered.notified()).await.unwrap();
    let snapshot = tokio::time::timeout(std::time::Duration::from_millis(500), client.request(Command::Snapshot)).await.unwrap().unwrap();
    assert_eq!(snapshot.accounts[0].pins[0].entry_id, "file");
    tokio::time::timeout(std::time::Duration::from_millis(500), client.health()).await.unwrap().unwrap();
    drive.download.release.add_permits(1);
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            if matches!(client.request(Command::Snapshot).await.unwrap().accounts[0].pins[0].state, PinState::Available { bytes: 5 }) { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    // Actual filesystem failure in Snapshot's former cache-maintenance path.
    // Read-only health must not become unavailable or repair/delete this input.
    let cached = std::fs::read_dir(&cache).unwrap().map(|entry| entry.unwrap().path())
        .find(|path| path.file_name().unwrap().len() == 64).unwrap();
    let retained = cached.with_extension("retained");
    std::fs::rename(&cached, &retained).unwrap();
    std::os::unix::fs::symlink(&mount, &cached).unwrap();
    let snapshot = tokio::time::timeout(std::time::Duration::from_millis(500), client.request(Command::Snapshot)).await.unwrap().unwrap();
    assert_eq!(snapshot.accounts[0].identity.id, "account");
    tokio::time::timeout(std::time::Duration::from_millis(500), client.health()).await.unwrap().unwrap();
    assert!(std::fs::symlink_metadata(&cached).unwrap().file_type().is_symlink(), "Health repaired filesystem inputs");
    assert_eq!(std::fs::read(&retained).unwrap(), b"saved");
    std::fs::remove_file(&cached).unwrap(); std::fs::rename(&retained, &cached).unwrap();
    vault.failed.store(true, std::sync::atomic::Ordering::SeqCst);
    vault.load.arm();
    client.request(Command::SyncNow { account_id: "account".into() }).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), vault.load.entered.notified()).await.unwrap();
    let snapshot = tokio::time::timeout(std::time::Duration::from_millis(500), client.request(Command::Snapshot)).await.unwrap().unwrap();
    assert_eq!(snapshot.accounts[0].pins[0].entry_id, "file");
    tokio::time::timeout(std::time::Duration::from_millis(500), client.health()).await.unwrap().unwrap();
    vault.load.release.add_permits(1);
    let snapshot = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let snapshot = client.request(Command::Snapshot).await.unwrap();
            if !snapshot.accounts[0].checking && snapshot.accounts[0].check_error.is_some() { break snapshot; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let check_error = snapshot.accounts[0].check_error.as_deref().unwrap();
    assert!(check_error.contains("Unlock the desktop keyring"), "{check_error}");
    assert!(check_error.contains("retry or reconnect"), "{check_error}");
    assert!(check_error.contains("Pending work retained"), "{check_error}");
    let health = tokio::time::timeout(std::time::Duration::from_millis(500), client.health()).await.unwrap().unwrap();
    assert_eq!(health["accounts"][0]["pending_uploads"], 0);
    assert_eq!(snapshot.accounts[0].pins[0].entry_id, "file");
    client.request(Command::Quit).await.unwrap(); serving.await.unwrap().unwrap();
}

struct Vault;
impl CredentialStore for Vault {
    fn remove(&self, _: &str) -> anyhow::Result<()> { anyhow::bail!("Stateless IPC fixture does not support account removal") }
    fn load(&self, _: &str) -> anyhow::Result<Credentials> { Ok(Credentials { access_token: "access".into(), refresh_token: "refresh".into() }) }
    fn save(&self, _: &str, _: &Credentials) -> anyhow::Result<()> { Ok(()) }
}
async fn settle(client: &ipc::Client) -> Snapshot {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            let state = client.request(Command::Snapshot).await.unwrap();
            if !state.authorizing && !state.accounts.iter().flat_map(|a| &a.listings).any(|l| l.state == Discovery::Loading) { return state; }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }).await.unwrap()
}
#[tokio::test]
async fn large_paginated_inventory_remains_controllable_after_restart() {
    if std::env::var_os("SYNCJETTY_IPC_CHILD").is_none() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = temp.path().join("runtime");
        std::fs::create_dir(&runtime).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let output = Process::new(std::env::current_exe().unwrap()).args(["--exact", "large_paginated_inventory_remains_controllable_after_restart", "--nocapture"])
            .env("SYNCJETTY_IPC_CHILD", "1").env("XDG_RUNTIME_DIR", runtime).env("XDG_STATE_HOME", temp.path().join("state")).env("SYNCJETTY_MOUNT", temp.path().join("mount")).output().unwrap();
        assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }
    let deps = || Dependencies { drive: Arc::new(Provider), credentials: Arc::new(Vault) };
    let daemon = ipc::Daemon::acquire().unwrap();
    let path = daemon.state_path().to_owned();
    let engine = Engine::open(&path, deps()).unwrap();
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    let mut snapshot = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            if !snapshot.authorizing { break snapshot; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert!(engine.shutdown().await);
    drop(engine);
    // This regression exercises oversized IPC responses and restart retention,
    // not discovery throughput or competing background ownership of pagination.
    let credentials = Vault.load("account").unwrap();
    let mut entries = Vec::with_capacity(15_000);
    let mut page = None;
    loop {
        let listing = Provider.list(&credentials, "root", page.as_deref()).await.unwrap();
        entries.extend(listing.entries);
        page = listing.next_page;
        if page.is_none() { break; }
    }
    let mount: std::path::PathBuf = std::env::var_os("SYNCJETTY_MOUNT").unwrap().into();
    std::fs::create_dir(&mount).unwrap();
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(&mount).unwrap();
    let account = &mut snapshot.accounts[0];
    account.activated = true;
    account.paused = true;
    account.mount_path = mount;
    account.mount_identity = Some((metadata.dev(), metadata.ino()));
    account.listings.push(Listing {
        folder_id: "root".into(), entries, state: Discovery::Complete,
        next_page: None, last_success: None, incomplete: false,
        change_cursor: Some("caught-up".into()), retry_cursor: None,
        replay_pending: false, namespace_verified: false,
        duplicate_names: Default::default(), verified_names: Default::default(),
        represented_collisions: Default::default(),
    });
    rusqlite::Connection::open(&path).unwrap().execute("UPDATE state SET snapshot=?1 WHERE id=1", [serde_json::to_string(&snapshot).unwrap()]).unwrap();
    let engine = Engine::open(&path, deps()).unwrap();
    let task = tokio::spawn(daemon.serve(engine.clone()));
    let client = ipc::Client::new().unwrap();
    let snapshot = client.request(Command::Snapshot).await.unwrap();
    assert!(serde_json::to_vec(&snapshot).unwrap().len() > 4 * 1024 * 1024);
    assert_eq!(snapshot.accounts[0].listings[0].entries.last().unwrap().id, "14-999");
    let assert_health = |health: &serde_json::Value, snapshot: &Snapshot| {
        assert_eq!(health["accounts"].as_array().unwrap().len(), snapshot.accounts.len());
        let account = &health["accounts"][0];
        let expected = &snapshot.accounts[0];
        assert_eq!(account["identity"], serde_json::to_value(&expected.identity).unwrap());
        assert_eq!(account["activated"], true);
        let mount = serde_json::to_value(&expected.mount).unwrap();
        assert!(account["mount"] == mount || (mount == "Mounting" && account["mount"] == "Mounted"), "Unexpected mount transition: {mount} → {}", account["mount"]);
        assert_eq!(account["paused"], expected.paused);
        assert_eq!(account["work_offline"], expected.work_offline);
        assert_eq!(account["needs_reconnect"], expected.needs_reconnect);
        assert_eq!(account["pending_uploads"], 0);
        assert_eq!(account["pending_conflicts"], 0);
        assert_eq!(account["held_operations"], 0);
        for field in ["listings", "pins", "downloads", "uploads", "conflicts", "namespace_changes"] {
            assert!(account.get(field).is_none(), "Health included inventory field {field}");
        }
        assert!(serde_json::to_vec(health).unwrap().len() < 4 * 1024 * 1024);
    };
    let health = tokio::time::timeout(std::time::Duration::from_secs(2), client.health()).await.unwrap().unwrap();
    assert_health(&health, &snapshot);
    let controlled = client.request(Command::Cancel).await.unwrap();
    assert_eq!(controlled.accounts[0].listings[0].entries.len(), 15_000);
    client.request(Command::Quit).await.unwrap();
    task.await.unwrap().unwrap();
    let daemon = ipc::Daemon::acquire().unwrap();
    let engine = Engine::open(&path, deps()).unwrap();
    let task = tokio::spawn(daemon.serve(engine.clone()));
    let retained = client.request(Command::Cancel).await.unwrap();
    assert_eq!(retained.accounts[0].listings[0].entries.last().unwrap().name, format!("14-999-{}", "x".repeat(240)));
    assert_eq!(retained.accounts[0].listings[0].state, Discovery::Complete);
    let health = tokio::time::timeout(std::time::Duration::from_secs(2), client.health()).await.unwrap().unwrap();
    assert_health(&health, &retained);
    let controlled = client.request(Command::Cancel).await.unwrap();
    assert_eq!(controlled.accounts[0].listings[0].entries.len(), 15_000);
    assert_eq!(controlled.accounts[0].listings[0].state, Discovery::Complete);
    client.request(Command::Quit).await.unwrap();
    task.await.unwrap().unwrap();
}
