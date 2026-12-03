use async_trait::async_trait;
use std::{io::Write, path::{Path, PathBuf}, process::Command as Process, sync::Arc};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

struct Vault(PathBuf);
impl CredentialStore for Vault {
    fn load(&self, account: &str) -> anyhow::Result<Credentials> {
        std::fs::read(self.0.join(format!("credential-{account}")))?;
        Ok(Credentials { access_token: account.into(), refresh_token: format!("secret-{account}") })
    }
    fn save(&self, account: &str, _: &Credentials) -> anyhow::Result<()> {
        std::fs::write(self.0.join(format!("credential-{account}")), b"controlled credential")?;
        Ok(())
    }
}

// Only the external Google/credential adapters are controlled. IPC, persistence,
// GTK accessibility, mount lifecycle, and reads/writes use their real surfaces.
struct DesktopDrive(PathBuf);
struct DesktopDisk(PathBuf);
impl DiskSpace for DesktopDisk {
    fn available_bytes(&self, _: &Path) -> std::io::Result<u64> {
        Ok(if self.0.join("low-space").exists() { 0 } else { 1024 * 1024 * 1024 })
    }
}
impl DesktopDrive {
    fn available(&self, credentials: &Credentials) -> Result<(), ProviderError> {
        if self.0.join(format!("revoked-{}", credentials.access_token)).exists() {
            Err(ProviderError::Unauthorized)
        } else { Ok(()) }
    }
    fn bytes(account: &str) -> Vec<u8> { format!("{account}: streamed bytes\0\u{00ff}\n").into_bytes() }
    fn contents(account: &str, id: &str) -> Vec<u8> {
        if id == "file" { Self::bytes(account) }
        else { format!("{account}/{id}: offline bytes\0\u{00ff}\n").into_bytes() }
    }
    fn record(&self, credentials: &Credentials, operation: &str, id: &str) -> Result<(), ProviderError> {
        let mut log = std::fs::OpenOptions::new().create(true).append(true).open(self.0.join("network"))
            .map_err(|error| ProviderError::Configuration(error.to_string()))?;
        writeln!(log, "{} {operation} {id}", credentials.access_token)
            .map_err(|error| ProviderError::Configuration(error.to_string()))
    }
    fn file(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        self.available(credentials)?;
        let (name, parent, kind, target) = match id {
            "root" => ("My Drive", "", "folder", None),
            "file" => ("file.bin", "root", "file", None),
            "archive" => ("Archive", "root", "folder", None),
            "leaf" => ("leaf.bin", "archive", "file", None),
            "future" => ("future.bin", "archive", "file", None),
            "mixed" => ("Mixed exceptions", "root", "folder", None),
            "doc" => ("Browser document", "mixed", "document", None),
            "denied" => ("denied.bin", "mixed", "file", None),
            "cycle" => ("Cycle shortcut", "mixed", "shortcut", Some("cycle")),
            "link" => ("Target shortcut", "root", "shortcut", Some("target")),
            "target" => ("target.bin", "", "file", None),
            "space" => ("low-space.bin", "root", "file", None),
            "slow" => ("slow.bin", "root", "file", None),
            "demand" => ("on-demand.bin", "root", "file", None),
            id if id.starts_with("bulk-") => (id, "root", "file", None),
            id if id.starts_with("held-delete-") => (id, "root", "file", None),
            _ => return Err(ProviderError::NotFound),
        };
        let folder = kind == "folder";
        let ordinary = kind == "file";
        Ok(RemoteFile {
            entry: Entry {
                id: id.into(), name: name.into(),
                shortcut: target.map(|target| ShortcutDetails { target_id: target.into(),
                    target_mime_type: if target == "cycle" { "application/vnd.google-apps.shortcut" } else { "application/octet-stream" }.into(), target_resource_key: None }),
                mime_type: if ordinary { "application/octet-stream".into() } else { format!("application/vnd.google-apps.{kind}") },
                parents: if parent.is_empty() { vec![] } else { vec![parent.into()] },
                size: ordinary.then(|| Self::contents(&credentials.access_token, id).len().to_string()),
                modified_time: None, version: Some("1".into()), content_revision: ordinary.then(|| "content-1".into()),
                access: Some(EntryAccess { shared_with_me: false, owners: vec![], can_edit: id != "leaf", can_add_children: folder }),
            },
            revision: "etag-1".into(), can_edit: id != "leaf", can_add_children: folder,
        })
    }
}
#[async_trait]
impl Drive for DesktopDrive {
    async fn authorize(&self, cancel: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
        let identity = std::fs::read_to_string(self.0.join("next-identity"))
            .map_err(|error| ProviderError::Configuration(error.to_string()))?;
        let mut log = std::fs::OpenOptions::new().create(true).append(true).open(self.0.join("authorizations"))
            .map_err(|error| ProviderError::Configuration(error.to_string()))?;
        writeln!(log, "{identity}").map_err(|error| ProviderError::Configuration(error.to_string()))?;
        drop(log);
        if identity == "cancel" { cancel.cancelled().await; return Err(ProviderError::Cancelled); }
        if identity == "unavailable" { return Err(ProviderError::Unavailable); }
        let _ = std::fs::remove_file(self.0.join(format!("revoked-{identity}")));
        Ok((Identity { id: identity.clone(), email: format!("{identity}@example.test"), name: format!("名前-é-{identity}"), root_id: "root".into() },
            Credentials { access_token: identity.clone(), refresh_token: format!("secret-{identity}") }))
    }
    async fn refresh(&self, credentials: &Credentials) -> Result<Credentials, ProviderError> {
        self.available(credentials)?;
        self.record(credentials, "refresh", "")?;
        Ok(credentials.clone())
    }
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError> {
        self.record(credentials, "verify", folder)?;
        self.file(credentials, folder).map(|_| ())
    }
    async fn list(&self, credentials: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        self.available(credentials)?;
        self.record(credentials, "list", folder)?;
        let ids = match folder {
            "root" => vec!["file", "archive", "mixed", "link", "space", "slow", "demand"],
            "archive" => if self.0.join("future").exists() { vec!["leaf", "future"] } else { vec!["leaf"] },
            "mixed" => vec!["doc", "denied", "cycle"],
            _ => vec![],
        };
        let mut entries = ids.into_iter().map(|id| self.file(credentials, id).map(|file| file.entry)).collect::<Result<Vec<_>, _>>()?;
        if folder == "root" && credentials.access_token == "alice" && self.0.join("large-inventory").exists() {
            for index in 0..2_000 { entries.push(self.file(credentials, &format!("bulk-{index:05}"))?.entry); }
        }
        if folder == "root" && credentials.access_token == "alice" && self.0.join("pending-deletes").exists() {
            for index in 0..25 { entries.push(self.file(credentials, &format!("held-delete-{index:02}"))?.entry); }
        }
        if self.0.join("remove-pinned-scope").exists() {
            entries.retain(|entry| !matches!(entry.id.as_str(), "demand" | "archive" | "link"));
        }
        Ok(Page { entries, next_page: None, incomplete: false })
    }
    async fn list_shared(&self, credentials: &Credentials, _: Option<&str>) -> Result<Page, ProviderError> {
        self.record(credentials, "shared", "")?;
        self.available(credentials)?;
        Ok(Page { entries: vec![], next_page: None, incomplete: false })
    }
    async fn start_changes(&self, credentials: &Credentials) -> Result<String, ProviderError> {
        self.record(credentials, "start", "")?;
        self.available(credentials)?;
        Ok("cursor".into())
    }
    async fn shared_drives(&self, credentials: &Credentials, _: Option<&str>) -> Result<SharedDrivesPage, ProviderError> {
        self.record(credentials, "shared-drives", "")?;
        self.available(credentials)?;
        Ok(SharedDrivesPage { drives: vec![], next_page: None })
    }
    async fn changes(&self, credentials: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> {
        self.available(credentials)?;
        self.record(credentials, "changes", cursor)?;
        let future = self.0.join("future").exists();
        let pending = self.0.join("pending-deletes").exists();
        let removed = self.0.join("remove-pinned-scope").exists();
        let next = format!("future={future};pending={pending};removed={removed}");
        let mut changes = vec![];
        if cursor != next {
            if future { changes.push(MetadataChange { id: "future".into(), entry: Some(self.file(credentials, "future")?.entry), removed: false }); }
            if pending {
                for index in 0..25 {
                    let id = format!("held-delete-{index:02}");
                    changes.push(MetadataChange { entry: Some(self.file(credentials, &id)?.entry), id, removed: false });
                }
            }
            if removed {
                for id in ["demand", "archive", "link"] {
                    changes.push(MetadataChange { id: id.into(), entry: Some(self.file(credentials, id)?.entry), removed: true });
                }
            }
        }
        Ok(ChangesPage { changes, next_page: None, new_start: Some(next) })
    }
    async fn inspect(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        self.record(credentials, "inspect", id)?;
        if self.0.join("remove-pinned-scope").exists() && matches!(id, "demand" | "archive" | "link") {
            return Err(ProviderError::NotFound);
        }
        self.file(credentials, id)
    }
    async fn shortcut_target(&self, credentials: &Credentials, shortcut: &Entry) -> Result<Entry, ProviderError> {
        self.record(credentials, "shortcut", &shortcut.id)?;
        self.file(credentials, &shortcut.shortcut.as_ref().unwrap().target_id).map(|file| file.entry)
    }
    async fn download(&self, credentials: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        self.available(credentials)?;
        self.record(credentials, "download", &entry.id)?;
        if entry.id == "denied" { return Err(ProviderError::PermissionDenied("Download denied by owner".into())); }
        let contents = Self::contents(&credentials.access_token, &entry.id);
        if entry.id == "slow" {
            tokio::fs::write(destination, &contents[..5]).await.map_err(|error| ProviderError::Configuration(error.to_string()))?;
            while self.0.join("hold-download").exists() { tokio::time::sleep(std::time::Duration::from_millis(40)).await; }
        }
        tokio::fs::write(destination, contents).await.map_err(|error| ProviderError::Configuration(error.to_string()))
    }
    async fn upload(&self, credentials: &Credentials, entry: &UploadRequest, _: &Path) -> Result<RemoteFile, ProviderError> {
        self.available(credentials)?;
        self.record(credentials, "upload", &entry.entry.id)?;
        Err(ProviderError::Unavailable)
    }
    async fn mutate_namespace(&self, credentials: &Credentials, file: &RemoteFile, _: Option<&Entry>) -> Result<Option<RemoteFile>, ProviderError> {
        self.record(credentials, "MUTATION", &file.entry.id)?;
        Err(ProviderError::PermissionDenied("No desktop acceptance mutation is authorized".into()))
    }
}

// Render only this controlled child's existing GTK widgets. No screen pixels,
// compositor geometry, synthetic UI, or arbitrary filesystem destinations.
fn install_window_capture() {
    use gtk::prelude::*;
    let Some(directory) = std::env::var_os("SYNCJETTY_SETTINGS_CAPTURE_DIR") else { return; };
    let directory = std::fs::canonicalize(directory).unwrap();
    let root = std::fs::canonicalize(std::env::var_os("SYNCJETTY_SETTINGS_ROOT").unwrap()).unwrap();
    assert!(directory.starts_with(&root) && directory != root, "Capture directory must be a private fixture subdirectory");
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(50), move || {
        let request = directory.join("request");
        let Ok(name) = std::fs::read_to_string(&request) else { return gtk::glib::ControlFlow::Continue; };
        let _ = std::fs::remove_file(request);
        let capture = || -> anyhow::Result<()> {
            let name = name.trim();
            let mut components = Path::new(name).components();
            anyhow::ensure!(matches!(components.next(), Some(std::path::Component::Normal(_))) && components.next().is_none() && name.ends_with(".png"), "Capture requires one PNG filename");
            let destination = directory.join(name);
            anyhow::ensure!(!destination.symlink_metadata().is_ok(), "Capture destination already exists");
            let window = gtk::Window::list_toplevels().into_iter().filter_map(|widget| widget.downcast::<gtk::Window>().ok())
                .find(|window| window.title().as_deref() == Some("Syncjetty Settings")).ok_or_else(|| anyhow::anyhow!("Fixture window unavailable"))?;
            anyhow::ensure!(window.width() > 0 && window.height() > 0, "Fixture window has no rendered extent");
            let paintable = gtk::WidgetPaintable::new(Some(&window));
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, f64::from(window.width()), f64::from(window.height()));
            let node = snapshot.to_node().ok_or_else(|| anyhow::anyhow!("Fixture window snapshot is empty"))?;
            let renderer = window.renderer().ok_or_else(|| anyhow::anyhow!("Fixture renderer unavailable"))?;
            let temporary = directory.join(".capture-pending.png");
            anyhow::ensure!(!temporary.symlink_metadata().is_ok(), "Capture temporary file already exists");
            renderer.render_texture(&node, None).save_to_png(&temporary)?;
            std::fs::rename(temporary, destination)?;
            Ok(())
        };
        if let Err(error) = capture() {
            eprintln!("Fixture widget capture failed: {error:#}");
            let _ = std::fs::write(directory.join("error"), format!("{error:#}"));
        }
        gtk::glib::ControlFlow::Continue
    });
}

#[test]
fn graphical_settings_on_real_desktop() {
    if let Some(role) = std::env::var_os("SYNCJETTY_SETTINGS_CHILD") {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let _entered = runtime.enter();
        match role.to_str().unwrap() {
            "daemon" => runtime.block_on(async {
                let root = PathBuf::from(std::env::var_os("SYNCJETTY_SETTINGS_ROOT").unwrap());
                let daemon = ipc::Daemon::acquire().unwrap();
                let engine = Engine::open_with_disk_space(daemon.state_path(), Dependencies {
                    drive: Arc::new(DesktopDrive(root.clone())), credentials: Arc::new(Vault(root.clone())),
                }, Arc::new(DesktopDisk(root))).unwrap();
                daemon.serve(engine).await.unwrap();
            }),
            "window" => { install_window_capture(); settings::run(ipc::Client::new().unwrap()).unwrap(); }
            "tui" => runtime.block_on(tui::run(ipc::Client::new().unwrap())).unwrap(),
            role => panic!("unknown settings acceptance child: {role}"),
        }
        return;
    }
    if std::env::var("SYNCJETTY_TEST_DESKTOP").as_deref() != Ok("1") {
        eprintln!("SKIPPED GTK desktop acceptance: opt in with SYNCJETTY_TEST_DESKTOP=1 (requires real desktop accessibility and FUSE)");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let output = Process::new("python3").arg("tests/support/settings.py")
        .arg(std::env::current_exe().unwrap()).arg(temp.path()).output().unwrap();
    if !output.status.success() {
        let evidence = temp.keep();
        panic!("Desktop acceptance failed; private child evidence retained at {}\n{}\n{}",
            evidence.display(), String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
}
