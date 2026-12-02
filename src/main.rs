use anyhow::{Result, bail};
use std::sync::Arc;
use syncjetty::{Command, Dependencies, Engine, google::{Google, SecretService}, ipc::{Client, Daemon}, settings, tui};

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
    if args.next().is_some() { bail!("Usage: syncjetty [tui|settings|daemon|status|quit]"); }
    match mode.as_str() {
        "daemon" => {
            let daemon = Daemon::acquire()?;
            let dependencies = Dependencies {
                drive: Arc::new(Google::new()?), credentials: Arc::new(SecretService),
            };
            let engine = Engine::open(daemon.state_path(), dependencies)?;
            daemon.serve(engine).await
        }
        "tui" => tui::run(Client::new()?).await,
        "settings" => settings::run(Client::new()?),
        "status" => {
            let snapshot = Client::new()?.request(Command::Snapshot).await?;
            println!("{}", serde_json::to_string_pretty(&snapshot)?);
            Ok(())
        }
        "quit" => bail!("Remote shutdown is unsupported. Closing the TUI with q leaves the daemon and mounts running. Press U in the TUI to safely unmount each drive, then stop the user service with `systemctl --user stop syncjetty.service` (or send SIGTERM to the daemon). Busy drives remain mounted; close their files and working directories before retrying."),
        "--help" | "-h" => {
            println!("Graphical settings: syncjetty settings (native GTK4; Wayland or X11). Closing settings leaves the engine running.");
            println!("Usage: syncjetty [tui|daemon|status|quit]\n\n  tui     Keyboard interface (default); auto-starts the daemon\n  daemon  Run background streamed-drive engine in the foreground\n  status  Print a running daemon's snapshot as JSON\n  quit    Explain safe shutdown; remote shutdown is unsupported\n\nRequires a private XDG_RUNTIME_DIR, fuse3/fusermount3 and accessible /dev/fuse. State: $XDG_STATE_HOME/syncjetty\nor $HOME/.local/state/syncjetty. Streamed My Drive; ordinary files download on demand.\nCreate ordinary files/folders and edit ordinary files where permitted. Saves acknowledge durable local\nwork, not cloud completion; pending uploads/failures and conflict holds appear in shared status.\nKnown permission denial rejects writes; later failures preserve pending work. C opens two-version\nconflicts: review identities and versions, choose local/Drive/both, then explicitly confirm with y.\nNewer edits reject stale choices. Existing read-only OAuth grants require reconnecting for full Drive scope.\nDrive shortcuts use only their own account: Enter follows, p pins target contents for offline use.\nRename/move/deletion acts on the shortcut, never its target. Mirrored folders, cache-budget enforcement\nand local symbolic-link creation/copying are unsupported.");
            Ok(())
        }
        _ => bail!("Unknown command {mode:?}. Usage: syncjetty [tui|settings|daemon|status|quit]"),
    }
}
