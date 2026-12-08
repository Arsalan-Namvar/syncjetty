#[path = "support/account_controls.rs"]
mod controls;
use controls::*;
use syncjetty::*;
#[path = "support/device_fixture.rs"]
mod device_fixture;

fn enabled() -> bool {
    if std::env::var("SYNCJETTY_TEST_FUSE").as_deref() != Ok("1") {
        eprintln!("SKIPPED devices real FUSE acceptance: set SYNCJETTY_TEST_FUSE=1");
        return false;
    }
    assert!(std::env::var_os("SYNCJETTY_SKIP_FUSE").is_none());
    true
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mounted_drive_tokens_preserve_busy_offline_work_and_other_accounts() {
    if !enabled() { return; }
    let root = tempfile::tempdir().unwrap();
    let cloud = Cloud::new();
    let engine = open(&root.path().join("state.sqlite"), &cloud);
    connect(&engine, "alice", &root.path().join("alice")).await;
    connect(&engine, "bob", &root.path().join("bob")).await;
    for id in ["carol", "dave"] {
        cloud.next_identity(id);
        connect(&engine, id, &root.path().join(id)).await;
        pause(&engine, id, true).await;
        assert_eq!(read(root.path().join(id).join("file.bin")).await.unwrap(), ORIGINAL);
        offline(&engine, id, true).await;
    }
    pause(&engine, "alice", true).await;
    let path = root.path().join("alice/file.bin");
    assert_eq!(read(path.clone()).await.unwrap(), ORIGINAL);
    assert_eq!(read(root.path().join("bob/file.bin")).await.unwrap(), ORIGINAL);
    cloud.fail("bob", Some(ProviderError::Unauthorized));
    engine.command(Command::SyncNow { account_id: "bob".into() }).await.unwrap();
    wait(&engine, |s| account(s, "bob").needs_reconnect).await;
    save(path.clone(), SAVED).await;
    cloud.replace("alice", "file", REMOTE);
    check(&engine, "alice").await;
    offline(&engine, "alice", true).await;
    let before = engine.command(Command::Snapshot).await.unwrap();
    assert!(account(&before, "alice").conflicts.iter().any(|c| c.entry_id == "file"));
    let effects = cloud.effects("alice");
    let drives = engine.mounted_drives().await.unwrap();
    assert_eq!(drives.len(), 4);
    assert!(drives.iter().any(|d| d.account_id == "bob"), "mounted authorization repair remains available");
    assert_eq!(cloud.effects("alice"), effects, "presentation must not fetch contents");
    let alice = drives.iter().find(|d| d.account_id == "alice").unwrap();
    assert!(alice.root_uri.starts_with("file://"));
    assert!(!alice.email.is_empty());
    assert!(!alice.icon.is_empty());
    let token = alice.mount_id;
    assert!(engine.unmount_drive("alice", token.wrapping_add(1)).await.is_err());
    let handle = tokio::task::spawn_blocking({ let path = path.clone(); move || std::fs::File::open(path).unwrap() }).await.unwrap();
    assert!(engine.unmount_drive("alice", token).await.is_err());
    let refused = engine.command(Command::Snapshot).await.unwrap();
    assert!(refused.drive_unmount_errors.contains_key("alice"));
    assert_eq!(refused.notifications.problems.iter().filter(|p| p.account_id == "alice" && p.kind == "unmount").count(), 1);
    assert!(engine.unmount_drive("alice", token).await.is_err());
    let repeated = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(repeated.notifications.problems.iter().filter(|p| p.account_id == "alice" && p.kind == "unmount").count(), 1);
    assert_eq!(read(path.clone()).await.unwrap(), SAVED);
    assert!(engine.mounted_drives().await.unwrap().iter().any(|d| d.account_id == "alice" && d.mount_id == token));
    drop(handle);
    let mut cwd = tokio::task::spawn_blocking({ let path = root.path().join("alice"); move || std::process::Command::new("sleep").arg("30").current_dir(path).spawn().unwrap() }).await.unwrap();
    assert!(engine.unmount_drive("alice", token).await.is_err());
    cwd.kill().unwrap();
    cwd.wait().unwrap();
    engine.unmount_drive("alice", token).await.unwrap();
    assert!(!engine.mounted_drives().await.unwrap().iter().any(|d| d.account_id == "alice"));
    assert_eq!(read(root.path().join("bob/file.bin")).await.unwrap(), ORIGINAL);
    let after = engine.command(Command::Snapshot).await.unwrap();
    assert!(!after.drive_unmount_errors.contains_key("alice"));
    assert!(!after.notifications.problems.iter().any(|p| p.account_id == "alice" && p.kind == "unmount"));
    for id in ["carol", "dave"] { assert_eq!(read(root.path().join(id).join("file.bin")).await.unwrap(), ORIGINAL); }
    assert!(account(&after, "alice").paused && account(&after, "alice").work_offline);
    assert_eq!(serde_json::to_value(&account(&after, "alice").uploads).unwrap(), serde_json::to_value(&account(&before, "alice").uploads).unwrap());
    assert_eq!(serde_json::to_value(&account(&after, "alice").conflicts).unwrap(), serde_json::to_value(&account(&before, "alice").conflicts).unwrap());
    engine.command(Command::Mount { account_id: "alice".into() }).await.unwrap();
    mounted(&engine, "alice").await;
    assert!(engine.unmount_drive("alice", token).await.is_err(), "old session cannot remove remount");
    assert_eq!(read(path).await.unwrap(), SAVED);
    let removed = tokio::process::Command::new("fusermount3").args(["-u", "--"]).arg(root.path().join("alice")).output().await.unwrap();
    assert!(removed.status.success(), "{}", String::from_utf8_lossy(&removed.stderr));
    assert!(!engine.mounted_drives().await.unwrap().iter().any(|d| d.account_id == "alice"));
    engine.command(Command::Mount { account_id: "alice".into() }).await.unwrap();
    mounted(&engine, "alice").await;
    assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), SAVED);
    assert!(engine.shutdown().await);
    drop(engine);
    let restarted = open(&root.path().join("state.sqlite"), &cloud);
    restarted.resume_mounts().await.unwrap();
    mounted(&restarted, "alice").await;
    assert_eq!(read(root.path().join("alice/file.bin")).await.unwrap(), SAVED);
    assert!(restarted.shutdown().await);
}

#[test]
fn native_devices_in_strata_and_gnome_files() {
    if let Some(role) = std::env::var_os("SYNCJETTY_DEVICES_CHILD") {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
        match role.to_str().unwrap() {
            "daemon" => runtime.block_on(async {
                let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_DEVICES_ROOT").unwrap());
                let daemon = ipc::Daemon::acquire().unwrap();
                let cloud = device_fixture::DeviceCloud::new(root.clone());
                let engine = Engine::open(daemon.state_path(), Dependencies {
                    drive: cloud, credentials: std::sync::Arc::new(device_fixture::DeviceVault(root.join("credentials"))),
                }).unwrap();
                // Separately owned real storage is not published by this daemon.
                let unrelated_cloud = Cloud::new();
                let unrelated = open(&root.join("unrelated.sqlite"), &unrelated_cloud);
                if unrelated.command(Command::Snapshot).await.unwrap().accounts.is_empty() {
                    connect(&unrelated, "alice", &root.join("unrelated-fuse")).await;
                    pause(&unrelated, "alice", true).await;
                    assert_eq!(read(root.join("unrelated-fuse/file.bin")).await.unwrap(), ORIGINAL);
                    offline(&unrelated, "alice", true).await;
                } else {
                    unrelated.resume_mounts().await.unwrap();
                    mounted(&unrelated, "alice").await;
                }
                // Serving restores mounts without reauthorizing or rewriting saves.
                daemon.serve_with_settings_program(engine, env!("CARGO_BIN_EXE_syncjetty").into()).await.unwrap();
                assert!(unrelated.shutdown().await);
            }),
            role => panic!("unknown Devices acceptance child: {role}"),
        }
        return;
    }
    if std::env::var("SYNCJETTY_TEST_DEVICES").as_deref() != Ok("1") {
        eprintln!("SKIPPED native Devices acceptance: set SYNCJETTY_TEST_DEVICES=1");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let output = std::process::Command::new("python3").arg("tests/support/devices.py")
        .env("SYNCJETTY_DEVICES_PROGRAM", env!("CARGO_BIN_EXE_syncjetty"))
        .arg(std::env::current_exe().unwrap()).arg(root.path()).output().unwrap();
    if !output.status.success() {
        let retained = root.keep();
        panic!("Native Devices acceptance failed; evidence {}\n{}\n{}", retained.display(), String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
    let evidence = root.keep();
    eprintln!("Native Devices evidence retained at {}", evidence.display());
}

#[test]
fn isolated_gio_install_update_and_removal() {
    if std::env::var("SYNCJETTY_TEST_GIO_INSTALL").as_deref() != Ok("1") {
        eprintln!("SKIPPED isolated GIO install acceptance: set SYNCJETTY_TEST_GIO_INSTALL=1");
        return;
    }
    let modules = std::env::var_os("SYNCJETTY_TEST_GIO_MODULES")
        .map(std::path::PathBuf::from).unwrap_or_else(|| "target/gio".into());
    let output = std::process::Command::new("python3").arg("tests/support/gio_install.py")
        .arg(modules.join("libsyncjetty-gio.so")).output().unwrap();
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
}
