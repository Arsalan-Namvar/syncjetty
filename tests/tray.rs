#[path = "support/account_controls.rs"]
mod controls;
use controls::*;
use syncjetty::*;

// The child exposes the public daemon protocol and real FUSE mounts. Only the
// external provider and credential vault are controlled; no Google is contacted.
#[test]
fn actual_tray_host_controls_background_engine() {
    if let Some(role) = std::env::var_os("SYNCJETTY_TRAY_CHILD") {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
        let _entered = runtime.enter();
        match role.to_str().unwrap() {
            "daemon" => runtime.block_on(async {
                let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_TRAY_ROOT").unwrap());
                let daemon = ipc::Daemon::acquire().unwrap();
                let cloud = Cloud::new();
                let engine = open(daemon.state_path(), &cloud);
                if engine.command(Command::Snapshot).await.unwrap().accounts.is_empty() {
                    for id in ["alice", "bob"] {
                        cloud.next_identity(id);
                        connect(&engine, id, &root.join(id)).await;
                        assert_eq!(read(root.join(id).join("file.bin")).await.unwrap(), ORIGINAL);
                        pause(&engine, id, true).await;
                    }
                } else {
                    // Reconstruct the controlled provider's already observed
                    // remote effect, never overwrite durable engine state.
                    if root.join("uploaded").exists() { cloud.replace("alice", "file", SAVED); }
                }
                // Changes and remote effects are observed through mounted bytes and
                // the public Snapshot, not through tray adapter internals.
                let watcher_engine = engine.clone();
                let watcher_root = root.clone();
                tokio::spawn(async move {
                    loop {
                        // Marker acknowledgements mean only that the controlled
                        // provider is armed. The desktop adapter must invoke the
                        // public Browse/PinFile controls and observe real state.
                        for (request, acknowledgement, discovery, download) in [
                            ("fail-discovery-alice", "discovery-failure-armed", Some(ProviderError::Unavailable), None),
                            ("fail-download-alice", "download-failure-armed", None, Some(ProviderError::Unavailable)),
                            ("recover-provider-alice", "provider-recovered", None, None),
                        ] {
                            let marker = watcher_root.join(request);
                            if marker.exists() {
                                cloud.fail("alice", discovery);
                                cloud.fail_download("alice", download);
                                std::fs::remove_file(marker).unwrap();
                                std::fs::write(watcher_root.join(acknowledgement), b"alice controlled provider updated").unwrap();
                            }
                        }
                        if watcher_root.join("revoke-alice").exists() {
                            cloud.fail("alice", Some(ProviderError::Unauthorized));
                            std::fs::write(watcher_root.join("revoked"), b"controlled provider authorization revoked").unwrap();
                        }
                        if watcher_root.join("expect-upload").exists() && cloud.bytes("alice", "file") == SAVED {
                            std::fs::write(watcher_root.join("uploaded"), SAVED).unwrap();
                        }
                        if watcher_engine.command(Command::Snapshot).await.is_err() { break; }
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                });
                daemon.serve(engine).await.unwrap();
            }),
            role => panic!("Unknown tray child {role}"),
        }
        return;
    }
    if std::env::var("SYNCJETTY_TEST_TRAY").as_deref() != Ok("1") {
        eprintln!("NOT RUN: actual tray acceptance requires SYNCJETTY_TEST_TRAY=1, FUSE, a real tray host and AT-SPI");
        return;
    }
    assert_ne!(std::env::var("SYNCJETTY_SKIP_FUSE").as_deref(), Ok("1"), "Tray acceptance requires real mounts");
    let root = tempfile::tempdir().unwrap();
    let output = std::process::Command::new("python3").arg("tests/support/tray.py")
        .arg(std::env::current_exe().unwrap()).arg(env!("CARGO_BIN_EXE_syncjetty")).arg(root.path()).output().unwrap();
    if !output.status.success() {
        let root = root.keep();
        panic!("Tray acceptance failed; evidence retained at {}\n{}\n{}", root.display(), String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
}
