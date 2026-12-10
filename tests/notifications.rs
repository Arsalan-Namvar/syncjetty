#[path = "support/account_controls.rs"]
mod controls;
use controls::*;
use syncjetty::*;

struct PaginatedNames {
    cloud: std::sync::Arc<Cloud>,
    second_page: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl PaginatedNames {
    fn entry(id: &str, name: &str, parent: &str, mime: &str) -> Entry {
        Entry { id: id.into(), name: name.into(), mime_type: mime.into(), parents: vec![parent.into()],
            shortcut: None, modified_time: None, size: None, version: Some("1".into()), content_revision: None,
            access: Some(EntryAccess { shared_with_me: false, owners: vec![], can_edit: true, can_add_children: true }) }
    }
}

#[async_trait::async_trait]
impl Drive for PaginatedNames {
    async fn authorize(&self, cancel: tokio_util::sync::CancellationToken) -> Result<(Identity, Credentials), ProviderError> { self.cloud.authorize(cancel).await }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> { self.cloud.refresh(credentials).await }
    async fn verify_scope(&self, _: &Credentials, folder: &str) -> Result<(), ProviderError> {
        if matches!(folder, "root" | "healthy" | "blocked") { Ok(()) } else { Err(ProviderError::NotFound) }
    }
    async fn list(&self, credentials: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> {
        let ordinary = "application/octet-stream";
        match folder {
            "root" => {
                let mut page = self.cloud.list(credentials, folder, page).await?;
                for id in ["healthy", "blocked"] { page.entries.push(Self::entry(id, id, "root", "application/vnd.google-apps.folder")); }
                page.entries.push(Self::entry("reserved", ".syncjetty-targets", "root", ordinary));
                Ok(page)
            },
            "healthy" if page.is_none() => Ok(Page { entries: vec![Self::entry("healthy-first", "first.txt", folder, ordinary)], next_page: Some("second".into()), incomplete: false }),
            "healthy" => {
                self.second_page.notify_one();
                self.release.notified().await;
                Ok(Page { entries: vec![Self::entry("healthy-second", "second.txt", folder, ordinary)], next_page: None, incomplete: false })
            },
            "blocked" => Ok(Page { entries: vec![
                Self::entry("duplicate-a", "duplicate", folder, ordinary),
                Self::entry("duplicate-b", "duplicate", folder, ordinary),
                Self::entry("incompatible", "invalid/name", folder, ordinary),
                Self::entry("document", "report", folder, "application/vnd.google-apps.document"),
                Self::entry("represented", "report.gdoc", folder, ordinary),
            ], next_page: None, incomplete: false }),
            _ => Err(ProviderError::NotFound),
        }
    }
    async fn list_shared(&self, credentials: &Credentials, page: Option<&str>) -> Result<Page, ProviderError> { self.cloud.list_shared(credentials, page).await }
    async fn start_changes(&self, credentials: &Credentials) -> Result<String, ProviderError> { self.cloud.start_changes(credentials).await }
    async fn changes(&self, credentials: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> { self.cloud.changes(credentials, cursor).await }
    async fn inspect(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        if matches!(id, "healthy" | "blocked") {
            Ok(RemoteFile { entry: Self::entry(id, id, "root", "application/vnd.google-apps.folder"), revision: "folder-1".into(), can_edit: true, can_add_children: true })
        } else { self.cloud.inspect(credentials, id).await }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn healthy_paginated_discovery_does_not_invent_actionable_name_problems() {
    assert!(std::path::Path::new("/dev/fuse").exists(), "This acceptance requires usable FUSE; missing infrastructure is not a pass");
    let root = tempfile::tempdir().unwrap();
    let provider = std::sync::Arc::new(PaginatedNames { cloud: Cloud::new(), second_page: tokio::sync::Notify::new(), release: tokio::sync::Notify::new() });
    let engine = Engine::open(&root.path().join("state.sqlite"), Dependencies { drive: provider.clone(), credentials: std::sync::Arc::new(Vault) }).unwrap();
    engine.command(Command::Connect { reconnect: None }).await.unwrap();
    wait(&engine, |s| !s.authorizing && s.accounts.iter().any(|a| a.identity.id == "alice")).await;
    // Pause before activation: the real background discovery worker must not
    // consume this browser-owned inventory before its first controlled page.
    pause(&engine, "alice", true).await;
    engine.command(Command::Activate { account_id: "alice".into(), mount_path: root.path().join("drive"), cache_bytes: DEFAULT_CACHE_BYTES, accept_deletion: true }).await.unwrap();
    mounted(&engine, "alice").await;
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "root".into(), more: false }).await.unwrap();
    wait(&engine, |s| account(s, "alice").listings.iter().any(|l| l.folder_id == "root" && l.state == Discovery::Complete)).await;
    assert!(engine.command(Command::Snapshot).await.unwrap().notifications.problems.iter().any(|p| p.kind == "name" && p.entry_id.as_deref() == Some("reserved")), "reserved root names require explicit repair");
    let reserved_key = engine.command(Command::Snapshot).await.unwrap().notifications.problems.iter().find(|p| p.kind == "name" && p.entry_id.as_deref() == Some("reserved")).unwrap().key.clone();
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "healthy".into(), more: false }).await.unwrap();
    let partial = wait(&engine, |s| account(s, "alice").listings.iter().any(|l| l.folder_id == "healthy" && l.state == Discovery::Partial)).await;
    assert!(!partial.notifications.problems.iter().any(|p| p.kind == "name" && p.entry_id.as_deref() != Some("reserved")), "valid entries awaiting remaining pages are not actionable");
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "healthy".into(), more: true }).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), provider.second_page.notified()).await.unwrap();
    let loading = engine.command(Command::Snapshot).await.unwrap();
    assert!(!loading.notifications.problems.iter().any(|p| p.kind == "name" && p.entry_id.as_deref() != Some("reserved")), "an in-flight page must not invent name failures");
    provider.release.notify_one();
    let complete = wait(&engine, |s| account(s, "alice").listings.iter().any(|l| l.folder_id == "healthy" && l.state == Discovery::Complete)).await;
    let listing = account(&complete, "alice").listings.iter().find(|l| l.folder_id == "healthy").unwrap();
    assert_eq!(listing.entries.iter().map(|e| e.name.as_str()).collect::<std::collections::BTreeSet<_>>(), std::collections::BTreeSet::from(["first.txt", "second.txt"]));
    assert!(!complete.notifications.problems.iter().any(|p| p.kind == "name" && p.entry_id.as_deref() != Some("reserved")));
    assert!(complete.notifications.problems.iter().any(|p| p.key == reserved_key), "healthy discovery does not retire an unrelated durable name problem");
    let names = tokio::task::spawn_blocking({ let path = root.path().join("drive/healthy"); move || std::fs::read_dir(path).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect::<std::collections::BTreeSet<_>>() }).await.unwrap();
    assert_eq!(names, std::collections::BTreeSet::from(["first.txt".into(), "second.txt".into()]));
    engine.command(Command::Browse { account_id: "alice".into(), folder_id: "blocked".into(), more: false }).await.unwrap();
    let blocked = wait(&engine, |s| account(s, "alice").listings.iter().any(|l| l.folder_id == "blocked" && l.state == Discovery::Complete)).await;
    for id in ["duplicate-a", "duplicate-b", "incompatible", "document", "represented"] {
        assert!(blocked.notifications.problems.iter().any(|p| p.kind == "name" && p.entry_id.as_deref() == Some(id)), "real name block {id} must remain actionable");
    }
    let keys = blocked.notifications.problems.iter().filter(|p| p.kind == "name").map(|p| p.key.clone()).collect::<std::collections::BTreeSet<_>>();
    engine.command(Command::Quit).await.unwrap();
    drop(engine);
    let restarted = Engine::open(&root.path().join("state.sqlite"), Dependencies { drive: provider, credentials: std::sync::Arc::new(Vault) }).unwrap();
    let durable = restarted.command(Command::Snapshot).await.unwrap();
    assert_eq!(durable.notifications.problems.iter().filter(|p| p.kind == "name").map(|p| p.key.clone()).collect::<std::collections::BTreeSet<_>>(), keys);
    restarted.command(Command::Quit).await.unwrap();
}
// Public engine controls and actual mounted bytes are the state seam. Desktop
// delivery/actions are covered separately by the explicitly selected harness.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dismissed_conflict_remains_durable_until_real_resolution() {
    assert!(std::path::Path::new("/dev/fuse").exists(), "This acceptance requires usable FUSE; missing infrastructure is not a pass");
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let database = root.path().join("state.sqlite");
    let engine = open(&database, &cloud);
    cloud.next_identity("alice");
    connect(&engine, "alice", &root.path().join("drive")).await;
    assert_eq!(read(root.path().join("drive/file.bin")).await.unwrap(), ORIGINAL);
    pause(&engine, "alice", true).await;
    save(root.path().join("drive/file.bin"), SAVED).await;
    cloud.replace("alice", "file", REMOTE);
    let snapshot = check(&engine, "alice").await;
    assert!(account(&snapshot, "alice").conflicts.iter().any(|c| c.entry_id == "file"));
    assert_eq!(cloud.bytes("alice", "file"), REMOTE);
    // Closing a surface or notification never sends a resolution command.
    assert!(snapshot.notifications.problems.iter().any(|p| p.account_id == "alice" && p.kind == "conflict" && p.entry_id.as_deref() == Some("file")));
    offline(&engine, "alice", true).await;
    engine.command(Command::Quit).await.unwrap();
    drop(engine);
    let restarted = open(&database, &cloud);
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted, "alice").await;
    assert_eq!(read(root.path().join("drive/file.bin")).await.unwrap(), SAVED);
    assert!(account(&restarted.command(Command::Snapshot).await.unwrap(), "alice").conflicts.iter().any(|c| c.entry_id == "file"));
    assert!(restarted.command(Command::Snapshot).await.unwrap().notifications.problems.iter().any(|p| p.kind == "conflict" && p.account_id == "alice"));
    assert_eq!(cloud.bytes("alice", "file"), REMOTE);
    restarted.command(Command::Quit).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unavailable_mount_problem_survives_restart_until_actual_mount_recovery() {
    assert!(std::path::Path::new("/dev/fuse").exists(), "This acceptance requires usable FUSE; missing infrastructure is not a pass");
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let database = root.path().join("state.sqlite");
    let destination = root.path().join("private-token-mount-location");
    let approved = root.path().join("approved-directory");
    let other = root.path().join("bob-drive");
    let engine = open(&database, &cloud);
    cloud.next_identity("alice");
    connect(&engine, "alice", &destination).await;
    cloud.next_identity("bob");
    connect(&engine, "bob", &other).await;
    assert_eq!(read(destination.join("file.bin")).await.unwrap(), ORIGINAL);
    engine.command(Command::Quit).await.unwrap();
    drop(engine);
    // Keep the approved inode for recovery, but replace its pathname with an
    // unapproved empty directory. No state database or engine internals change.
    std::fs::rename(&destination, &approved).unwrap();
    std::fs::create_dir(&destination).unwrap();
    let engine = open(&database, &cloud);
    engine.resume_mounts().await.unwrap();
    let failed = wait(&engine, |s| matches!(account(s, "alice").mount, MountState::Failed(_))).await;
    let problem = failed.notifications.problems.iter().find(|p| p.account_id == "alice" && p.kind == "mount").expect("unavailable streamed drive needs account action").clone();
    assert_eq!(problem.account_email, account(&failed, "alice").identity.email);
    assert_eq!(problem.entry_id, None);
    assert!(problem.reason.contains("mount") && problem.reason.contains("retry"));
    assert!(!problem.reason.contains("private-token-mount-location"));
    assert!(!problem.reason.contains(&root.path().display().to_string()));
    mounted(&engine, "bob").await;
    assert_eq!(read(other.join("file.bin")).await.unwrap(), ORIGINAL);
    save(other.join("file.bin"), SAVED).await;
    check(&engine, "bob").await;
    wait(&engine, |_| cloud.bytes("bob", "file") == SAVED).await;
    assert_eq!(cloud.bytes("alice", "file"), ORIGINAL);
    engine.command(Command::Quit).await.unwrap();
    drop(engine);
    let engine = open(&database, &cloud);
    let persisted = engine.command(Command::Snapshot).await.unwrap();
    let retained = persisted.notifications.problems.iter().find(|p| p.key == problem.key).expect("restart is not mount recovery");
    assert_eq!(retained.outcome, problem.outcome);
    assert_eq!(retained.native_id, problem.native_id);
    assert_eq!(retained.server_owner, problem.server_owner);
    let retry = engine.command(Command::Mount { account_id: "alice".into() }).await.unwrap();
    assert!(retry.notifications.problems.iter().any(|p| p.key == problem.key), "retry admission must retain the problem");
    wait(&engine, |s| matches!(account(s, "alice").mount, MountState::Failed(_))).await;
    engine.command(Command::Unmount { account_id: "alice".into() }).await.unwrap();
    let unmounted = wait(&engine, |s| account(s, "alice").mount == MountState::Unmounted).await;
    assert!(!unmounted.notifications.problems.iter().any(|p| p.key == problem.key), "explicit successful unmount retires the mount request");
    engine.command(Command::Mount { account_id: "alice".into() }).await.unwrap();
    let failed_again = wait(&engine, |s| matches!(account(s, "alice").mount, MountState::Failed(_))).await;
    assert!(failed_again.notifications.problems.iter().any(|p| p.key == problem.key), "a newly requested unavailable mount is actionable again");
    std::fs::remove_dir(&destination).unwrap();
    std::fs::rename(&approved, &destination).unwrap();
    engine.command(Command::Mount { account_id: "alice".into() }).await.unwrap();
    mounted(&engine, "alice").await;
    assert_eq!(read(destination.join("file.bin")).await.unwrap(), ORIGINAL);
    assert!(!engine.command(Command::Snapshot).await.unwrap().notifications.problems.iter().any(|p| p.key == problem.key));
    engine.command(Command::Mount { account_id: "bob".into() }).await.unwrap();
    mounted(&engine, "bob").await;
    assert_eq!(read(other.join("file.bin")).await.unwrap(), SAVED);
    engine.command(Command::Quit).await.unwrap();
}

#[test]
#[ignore = "Explicit real desktop acceptance; run with --ignored and SYNCJETTY_TEST_NOTIFICATIONS=1"]
fn actual_notification_desktop_acceptance() {
    assert_eq!(std::env::var("SYNCJETTY_TEST_NOTIFICATIONS").as_deref(), Ok("1"), "Explicit desktop acceptance requires SYNCJETTY_TEST_NOTIFICATIONS=1 and the settings fixture test executable");
    let fixture = std::env::var_os("SYNCJETTY_SETTINGS_TEST_EXE").expect("Set SYNCJETTY_SETTINGS_TEST_EXE to the compiled tests/settings executable");
    let temp = tempfile::tempdir().unwrap();
    let output = std::process::Command::new("/usr/bin/python3").arg("tests/support/notifications.py")
        .arg(fixture).arg(temp.path())
        .env("SYNCJETTY_ENGINE", env!("CARGO_BIN_EXE_syncjetty")).output().unwrap();
    if !output.status.success() {
        let evidence = temp.keep();
        panic!("Notification acceptance failed; evidence retained at {}\n{}\n{}", evidence.display(), String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
}
