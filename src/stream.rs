use super::*;
use sha2::{Digest, Sha256};


impl Engine {
    pub(super) fn enqueue_mount(&self, account_id: String) {
        let engine = self.clone();
        tokio::spawn(async move { engine.mount_account(&account_id).await; });
    }
    pub async fn resume_mounts(&self) -> Result<()> {
        let ids = self.0.state.lock().await.snapshot.accounts.iter().filter(|a| a.activated).map(|a| a.identity.id.clone()).collect::<Vec<_>>();
        for account_id in ids { self.command(Command::Mount { account_id }).await?; }
        self.start_sync_worker();
        Ok(())
    }
    async fn mount_account(&self, id: &str) {
        let _lifecycle = self.0.lifecycle.lock().await;
        if self.0.stopping.load(std::sync::atomic::Ordering::SeqCst) {
            let mut state = self.0.state.lock().await;
            if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == id) { account.mount = MountState::Unmounted; }
            let _ = state.persist();
            return;
        }
        let result = async {
            anyhow::ensure!(!self.0.mounts.lock().unwrap().contains_key(id), "Already mounted");
            let account = self.0.state.lock().await.snapshot.accounts.iter().find(|a| a.identity.id == id).cloned().context("Unknown account")?;
            let _ = self.write_permission(id, &account.identity.root_id, true).await;
            let path = empty_mount(&account.mount_path)?;
            let metadata = fs::metadata(&path)?;
            anyhow::ensure!(account.mount_identity == Some((metadata.dev(), metadata.ino())), "Approved mount directory was replaced or predates streaming activation; select/reapprove its location before mounting");
            anyhow::ensure!(metadata.uid() == unsafe { libc::geteuid() }, "Mount directory must belong to this user");
            let adapter = crate::filesystem::StreamedFs::new(EngineRef(Arc::downgrade(&self.0)), tokio::runtime::Handle::current(), id.to_owned(), account.identity.root_id);
            let session = tokio::task::spawn_blocking(move || fuser::spawn_mount2(adapter, path, &[fuser::MountOption::RW, fuser::MountOption::NoExec, fuser::MountOption::NoSuid, fuser::MountOption::NoDev, fuser::MountOption::FSName("syncjetty".into())])).await??;
            self.0.mounts.lock().unwrap().insert(id.to_owned(), session);
            Ok::<_, anyhow::Error>(())
        }.await;
        let mut state = self.0.state.lock().await;
        if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == id) {
            account.mount = match result { Ok(()) => MountState::Mounted, Err(error) => MountState::Failed(format!("{error:#}. Check fuse3/fusermount3, /dev/fuse access and the approved empty directory; M retries.")) };
        }
        let _ = state.persist();
    }
    pub(super) async fn unmount_account(&self, id: &str) -> bool {
        let _lifecycle = self.0.lifecycle.lock().await;
        self.unmount_locked(id).await
    }
    async fn unmount_locked(&self, id: &str) -> bool {
        let path = self.0.state.lock().await.snapshot.accounts.iter().find(|a| a.identity.id == id).map(|a| a.mount_path.clone());
        if !self.0.mounts.lock().unwrap().contains_key(id) { return true; }
        let Some(path) = path else { return false; };
        // Never use lazy (-z) or forced unmount. Busy applications retain their drive.
        let result = tokio::process::Command::new("fusermount3").arg("-u").arg("--").arg(path).output().await;
        let success = result.as_ref().is_ok_and(|output| output.status.success());
        if success {
            let session = self.0.mounts.lock().unwrap().remove(id);
            if let Some(session) = session { let _ = tokio::task::spawn_blocking(move || session.join()).await; }
        }
        let mut state = self.0.state.lock().await;
        if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == id) {
            if success { account.mount = MountState::Unmounted; }
        }
        if !success { state.snapshot.notice = Some("Cannot unmount busy drive. Close files and application working directories, then U retries; drive remains mounted.".into()); }
        let _ = state.persist();
        success
    }
    pub async fn shutdown(&self) -> bool {
        self.0.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        let _lifecycle = self.0.lifecycle.lock().await;
        let ids = self.0.mounts.lock().unwrap().keys().cloned().collect::<Vec<_>>();
        for id in ids {
            if !self.unmount_locked(&id).await {
                self.0.stopping.store(false, std::sync::atomic::Ordering::SeqCst);
                return false;
            }
        }
        true
    }
    pub(crate) async fn filesystem_listing(&self, account_id: &str, folder_id: &str) -> Result<Vec<Entry>> {
        // FUSE consumes a complete namespace, unlike the UI's paginated metadata view.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(90);
        loop {
            anyhow::ensure!(tokio::time::Instant::now() < deadline, "Directory discovery timed out; retry when online");
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
            let listing = account.listings.iter().find(|l| l.folder_id == folder_id);
            let more = match listing {
                Some(listing) if listing.namespace_available() => return Ok(listing.entries.iter().filter(|entry| listing.hold_reason(entry).is_none()).cloned().collect()),
                Some(listing) if listing.state == Discovery::Loading => { drop(state); tokio::time::sleep(std::time::Duration::from_millis(10)).await; continue; }
                Some(listing) if matches!(listing.state, Discovery::Failed(_)) => bail!("Directory unavailable; retry discovery in the TUI"),
                Some(listing) if listing.state == Discovery::Partial && listing.next_page.is_none() && !listing.replay_pending => bail!("Incomplete directory discovery; no namespace can be safely exposed"),
                Some(listing) => listing.next_page.is_some() || listing.replay_pending,
                None => false,
            };
            if account.listings.iter().any(|l| l.state == Discovery::Loading) { drop(state); tokio::time::sleep(std::time::Duration::from_millis(10)).await; continue; }
            drop(state);
            self.command(Command::Browse { account_id: account_id.into(), folder_id: folder_id.into(), more }).await?;
        }
    }
    pub(crate) async fn filesystem_content(&self, account_id: &str, entry_id: &str) -> Result<fs::File, i32> {
        let lock = self.0.content.lock().unwrap().entry((account_id.to_owned(), entry_id.to_owned())).or_default().clone();
        let _content = lock.lock().await;
        let result = self.download_content(account_id, entry_id).await;
        match result {
            Ok(file) => Ok(file),
            Err(error) => {
                let mut state = self.0.state.lock().await;
                if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id) {
                    if let Some(download) = account.downloads.iter_mut().find(|d| d.entry_id == entry_id) { download.state = ContentState::Failed(format!("{error:#}. Open again to retry.")); }
                }
                state.snapshot.notice = Some(format!("Download failed: {error:#}. Open again to retry."));
                let _ = state.persist();
                Err(libc::EIO)
            }
        }
    }
    pub(super) async fn download_content(&self, account_id: &str, entry_id: &str) -> Result<fs::File> {
        if let Some(file) = self.local_content(account_id, entry_id).await? { return Ok(file); }
        let (entry, remote_entry, cached) = {
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id && a.activated).context("Unknown activated account")?;
            let listing = account.listings.iter().find(|l| l.entries.iter().any(|e| e.id == entry_id)).context("File not discovered in this account")?;
            let entry = listing.entries.iter().find(|e| e.id == entry_id).unwrap().clone();
            anyhow::ensure!(!entry.is_folder() && !entry.mime_type.starts_with("application/vnd.google-apps."), "Native documents and shortcuts are unsupported in this read-only slice");
            if let Some(reason) = listing.hold_reason(&entry) { bail!("{reason}"); }
            anyhow::ensure!(entry.version.is_some(), "Refresh metadata before downloading versioned content");
            let cached = account.downloads.iter().any(|d| d.entry_id == entry_id && d.version == entry.version && matches!(d.state, ContentState::Cached { .. }));
            let mut remote_entry = entry.clone();
            remote_entry.id = remote_entry_id(account, &entry.id).context("File identity is still pending upload")?.to_owned();
            for parent in &mut remote_entry.parents {
                let id = remote_entry_id(account, parent).context("Parent identity is still pending upload")?;
                if id != parent.as_str() { *parent = id.to_owned(); }
            }
            if !cached {
                account.downloads.retain(|d| d.entry_id != entry_id);
                account.downloads.push(Download { entry_id: entry_id.into(), version: entry.version.clone(), state: ContentState::Downloading });
                state.persist()?;
            }
            (entry, remote_entry, cached)
        };
        let key = format!("{:x}", Sha256::digest(serde_json::to_vec(&(account_id, &entry.id, &entry.version))?));
        let complete = self.0.cache.join(&key);
        let partial = self.0.cache.join(format!("{key}.partial"));
        if cached {
            if let Ok(file) = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&complete) {
                if file.metadata()?.len() == entry.size.as_deref().context("Missing file size")?.parse::<u64>()? { return Ok(file); }
            }
        }
        {
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Unknown account")?;
            account.downloads.retain(|d| d.entry_id != entry_id);
            account.downloads.push(Download { entry_id: entry_id.into(), version: entry.version.clone(), state: ContentState::Downloading });
            state.persist()?;
        }
        let _ = fs::remove_file(&partial);
        let result = async {
            let publication = self.0.publication.lock().await;
            let store = self.0.dependencies.credentials.clone();
            let id = account_id.to_owned();
            let credentials = tokio::task::spawn_blocking(move || store.load(&id)).await?.context("Unlock the desktop keyring and reconnect")?;
            let credentials = self.0.dependencies.drive.refresh(&credentials).await.map_err(|error| anyhow::Error::new(error))?;
            let store = self.0.dependencies.credentials.clone();
            let id = account_id.to_owned();
            let saved = credentials.clone();
            tokio::task::spawn_blocking(move || store.save(&id, &saved)).await??;
            drop(publication);
            self.0.dependencies.drive.download(&credentials, &remote_entry, &partial).await?;
            let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&partial)?;
            let bytes = file.metadata()?.len();
            anyhow::ensure!(bytes == entry.size.as_deref().context("Missing file size")?.parse::<u64>()?, "Incomplete download; no contents published");
            file.sync_all()?;
            fs::rename(&partial, &complete)?;
            fs::File::open(&self.0.cache)?.sync_all()?;
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Account unavailable")?;
            anyhow::ensure!(account.listings.iter().flat_map(|l| &l.entries).any(|known| known == &entry), "Metadata changed during download; retry");
            account.downloads.retain(|d| d.entry_id != entry_id);
            account.downloads.push(Download { entry_id: entry_id.into(), version: entry.version.clone(), state: ContentState::Cached { bytes } });
            state.persist()?;
            drop(state);
            // Only bind an inspection to the exact downloaded metadata version and
            // real identity; a newer inspection must not become this copy's baseline.
            // Failure to inspect never invalidates a completed read.
            if let Ok(remote) = self.0.dependencies.drive.inspect(&credentials, &remote_entry.id).await {
                if remote.entry == remote_entry {
                    let mut state = self.0.state.lock().await;
                    if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id) {
                        if account.listings.iter().flat_map(|listing| &listing.entries).any(|known| known == &entry)
                            && remote_entry_id(account, entry_id) == Some(remote_entry.id.as_str())
                            && entry.parents.iter().zip(&remote_entry.parents).all(|(local, remote)| remote_entry_id(account, local) == Some(remote.as_str())) {
                            account.remote_files.retain(|known| known.entry.id != remote_entry.id);
                            account.remote_files.push(remote);
                            state.persist()?;
                        }
                    }
                }
            }
            Ok::<_, anyhow::Error>(file)
        }.await;
        if let Err(error) = &result {
            let _ = fs::remove_file(&partial);
            if error.downcast_ref::<ProviderError>().is_some_and(|error| matches!(error, ProviderError::Unauthorized)) {
                let mut state = self.0.state.lock().await;
                if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id) { account.needs_reconnect = true; }
                state.persist()?;
            }
        }
        result
    }
    pub(super) async fn open_default(&self, account_id: &str, entry_id: &str) -> Result<()> {
        let path = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
            let mut id = entry_id.to_owned();
            let mut names = Vec::new();
            let mut visited = std::collections::HashSet::new();
            while id != account.identity.root_id {
                anyhow::ensure!(visited.insert(id.clone()), "Remote parent cycle; cannot resolve path");
                let listing = account.listings.iter().find(|l| l.entries.iter().any(|e| e.id == id)).context("Parent path not discovered; browse from My Drive first")?;
                let entry = listing.entries.iter().find(|e| e.id == id).unwrap();
                if let Some(reason) = listing.hold_reason(entry) { bail!("{reason}"); }
                names.push(entry.name.clone()); id = listing.folder_id.clone();
            }
            let mut path = account.mount_path.clone();
            for name in names.into_iter().rev() { path.push(name); }
            path
        };
        // Preflight through the same engine so errors are visible even when the desktop opener exits early.
        self.filesystem_content(account_id, entry_id).await.map_err(|_| anyhow::anyhow!("Download failed; see per-file status"))?;
        let mut child = tokio::process::Command::new("xdg-open").arg(path).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().context("Install/configure xdg-utils and a default application")?;
        match tokio::time::timeout(std::time::Duration::from_secs(2), child.wait()).await {
            Ok(status) => anyhow::ensure!(status?.success(), "Default application rejected the file; configure its MIME association"),
            Err(_) => { tokio::spawn(async move { let _ = child.wait().await; }); }
        }
        Ok(())
    }
}
