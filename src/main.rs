use anyhow::{Result, bail};
use std::{os::unix::process::CommandExt, sync::Arc};
use syncjetty::{Command, Dependencies, Engine, google::{Google, SecretService}, ipc::{Client, Daemon}, settings, tray, tui, workspace};

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("syncjetty: {error:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "tui".into());
    if mode == "open-native" {
        let path = args.next().map(std::path::PathBuf::from).ok_or_else(|| anyhow::anyhow!("Usage: syncjetty open-native <mounted-browser-link>"))?;
        if args.next().is_some() { bail!("Expected one mounted browser-link path"); }
        Client::new()?.request(Command::OpenNativePath { path }).await?;
        return Ok(());
    }
    if mode == "quit" {
        let wait = match args.next().as_deref() { None => false, Some("--wait") => true, _ => bail!("Usage: syncjetty quit [--wait]") };
        if args.next().is_some() { bail!("Usage: syncjetty quit [--wait]"); }
        let client = Client::new()?;
        loop {
            match client.request(Command::Quit).await {
                Ok(_) => { println!("Syncjetty safely stopped; pending contents and conflicts retained."); return Ok(()); }
                Err(error) if wait => {
                    let absent = error.chain().filter_map(|cause| cause.downcast_ref::<std::io::Error>())
                        .any(|error| matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused));
                    if absent { return Ok(()); }
                    eprintln!("syncjetty: safe stop waiting: {error:#}");
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
                Err(error) => return Err(error),
            }
        }
    }
    if mode == "settings" {
        let mut account = None;
        let mut problem = "account".to_owned();
        while let Some(flag) = args.next() {
            match flag.as_str() {
                "--account" => account = Some(args.next().ok_or_else(|| anyhow::anyhow!("--account needs an account ID"))?),
                "--problem" => problem = args.next().ok_or_else(|| anyhow::anyhow!("--problem needs a category"))?,
                _ => bail!("Usage: syncjetty settings [--account ID] [--problem CATEGORY]"),
            }
        }
        return settings::run_targeted(Client::new()?, account.map(|account| (account, problem)));
    }
    if mode == "workspace" {
        let mut account = None;
        let mut problem = "account".to_owned();
        let mut entry = None;
        while let Some(flag) = args.next() {
            let value = args.next().ok_or_else(|| anyhow::anyhow!("{flag} needs a value"))?;
            match flag.as_str() {
                "--account" => account = Some(value),
                "--problem" => problem = value,
                "--entry" => entry = Some(value),
                _ => bail!("Usage: syncjetty workspace [--account ID] [--problem CATEGORY] [--entry ID]"),
            }
        }
        return workspace::launch_targeted(account, problem, entry);
    }
    if args.next().is_some() { bail!("Usage: syncjetty [tui|settings|workspace|workspace-bridge|tray|daemon|status|quit]"); }
    match mode.as_str() {
        "workspace-bridge" => workspace::bridge(Client::new()?).await,
        "daemon" => {
            let daemon = Daemon::acquire()?;
            let dependencies = Dependencies {
                drive: Arc::new(Google::new()?), credentials: Arc::new(SecretService),
            };
            let engine = Engine::open(daemon.state_path(), dependencies)?;
            // A window is not the lifetime owner of the tray. Direct daemon and
            // systemd login startup both attach it when a desktop bus is present.
            // The engine remains available if desktop infrastructure is absent.
            let session_bus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
                || std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|path| std::path::PathBuf::from(path).join("bus").exists());
            if session_bus {
                match std::process::Command::new(std::env::current_exe()?).arg("tray")
                    .stdin(std::process::Stdio::null()).process_group(0).spawn() {
                    Ok(mut child) => { std::thread::spawn(move || { let _ = child.wait(); }); },
                    Err(error) => eprintln!("syncjetty: tray unavailable: {error}"),
                }
            }
            daemon.serve(engine).await
        }
        "tui" => tui::run(Client::new()?).await,
        "tray" => tray::run(Client::new()?),
        "status" => {
            let snapshot = Client::new()?.request(Command::Snapshot).await?;
            println!("{}", serde_json::to_string_pretty(&snapshot)?);
            Ok(())
        }
        "--help" | "-h" => {
            println!("Staged Material workspace: syncjetty workspace (requires the installed sibling graphical bundle). GTK settings/tray/notification routes remain unchanged until coordinated cutover.");
            println!("Graphical settings: syncjetty settings (native GTK4; Wayland or X11). Closing settings leaves the engine running.");
            println!("Tray: syncjetty tray (StatusNotifierItem/dbusmenu; requires a session bus and desktop tray host). Starts/attaches to the same daemon. Daemon login startup also attaches a tray when the session bus is available.");
            println!("Usage: syncjetty [tui|settings|workspace|tray|daemon|status|quit]\n\n  tui       Keyboard interface (default); auto-starts the daemon\n  settings  GTK graphical controls; closing them leaves drives running\n  workspace Staged Material account-health workspace (installed bundle)\n  tray      Native desktop status menu\n  daemon    Run the background streamed-drive engine in the foreground\n  status    Print a running daemon's snapshot as JSON\n  quit      Safely stop all accounts; refuses busy drives without forcing\n  quit --wait  Wait and retry safe stop (for the user service)\n\nRequires private XDG_RUNTIME_DIR, fuse3/fusermount3 and accessible /dev/fuse.\nState: $XDG_STATE_HOME/syncjetty or $HOME/.local/state/syncjetty.\nClosing control interfaces leaves the daemon and mounts running.\nPending saves and conflicts survive Quit and restart. Close busy files, working\ndirectories and file managers before retrying Quit. Never delete private state\nto resolve a shutdown refusal. See README for rootless login startup.");
            Ok(())
        }
        _ => bail!("Unknown command {mode:?}. Usage: syncjetty [tui|settings|workspace|workspace-bridge|tray|daemon|status|quit]"),
    }
}
