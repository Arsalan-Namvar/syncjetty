#[path = "support/account_controls.rs"]
mod controls;
use controls::*;
use syncjetty::*;

// Only Google and credential adapters are controlled. Dolphin, Electron controls,
// public IPC, persistence and FUSE all run as installed, isolated processes.
#[test]
fn dolphin_folder_access_on_wayland_and_x11() {
    if let Some(role) = std::env::var_os("SYNCJETTY_DOLPHIN_CHILD") {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4).enable_all().build().unwrap();
        let _entered = runtime.enter();
        match role.to_str().unwrap() {
            "daemon" => runtime.block_on(async {
                let root = std::path::PathBuf::from(std::env::var_os("SYNCJETTY_DOLPHIN_ROOT").unwrap());
                let daemon = ipc::Daemon::acquire().unwrap();
                let cloud = Cloud::new();
                let engine = open(daemon.state_path(), &cloud);
                for id in ["alice", "bob"] {
                    cloud.next_identity(id);
                    connect(&engine, id, &root.join(id)).await;
                    pause(&engine, id, true).await;
                    assert_eq!(read(root.join(id).join("file.bin")).await.unwrap(), ORIGINAL);
                    offline(&engine, id, true).await;
                }
                save(root.join("alice/file.bin"), SAVED).await;
                daemon.serve_with_settings_program(engine,
                    std::path::PathBuf::from(std::env::var_os("SYNCJETTY_DOLPHIN_INSTALLED_PROGRAM").unwrap())).await.unwrap();
            }),
            role => panic!("Unknown Dolphin acceptance role: {role}"),
        }
        return;
    }
    if std::env::var("SYNCJETTY_TEST_DOLPHIN").as_deref() != Ok("1") {
        eprintln!("SKIPPED ordinary Dolphin folder acceptance (not native Devices proof): set SYNCJETTY_TEST_DOLPHIN=1; both real Wayland and X11 displays, Dolphin Qt accessibility, Electron AT-SPI, and usable FUSE are required. A skip is not acceptance.");
        return;
    }
    assert!(std::env::var_os("SYNCJETTY_SKIP_FUSE").is_none(), "Dolphin acceptance requires real FUSE");
    let root = tempfile::tempdir().unwrap();
    let output = std::process::Command::new("python3")
        .arg("tests/support/dolphin.py")
        .env("SYNCJETTY_DOLPHIN_SOURCE_PROGRAM", env!("CARGO_BIN_EXE_syncjetty"))
        .arg(std::env::current_exe().unwrap()).arg(root.path()).output().unwrap();
    if !output.status.success() {
        let evidence = root.keep();
        panic!("Dolphin folder acceptance failed; retained evidence/state at {}\n{}\n{}",
            evidence.display(), String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
    eprintln!("Dolphin folder acceptance evidence retained at {}", root.keep().display());
}
