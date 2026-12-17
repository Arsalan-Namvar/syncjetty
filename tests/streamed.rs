mod support;
use async_trait::async_trait;
use std::{collections::HashMap, sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}}};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

const CONTENT: &[u8] = b"cloud bytes\0\xff\nexactly intact";
#[derive(Default)]
struct Vault {
    values: Mutex<HashMap<String, Credentials>>,
    locked: std::sync::atomic::AtomicBool,
    delay: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    release: (Mutex<bool>, std::sync::Condvar),
}
impl CredentialStore for Vault {
    fn remove(&self, id: &str) -> anyhow::Result<()> { self.values.lock().unwrap().remove(id); Ok(()) }
    fn load(&self, id: &str) -> anyhow::Result<Credentials> {
        if self.locked.load(Ordering::SeqCst) { return Err(CredentialStoreError::Locked.into()); }
        self.values.lock().unwrap().get(id).cloned().ok_or_else(|| anyhow::anyhow!("Missing credentials"))
    }
    fn save(&self, id: &str, value: &Credentials) -> anyhow::Result<()> {
        if self.delay.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            let mut released = self.release.0.lock().unwrap();
            while !*released { released = self.release.1.wait(released).unwrap(); }
        }
        self.values.lock().unwrap().insert(id.into(), value.clone()); Ok(())
    }
}
#[derive(Default)]
struct DriveFixture { transfers: AtomicUsize, interrupted: std::sync::atomic::AtomicBool, offline: std::sync::atomic::AtomicBool, authorizations: AtomicUsize, changed: std::sync::atomic::AtomicBool, fail_folder_once: std::sync::atomic::AtomicBool }
#[async_trait]
impl Drive for DriveFixture {
    async fn verify_scope(&self, _: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if self.offline.load(Ordering::SeqCst) { return Err(ProviderError::Unavailable); }
        if matches!(folder, "root" | "folder") { Ok(()) } else { Err(ProviderError::NotFound) }
    }
    async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        let revision = self.authorizations.fetch_add(1, Ordering::SeqCst) + 1;
        Ok((Identity { id: "account".into(), email: "reader@example.test".into(), name: "Reader".into(), root_id: "root".into() }, Credentials { access_token: "account".into(), refresh_token: revision.to_string() }))
    }
    async fn refresh(&self, value: &Credentials) -> Result<Credentials, ProviderError> {
        if value.refresh_token != self.authorizations.load(Ordering::SeqCst).to_string() { return Err(ProviderError::Unauthorized); }
        Ok(value.clone())
    }
    async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("baseline".into()) }
    async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> { Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("complete".into()) }) }
    async fn list(&self, _: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> {
        if self.offline.load(Ordering::SeqCst) || (folder == "folder" && self.fail_folder_once.swap(false, Ordering::SeqCst)) { return Err(ProviderError::Unavailable); }
        let names = if folder == "folder" { vec![("nested", "nested.bin")] } else if page.is_none() { vec![("folder", "Folder"), ("first", "duplicate"), ("bad", "../unsafe"), ("file", "exact.bin")] } else { vec![("second", "duplicate"), ("denied", "denied.bin"), ("broken", "broken.bin")] };
        Ok(Page { entries: names.into_iter().map(|(id, name)| Entry { shortcut: None, id: id.into(), name: name.into(), mime_type: if id == "folder" { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(), parents: vec![folder.into()], modified_time: None, size: Some(CONTENT.len().to_string()), version: Some("1".into()), content_revision: None, access: None }).collect(), next_page: (folder == "root" && page.is_none()).then(|| "next".into()), incomplete: false })
    }
    async fn inspect(&self, _: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        let (name, parent, folder) = match id {
            "root" => ("Root", "", true),
            "folder" => ("Folder", "root", true),
            "nested" => ("nested.bin", "folder", false),
            "file" => ("exact.bin", "root", false),
            "denied" => ("denied.bin", "root", false),
            "broken" => ("broken.bin", "root", false),
            _ => return Err(ProviderError::NotFound),
        };
        Ok(RemoteFile {
            entry: Entry { shortcut: None, id: id.into(), name: name.into(), mime_type: if folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(), parents: if parent.is_empty() { vec![] } else { vec![parent.into()] }, modified_time: None, size: (!folder).then(|| if id == "file" && self.changed.load(Ordering::SeqCst) { "13".into() } else { CONTENT.len().to_string() }), version: Some(if id == "file" && self.changed.load(Ordering::SeqCst) { "2" } else { "1" }.into()), content_revision: None, access: None },
            revision: "etag-1".into(), can_edit: true, can_add_children: true,
        })
    }
    async fn download(&self, credentials: &Credentials, entry: &Entry, destination: &std::path::Path) -> Result<(), ProviderError> {
        assert_eq!(credentials.access_token, "account");
        self.transfers.fetch_add(1, Ordering::SeqCst);
        if entry.id == "file" && self.changed.load(Ordering::SeqCst) {
            if entry.version.as_deref() != Some("2") { return Err(ProviderError::Conflict); }
            tokio::fs::write(destination, b"latest config").await.unwrap();
            return Ok(());
        }
        if entry.id == "denied" { return Err(ProviderError::Configuration("Permission denied; owner disabled downloading".into())); }
        if entry.id == "broken" && !self.interrupted.swap(true, Ordering::SeqCst) {
            tokio::fs::write(destination, b"partial").await.unwrap();
            return Err(ProviderError::Unavailable);
        }
        tokio::fs::write(destination, CONTENT).await.unwrap(); Ok(())
    }
}
async fn mount_ready(engine: &Engine) -> Snapshot {
    for _ in 0..200 {
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        match &snapshot.accounts[0].mount {
            MountState::Mounted => return snapshot,
            MountState::Failed(error) => panic!("Real FUSE mount failed: {error}"),
            _ => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
        }
    }
    panic!("mount did not finish")
}
async fn read(path: std::path::PathBuf) -> std::io::Result<Vec<u8>> { tokio::task::spawn_blocking(move || std::fs::read(path)).await.unwrap() }

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn actual_mount_lists_identity_holds_and_reads_exact_cached_content_across_restart() {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { eprintln!("SKIPPED real FUSE acceptance by explicit SYNCJETTY_SKIP_FUSE"); return; }
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state.sqlite");
    let mount = temp.path().join("drive");
    let drive = Arc::new(DriveFixture::default());
    let credentials = Arc::new(Vault::default());
    let open = || Engine::open(&database, Dependencies { drive: drive.clone(), credentials: credentials.clone() }).unwrap();
    let engine = open();
    engine.command(Command::Connect { reconnect: None }).await.unwrap(); support::settled(&engine).await;
    engine.command(Command::Activate { account_id: "account".into(), mount_path: mount.clone(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    mount_ready(&engine).await;
    let listed = tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::read_dir(mount).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect::<Vec<_>>() }).await.unwrap();
    assert!(listed.contains(&"exact.bin".into()) && listed.contains(&"Folder".into()));
    assert!(!listed.contains(&"Shared with you".into()));
    assert!(!listed.contains(&"duplicate".into()) && !listed.contains(&"../unsafe".into()));
    assert_eq!(drive.transfers.load(Ordering::SeqCst), 0, "listing must not download contents");
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    let listing = &snapshot.accounts[0].listings[0];
    assert!(listing.entries.iter().filter(|e| e.name == "duplicate").all(|entry| listing.hold_reason(entry).is_some()));
    assert_eq!(read(mount.join("exact.bin")).await.unwrap(), CONTENT);
    assert_eq!(read(mount.join("exact.bin")).await.unwrap(), CONTENT);
    assert_eq!(drive.transfers.load(Ordering::SeqCst), 1);
    engine.command(Command::Browse { account_id: "account".into(), folder_id: "folder".into(), more: false }).await.unwrap();
    support::settled(&engine).await;
    credentials.delay.store(true, Ordering::SeqCst);
    let pending_read = tokio::spawn(read(mount.join("Folder/nested.bin")));
    tokio::time::timeout(std::time::Duration::from_secs(2), credentials.entered.notified()).await.unwrap();
    let cached_read = tokio::time::timeout(std::time::Duration::from_millis(500), read(mount.join("exact.bin"))).await;
    let mut reconnect = Box::pin(engine.command(Command::Connect { reconnect: Some("account".into()) }));
    let premature_ack = tokio::time::timeout(std::time::Duration::from_millis(50), &mut reconnect).await;
    *credentials.release.0.lock().unwrap() = true;
    credentials.release.1.notify_all();
    assert_eq!(cached_read.unwrap().unwrap(), CONTENT, "cached open must not wait for another file's credential save/download");
    assert!(premature_ack.is_err(), "Reconnect must not acknowledge while old credentials can still overwrite it");
    reconnect.await.unwrap();
    support::settled(&engine).await;
    assert_eq!(pending_read.await.unwrap().unwrap(), CONTENT);
    assert_eq!(read(mount.join("Folder/nested.bin")).await.unwrap(), CONTENT);
    assert!(read(mount.join("denied.bin")).await.is_err());
    assert!(read(mount.join("broken.bin")).await.is_err());
    let failed = engine.command(Command::Snapshot).await.unwrap();
    assert!(failed.accounts[0].downloads.iter().any(|d| d.entry_id == "broken" && matches!(d.state, ContentState::Failed(_))));
    let writes = tokio::task::spawn_blocking({ let mount = mount.clone(); move || {
        std::fs::write(mount.join("Folder/nested.bin"), b"locally saved bytes").unwrap();
        std::fs::OpenOptions::new().write(true).open(mount.join("Folder/nested.bin")).unwrap().sync_all().unwrap();
        assert!(std::os::unix::fs::symlink("/etc/passwd", mount.join("link")).is_err());
    }}).await; writes.unwrap();
    assert_eq!(read(mount.join("Folder/nested.bin")).await.unwrap(), b"locally saved bytes");
    assert!(engine.command(Command::Snapshot).await.unwrap().accounts[0].uploads.iter().any(|u| u.entry_id == "nested" && u.state != UploadState::Uploaded));
    assert!(engine.shutdown().await); drop(engine);
    let restarted = open();
    let retained = restarted.command(Command::Snapshot).await.unwrap();
    assert!(retained.accounts[0].downloads.iter().any(|d| d.entry_id == "broken" && matches!(d.state, ContentState::Failed(_))));
    restarted.resume_mounts().await.unwrap(); mount_ready(&restarted).await;
    let before = drive.transfers.load(Ordering::SeqCst);
    assert_eq!(read(mount.join("exact.bin")).await.unwrap(), CONTENT);
    assert_eq!(drive.transfers.load(Ordering::SeqCst), before);
    assert_eq!(read(mount.join("Folder/nested.bin")).await.unwrap(), b"locally saved bytes");
    drive.offline.store(true, Ordering::SeqCst);
    restarted.command(Command::Browse { account_id: "account".into(), folder_id: "root".into(), more: false }).await.unwrap();
    let failed_refresh = support::settled(&restarted).await;
    assert!(matches!(failed_refresh.accounts[0].listings[0].state, Discovery::Failed(_)));
    assert_eq!(read(mount.join("exact.bin")).await.unwrap(), CONTENT);
    assert_eq!(drive.transfers.load(Ordering::SeqCst), before);
    drive.offline.store(false, Ordering::SeqCst);
    restarted.command(Command::Browse { account_id: "account".into(), folder_id: "root".into(), more: false }).await.unwrap();
    support::settled(&restarted).await;
    assert_eq!(read(mount.join("broken.bin")).await.unwrap(), CONTENT);
    assert!(restarted.shutdown().await);
    assert!(std::fs::read_dir(mount).unwrap().next().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn online_read_after_keyring_recovery_clears_the_current_download_failure() {
    assert!(std::env::var_os("SYNCJETTY_SKIP_FUSE").is_none(), "credential recovery regression requires real FUSE");
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(Vault::default());
    let engine = Engine::open(&temp.path().join("state.sqlite"), Dependencies { drive: Arc::new(DriveFixture::default()), credentials: credentials.clone() }).unwrap();
    engine.command(Command::Connect { reconnect: None }).await.unwrap(); support::settled(&engine).await;
    let mount = temp.path().join("drive");
    engine.command(Command::Activate { account_id: "account".into(), mount_path: mount.clone(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    mount_ready(&engine).await;
    engine.command(Command::Browse { account_id: "account".into(), folder_id: "root".into(), more: false }).await.unwrap();
    support::settled(&engine).await;
    // Finish paginated FUSE lookup while credentials work, without opening contents.
    let discovered = mount.join("exact.bin");
    tokio::task::spawn_blocking(move || std::fs::metadata(discovered)).await.unwrap().unwrap();
    // Pause background work so only the explicit online open attempts recovery.
    engine.command(Command::SetPaused { account_id: "account".into(), paused: true }).await.unwrap();
    credentials.locked.store(true, Ordering::SeqCst);
    let rejected = read(mount.join("exact.bin")).await;
    let failed = engine.command(Command::Snapshot).await.unwrap();
    credentials.locked.store(false, Ordering::SeqCst);
    let contents = read(mount.join("exact.bin")).await;
    let recovered = engine.command(Command::Snapshot).await.unwrap();
    assert!(read(mount.join("denied.bin")).await.is_err());
    let unrelated = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(read(mount.join("exact.bin")).await.unwrap(), CONTENT);
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert!(read(mount.join("broken.bin")).await.is_err());
    let paused = engine.command(Command::SetPaused { account_id: "account".into(), paused: true }).await.unwrap();
    assert_eq!(read(mount.join("broken.bin")).await.unwrap(), CONTENT);
    let other_notice = engine.command(Command::Snapshot).await.unwrap();
    assert!(engine.shutdown().await);

    assert_eq!(other_notice.notice, paused.notice, "recovery must preserve a newer unrelated status notice even for the same file");
    assert_eq!(retained.notice, unrelated.notice, "reading a different cached file must not erase the owner's permission failure");
    assert!(retained.accounts[0].downloads.iter().any(|download| download.entry_id == "denied" && matches!(download.state, ContentState::Failed(_))));
    assert_eq!(retained.accounts[0].identity, failed.accounts[0].identity);
    assert_eq!(retained.authorization_outcomes, failed.authorization_outcomes, "recovery must preserve authorization history");
    assert!(rejected.is_err(), "uncached reads must not fabricate contents while credentials are locked");
    assert!(failed.notice.as_deref().is_some_and(|notice| notice.starts_with("Download failed: Desktop keyring is locked")),
        "the first open must reach the credential-store failure; fixture notice: {:?}", failed.notice);
    assert!(!failed.accounts[0].needs_reconnect, "a locked keyring does not establish revoked Google authorization");
    assert_eq!(failed.accounts[0].credential_health, CredentialHealth::Locked);
    assert_eq!(recovered.accounts[0].credential_health, CredentialHealth::Available);
    assert_eq!(contents.unwrap(), CONTENT, "unlocking must recover online access without reconnecting the account");
    assert!(recovered.accounts[0].downloads.iter().any(|download| download.entry_id == "file" && matches!(download.state, ContentState::Cached { .. })));
    assert!(!recovered.notice.as_deref().is_some_and(|notice| notice.starts_with("Download failed:")),
        "a successful retry must clear the resolved current download error; fixture notice: {:?}", recovered.notice);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_download_notice_recovers_only_its_retained_failure_without_losing_local_work() {
    assert!(std::env::var_os("SYNCJETTY_SKIP_FUSE").is_none(), "legacy credential recovery requires real FUSE");
    for notice_owner in ["file", "unrelated", "denied", "ambiguous"] {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("state.sqlite");
        let mount = temp.path().join("drive");
        let credentials = Arc::new(Vault::default());
        let drive = Arc::new(DriveFixture::default());
        let open = || Engine::open(&database, Dependencies { drive: drive.clone(), credentials: credentials.clone() }).unwrap();
        let engine = open();
        engine.command(Command::Connect { reconnect: None }).await.unwrap(); support::settled(&engine).await;
        engine.command(Command::Activate { account_id: "account".into(), mount_path: mount.clone(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
        mount_ready(&engine).await;
        let discovered = mount.join("exact.bin");
        tokio::task::spawn_blocking(move || std::fs::metadata(discovered)).await.unwrap().unwrap();
        engine.command(Command::SetPaused { account_id: "account".into(), paused: true }).await.unwrap();
        tokio::task::spawn_blocking({ let path = mount.join("local.txt"); move || {
            std::fs::write(&path, b"retained local work").unwrap();
            std::fs::OpenOptions::new().write(true).open(path).unwrap().sync_all().unwrap();
        }}).await.unwrap();
        assert!(read(mount.join("denied.bin")).await.is_err());
        let denied = engine.command(Command::Snapshot).await.unwrap();
        credentials.locked.store(true, Ordering::SeqCst);
        if notice_owner == "ambiguous" { assert!(read(mount.join("broken.bin")).await.is_err()); }
        assert!(read(mount.join("exact.bin")).await.is_err());
        let mut failed = engine.command(Command::Snapshot).await.unwrap();
        assert_eq!(failed.accounts[0].credential_health, CredentialHealth::Locked);
        assert!(failed.notice.as_deref().is_some_and(|notice| notice.starts_with("Download failed: Desktop keyring is locked")));
        assert!(engine.shutdown().await);
        drop(engine);
        failed.notice = match notice_owner {
            "unrelated" => Some("Newer unrelated status".into()),
            "denied" => denied.notice.clone(),
            _ => failed.notice,
        };
        let expected_notice = failed.notice.clone();
        let mut legacy = serde_json::to_value(&failed).unwrap();
        legacy.as_object_mut().unwrap().remove("current_download_error");
        rusqlite::Connection::open(&database).unwrap().execute("UPDATE state SET snapshot=?1 WHERE id=1", [serde_json::to_string(&legacy).unwrap()]).unwrap();
        credentials.locked.store(false, Ordering::SeqCst);
        let restarted = open();
        restarted.resume_mounts().await.unwrap(); mount_ready(&restarted).await;
        assert_eq!(read(mount.join("exact.bin")).await.unwrap(), CONTENT);
        assert_eq!(read(mount.join("local.txt")).await.unwrap(), b"retained local work");
        let recovered = restarted.command(Command::Snapshot).await.unwrap();
        assert!(restarted.shutdown().await);

        if notice_owner == "file" {
            assert!(recovered.notice.is_none(), "a uniquely owned legacy failure must clear after successful retry: {:?}", recovered.notice);
        } else {
            assert_eq!(recovered.notice, expected_notice, "legacy recovery must preserve {notice_owner} notice ownership");
        }
        let account = &recovered.accounts[0];
        assert_eq!(account.identity, failed.accounts[0].identity);
        assert_eq!(account.mount_path, failed.accounts[0].mount_path);
        assert_eq!(account.activated, failed.accounts[0].activated);
        assert_eq!(account.paused, failed.accounts[0].paused);
        assert_eq!(serde_json::to_value(&account.uploads).unwrap(), serde_json::to_value(&failed.accounts[0].uploads).unwrap());
        assert_eq!(serde_json::to_value(&account.conflicts).unwrap(), serde_json::to_value(&failed.accounts[0].conflicts).unwrap());
        assert_eq!(account.credential_health, CredentialHealth::Available);
        assert!(!account.needs_reconnect);
        assert!(account.downloads.iter().any(|download| download.entry_id == "file" && matches!(download.state, ContentState::Cached { .. })));
        assert_eq!(serde_json::to_value(account.downloads.iter().find(|download| download.entry_id == "denied").unwrap()).unwrap(),
            serde_json::to_value(denied.accounts[0].downloads.iter().find(|download| download.entry_id == "denied").unwrap()).unwrap());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retained_pin_recovers_after_keyring_unlock_without_reconnection() {
    assert!(std::env::var_os("SYNCJETTY_SKIP_FUSE").is_none(), "credential recovery requires real FUSE");
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(Vault::default());
    let engine = Engine::open(&temp.path().join("state.sqlite"), Dependencies { drive: Arc::new(DriveFixture::default()), credentials: credentials.clone() }).unwrap();
    engine.command(Command::Connect { reconnect: None }).await.unwrap(); support::settled(&engine).await;
    let mount = temp.path().join("drive");
    engine.command(Command::Activate { account_id: "account".into(), mount_path: mount.clone(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    mount_ready(&engine).await;
    let discovered = mount.join("exact.bin");
    tokio::task::spawn_blocking(move || std::fs::metadata(discovered)).await.unwrap().unwrap();
    credentials.locked.store(true, Ordering::SeqCst);
    engine.command(Command::PinFile { account_id: "account".into(), entry_id: "file".into(), pinned: true }).await.unwrap();
    let failed = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            if snapshot.accounts[0].credential_health == CredentialHealth::Locked && snapshot.accounts[0].pins.iter().any(|pin| matches!(pin.state, PinState::Error(_))) { break snapshot; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    credentials.locked.store(false, Ordering::SeqCst);
    engine.command(Command::SyncNow { account_id: "account".into() }).await.unwrap();
    let recovered = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            if snapshot.accounts[0].pins.iter().any(|pin| matches!(pin.state, PinState::Available { .. })) { break snapshot; }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    assert_eq!(read(mount.join("exact.bin")).await.unwrap(), CONTENT);
    assert_eq!(recovered.accounts[0].credential_health, CredentialHealth::Available);
    assert_eq!(recovered.accounts[0].pins[0].entry_id, failed.accounts[0].pins[0].entry_id);
    assert_eq!(recovered.accounts[0].identity, failed.accounts[0].identity);
    assert!(!recovered.accounts[0].needs_reconnect);
    assert!(engine.shutdown().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unpinned_cold_open_refreshes_stale_content_without_manual_browse() {
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { return; }
    let temp = tempfile::tempdir().unwrap();
    let drive = Arc::new(DriveFixture::default());
    let engine = Engine::open(&temp.path().join("state.sqlite"), Dependencies { drive: drive.clone(), credentials: Arc::new(Vault::default()) }).unwrap();
    engine.command(Command::Connect { reconnect: None }).await.unwrap(); support::settled(&engine).await;
    let mount = temp.path().join("drive");
    engine.command(Command::Activate { account_id: "account".into(), mount_path: mount.clone(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    mount_ready(&engine).await;
    // Discover the old version without downloading it, then edit on Drive.
    tokio::task::spawn_blocking({ let mount = mount.clone(); move || std::fs::metadata(mount.join("exact.bin")).unwrap() }).await.unwrap();
    drive.changed.store(true, Ordering::SeqCst);
    assert_eq!(read(mount.join("exact.bin")).await.unwrap(), b"latest config");
    assert_eq!(read(mount.join("exact.bin")).await.unwrap(), b"latest config");
    let snapshot = engine.command(Command::Snapshot).await.unwrap();
    assert!(snapshot.accounts[0].pins.is_empty(), "online reads must not require pinning");
    assert_eq!(drive.transfers.load(Ordering::SeqCst), 1, "repeat opens reuse verified contents without downloading unrelated files");
    drive.fail_folder_once.store(true, Ordering::SeqCst);
    engine.command(Command::Browse { account_id: "account".into(), folder_id: "folder".into(), more: false }).await.unwrap();
    let failed = support::settled(&engine).await;
    assert!(failed.accounts[0].listings.iter().any(|listing| listing.folder_id == "folder" && matches!(listing.state, Discovery::Failed(_))));
    assert_eq!(read(mount.join("Folder/nested.bin")).await.unwrap(), CONTENT, "opening a previously failed directory retries discovery online");
    assert!(engine.shutdown().await);
}

#[tokio::test]
async fn replaced_approved_mount_directory_is_rejected_without_hiding_local_contents() {
    let temp = tempfile::tempdir().unwrap();
    let engine = Engine::open(&temp.path().join("state.sqlite"), Dependencies { drive: Arc::new(DriveFixture::default()), credentials: Arc::new(Vault::default()) }).unwrap();
    engine.command(Command::Connect { reconnect: None }).await.unwrap(); support::settled(&engine).await;
    let mount = temp.path().join("drive");
    std::fs::create_dir(&mount).unwrap(); std::fs::write(mount.join("keep"), b"user bytes").unwrap();
    assert!(engine.command(Command::Activate { account_id: "account".into(), mount_path: mount.clone(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.is_err());
    assert_eq!(std::fs::read(mount.join("keep")).unwrap(), b"user bytes");
    if std::env::var_os("SYNCJETTY_SKIP_FUSE").is_some() { return; }
    let approved = temp.path().join("approved");
    engine.command(Command::Activate { account_id: "account".into(), mount_path: approved.clone(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    mount_ready(&engine).await;
    engine.command(Command::Unmount { account_id: "account".into() }).await.unwrap();
    for _ in 0..200 {
        if engine.command(Command::Snapshot).await.unwrap().accounts[0].mount == MountState::Unmounted { break; }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    std::fs::rename(&approved, temp.path().join("old-approved")).unwrap();
    std::fs::create_dir(&approved).unwrap();
    std::fs::write(approved.join("local"), b"preserve").unwrap();
    engine.command(Command::Mount { account_id: "account".into() }).await.unwrap();
    for _ in 0..200 {
        if matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount, MountState::Failed(_)) { break; }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount, MountState::Failed(_)));
    assert_eq!(std::fs::read(approved.join("local")).unwrap(), b"preserve");
    let replacement = temp.path().join("replacement");
    engine.command(Command::Activate { account_id: "account".into(), mount_path: replacement.clone(), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    mount_ready(&engine).await;
    assert_eq!(read(replacement.join("exact.bin")).await.unwrap(), CONTENT);
    engine.command(Command::Unmount { account_id: "account".into() }).await.unwrap();
    for _ in 0..200 {
        if engine.command(Command::Snapshot).await.unwrap().accounts[0].mount == MountState::Unmounted { break; }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    engine.command(Command::Mount { account_id: "account".into() }).await.unwrap();
    // Shutdown must win even when the newly approved mount task is still queued.
    assert!(engine.shutdown().await);
    assert!(engine.command(Command::Mount { account_id: "account".into() }).await.is_err());
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(std::fs::read_dir(replacement).unwrap().next().is_none());
}
