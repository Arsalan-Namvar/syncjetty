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
impl DesktopDrive {
    fn available(&self, credentials: &Credentials) -> Result<(), ProviderError> {
        if self.0.join(format!("revoked-{}", credentials.access_token)).exists() {
            Err(ProviderError::Unauthorized)
        } else { Ok(()) }
    }
    fn bytes(account: &str) -> Vec<u8> { format!("{account}: streamed bytes\0\u{00ff}\n").into_bytes() }
    fn file(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        self.available(credentials)?;
        let folder = match id { "root" => true, "file" => false, _ => return Err(ProviderError::NotFound) };
        Ok(RemoteFile {
            entry: Entry {
                id: id.into(), name: if folder { "My Drive" } else { "file.bin" }.into(), shortcut: None,
                mime_type: if folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(),
                parents: if folder { vec![] } else { vec!["root".into()] },
                size: (!folder).then(|| Self::bytes(&credentials.access_token).len().to_string()),
                modified_time: None, version: Some("1".into()), content_revision: (!folder).then(|| "content-1".into()),
                access: Some(EntryAccess { shared_with_me: false, owners: vec![], can_edit: true, can_add_children: folder }),
            },
            revision: "etag-1".into(), can_edit: true, can_add_children: folder,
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
        Ok(credentials.clone())
    }
    async fn verify_scope(&self, credentials: &Credentials, folder: &str) -> Result<(), ProviderError> {
        self.file(credentials, folder).map(|_| ())
    }
    async fn list(&self, credentials: &Credentials, folder: &str, _: Option<&str>) -> Result<Page, ProviderError> {
        self.available(credentials)?;
        Ok(Page { entries: if folder == "root" { vec![self.file(credentials, "file")?.entry] } else { vec![] }, next_page: None, incomplete: false })
    }
    async fn list_shared(&self, credentials: &Credentials, _: Option<&str>) -> Result<Page, ProviderError> {
        self.available(credentials)?;
        Ok(Page { entries: vec![], next_page: None, incomplete: false })
    }
    async fn start_changes(&self, credentials: &Credentials) -> Result<String, ProviderError> {
        self.available(credentials)?;
        Ok("cursor".into())
    }
    async fn changes(&self, credentials: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> {
        self.available(credentials)?;
        Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("cursor".into()) })
    }
    async fn inspect(&self, credentials: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> { self.file(credentials, id) }
    async fn download(&self, credentials: &Credentials, _: &Entry, destination: &Path) -> Result<(), ProviderError> {
        self.available(credentials)?;
        tokio::fs::write(destination, Self::bytes(&credentials.access_token)).await.map_err(|error| ProviderError::Configuration(error.to_string()))
    }
    async fn upload(&self, credentials: &Credentials, _: &UploadRequest, _: &Path) -> Result<RemoteFile, ProviderError> {
        self.available(credentials)?;
        Err(ProviderError::Unavailable)
    }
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
                let engine = Engine::open(daemon.state_path(), Dependencies {
                    drive: Arc::new(DesktopDrive(root.clone())), credentials: Arc::new(Vault(root)),
                }).unwrap();
                daemon.serve(engine).await.unwrap();
            }),
            "window" => settings::run(ipc::Client::new().unwrap()).unwrap(),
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
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    eprint!("{}", String::from_utf8_lossy(&output.stdout));
}
