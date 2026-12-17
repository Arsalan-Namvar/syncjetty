use super::*;
use sha2::{Digest, Sha256};
use std::os::unix::fs::FileExt;

impl Engine {
    pub(super) fn working_path(&self, account: &str, entry: &str) -> PathBuf {
        self.0.cache.join(format!("pending-{:x}", Sha256::digest(serde_json::to_vec(&(account, entry)).expect("string identities serialize"))))
    }

    pub(super) fn start_sync_worker(&self) {
        if self.0.sync_worker_started.swap(true, std::sync::atomic::Ordering::SeqCst) { return; }
        let weak = EngineRef(Arc::downgrade(&self.0));
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                let Some(engine) = weak.upgrade() else { break; };
                if engine.0.stopped.is_cancelled() { break; }
                if engine.0.stopping.load(std::sync::atomic::Ordering::SeqCst) { continue; }
                if let Err(error) = engine.reconcile_mounts().await {
                    eprintln!("syncjetty: Cannot reconcile streamed drives: {error:#}");
                }
                let ids = engine.0.state.lock().await.snapshot.accounts.iter().filter(|a| a.activated).map(|a| a.identity.id.clone()).collect::<Vec<_>>();
                for id in ids {
                    let Ok(work) = engine.admit_account_work(&id) else { continue; };
                    engine.enqueue_sync_cycle(id, true, true, work);
                }
            }
        });
    }

    pub(super) fn enqueue_sync(&self, account: String, work: WorkGuard) {
        self.enqueue_sync_cycle(account, true, false, work);
    }

    pub(super) fn enqueue_check(&self, account: String, work: WorkGuard) {
        if !self.account_locks(&account).explicit_check.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.enqueue_sync_cycle(account, false, false, work);
        }
    }

    fn enqueue_sync_cycle(&self, account: String, automatic: bool, periodic: bool, work: WorkGuard) {
        let engine = self.clone();
        let cancel = self.0.discovery_cancellation.lock().unwrap().clone();
        tokio::spawn(async move {
            let _work = work;
            let locks = engine.account_locks(&account);
            let mut cycle = if periodic {
                let Ok(cycle) = locks.cycle.try_lock() else { return; };
                cycle
            } else {
                locks.cycle.lock().await
            };
            if engine.0.stopping.load(std::sync::atomic::Ordering::SeqCst) {
                let mut state = engine.0.state.lock().await;
                // A refused Quit may have reopened admission while this worker
                // waited for state. In that case run the coalesced check instead.
                if engine.0.stopping.load(std::sync::atomic::Ordering::SeqCst) {
                    if !automatic {
                        locks.explicit_check.store(false, std::sync::atomic::Ordering::SeqCst);
                        if let Some(account) = state.snapshot.accounts.iter_mut().find(|known| known.identity.id == account) {
                            account.checking = false;
                            account.check_error = Some("Check interrupted by Quit; use Sync now to retry. Pending work retained.".into());
                            let _ = state.persist();
                        }
                    }
                    return;
                }
            }
            let mut check_metadata = true;
            if automatic {
                // Rate-limit periodic checks, never a requested resume/reconnect.
                if periodic && cycle.is_some_and(|finished| finished.elapsed() < std::time::Duration::from_secs(2)) { return; }
                let mut state = engine.0.state.lock().await;
                let Some(account) = state.snapshot.accounts.iter_mut().find(|known| known.identity.id == account && known.activated) else { return; };
                // The browser owns unfinished pagination. Avoid repeated whole-account
                // checks/persistence while its large inventory is still arriving.
                check_metadata = !periodic || !account.listings.iter().any(|listing| listing.state == Discovery::Loading || (!matches!(listing.state, Discovery::Failed(_)) && (listing.next_page.is_some() || listing.replay_pending)));
                if account.paused || account.work_offline || account.needs_reconnect {
                    account.checking = locks.explicit_check.load(std::sync::atomic::Ordering::SeqCst);
                    let _ = state.persist();
                    return;
                }
                if check_metadata {
                    account.checking = true;
                    account.check_error = None;
                    if state.persist().is_err() { return; }
                }
            }
            if check_metadata {
                let result = DISCOVERY_CANCELLATION.scope(cancel, BACKGROUND_WORK.scope(automatic, engine.poll_discovery(&account))).await;
                let mut state = engine.0.state.lock().await;
                let Some(account) = state.snapshot.accounts.iter_mut().find(|known| known.identity.id == account) else { return; };
                if !automatic { locks.explicit_check.store(false, std::sync::atomic::Ordering::SeqCst); }
                account.checking = automatic && locks.explicit_check.load(std::sync::atomic::Ordering::SeqCst);
                account.check_error = match &result {
                    Ok(()) => {
                        account.last_successful_check = Some(SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs());
                        None
                    },
                    Err(error) => Some(format!("Check did not complete: {error:#}. Pending work retained; retry Sync now when online or reconnect this account.")),
                };
                if state.persist().is_err() { return; }
            }
            if engine.0.stopping.load(std::sync::atomic::Ordering::SeqCst) { return; }
            // A failed storage scope must not starve unrelated, eligible work.
            // Each mutation revalidates its own current scope and baseline.
            BACKGROUND_WORK.scope(true, async {
                engine.sync_namespace(&account).await;
                engine.sync_uploads(&account).await;
                engine.sync_file_pins(&account).await;
            }).await;
            *cycle = Some(tokio::time::Instant::now());
        });
    }

    pub(super) async fn write_credentials(&self, account: &str) -> Result<Credentials> {
        let locks = self.account_locks(account);
        let _credentials = locks.credentials.lock().await;
        self.network_available(account).await?;
        let store = self.0.dependencies.credentials.clone();
        let id = account.to_owned();
        let loaded = tokio::task::spawn_blocking(move || store.load(&id)).await?;
        let credentials = self.credential_result(account, loaded).await?;
        let credentials = self.provider_call(account, self.0.dependencies.drive.refresh(&credentials)).await?;
        self.network_available(account).await?;
        let store = self.0.dependencies.credentials.clone();
        let id = account.to_owned();
        let saved = credentials.clone();
        let saved = tokio::task::spawn_blocking(move || store.save(&id, &saved)).await?;
        self.credential_result(account, saved).await?;
        Ok(credentials)
    }

    pub(super) async fn credential_result<T>(&self, id: &str, result: Result<T>) -> Result<T> {
        let health = match &result {
            Ok(_) => CredentialHealth::Available,
            Err(error) => error.downcast_ref::<CredentialStoreError>().copied().unwrap_or(CredentialStoreError::Other).into(),
        };
        let mut state = self.0.state.lock().await;
        if let Some(account) = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == id) {
            if account.credential_health != health {
                account.credential_health = health;
                state.persist()?;
            }
        }
        // Unknown adapter errors must not leak arbitrary text (or secret values).
        result.map_err(|error| error.downcast_ref::<CredentialStoreError>().copied().unwrap_or(CredentialStoreError::Other).into())
    }

    pub(crate) async fn filesystem_entry(&self, account: &str, entry: &str) -> Result<Entry, i32> {
        let state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account).ok_or(libc::ENOENT)?;
        if entry == shortcuts::PORTAL_ID { return Ok(shortcuts::portal_entry(&account.identity.root_id)); }
        if namespace::hidden(account, entry) { return Err(libc::ENOENT); }
        if let Some(entry) = account.namespace_changes.iter().find(|change| change.entry_id == entry).and_then(|change| change.desired.clone()) { return Ok(entry); }
        account.uploads.iter().find(|u| u.entry_id == entry && !matches!(u.state, UploadState::Uploaded)).map(|u| u.entry.clone())
            .or_else(|| account.listings.iter().flat_map(|l| &l.entries).chain(&account.shortcut_targets).find(|e| e.id == entry).cloned()).ok_or(libc::ENOENT)
    }

    pub(super) async fn write_permission(&self, account_id: &str, entry_id: &str, folder: bool) -> Result<Option<RemoteFile>, i32> {
        let (remote_id, reviewed_version, baseline, known_remote) = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).ok_or(libc::ENOENT)?;
            if account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).find(|entry| entry.id == entry_id)
                .and_then(|entry| entry.access.as_ref()).is_some_and(|access| if folder { !access.can_add_children } else { !access.can_edit }) { return Err(libc::EACCES); }
            let upload = account.uploads.iter().find(|u| u.entry_id == entry_id);
            if upload.is_some_and(|u| u.write_denied) { return Err(libc::EACCES); }
            let remote_id = remote_entry_id(account, entry_id).unwrap_or(entry_id);
            let remote = account.remote_files.iter().find(|r| r.entry.id == remote_id);
            if (account.work_offline || account.needs_reconnect) && remote.is_some_and(|r| if folder { !r.can_add_children } else { !r.can_edit }) { return Err(libc::EACCES); }
            if let Some(upload) = upload.filter(|u| !matches!(u.state, UploadState::Uploaded)) {
                if account.conflicts.iter().any(|c| c.entry_id == entry_id) { return Err(libc::EBUSY); }
                return Ok(upload.baseline.clone());
            }
            let known = account.listings.iter().flat_map(|l| &l.entries).chain(&account.shortcut_targets).find(|e| e.id == entry_id);
            let version = known.and_then(|e| e.version.clone());
            if let Some(baseline) = upload.and_then(|u| u.baseline.as_ref()) {
                let unchanged = known.is_some_and(|entry| {
                    baseline.entry.content_revision.is_some() && discovery::same_content(&baseline.entry, entry)
                        && baseline.entry.name == entry.name
                        && baseline.entry.parents.len() == entry.parents.len()
                        && baseline.entry.parents.iter().zip(&entry.parents).all(|(remote, local)| remote_entry_id(account, local) == Some(remote.as_str()))
                });
                if baseline.entry.version == version || unchanged { return Ok(Some(baseline.clone())); }
            }
            if account.work_offline || account.needs_reconnect {
                if let Some(remote) = remote.filter(|r| folder || r.entry.version == version) { return Ok(Some(remote.clone())); }
            }
            let known_remote = remote.filter(|r| folder || r.entry.version == version).cloned();
            (remote_id.to_owned(), version, upload.and_then(|u| u.baseline.clone()), known_remote)
        };
        let inspected = async {
            let credentials = self.write_credentials(account_id).await.map_err(filesystem_errno)?;
            self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, &remote_id)).await.map_err(provider_errno)
        }.await;
        let remote = match inspected {
            Ok(remote) => remote,
            Err(libc::ENETDOWN) => known_remote.ok_or(libc::ENETDOWN)?,
            Err(error) => return Err(error),
        };
        if if folder { !remote.can_add_children } else { !remote.can_edit } { return Err(libc::EACCES); }
        // A different tag never authorizes replacing reviewed bytes. Drive can
        // advance its output-only version while the strong resource tag is unchanged.
        if !folder && remote.entry.version != reviewed_version
            && baseline.as_ref().is_none_or(|baseline| !same_upload_baseline(&remote, baseline))
        { return Err(libc::EBUSY); }
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).ok_or(libc::ENOENT)?;
        account.remote_files.retain(|r| r.entry.id != remote_id);
        account.remote_files.push(remote.clone());
        state.persist().map_err(|_| libc::EIO)?;
        Ok(Some(remote))
    }

    pub(crate) async fn filesystem_create(&self, account_id: &str, parent: &str, name: &str, folder: bool) -> Result<Entry, i32> {
        let _work = self.admit_account_work(account_id).map_err(|_| libc::EBUSY)?;
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) { return Err(libc::EINVAL); }
        if parent == shortcuts::PORTAL_ID || name == shortcuts::PORTAL_NAME { return Err(libc::EOPNOTSUPP); }
        self.filesystem_listing(account_id, parent).await.map_err(filesystem_errno)?;
        {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).ok_or(libc::ENOENT)?;
            let listing = account.listings.iter().find(|l| l.folder_id == parent).ok_or(libc::EIO)?;
            if listing.entries.iter().any(|entry| entry.name == name) { return Err(libc::EEXIST); }
        }
        self.write_permission(account_id, parent, true).await?;
        let _reservation = self.reserve_space(account_id, parent, 0, false).await.map_err(filesystem_errno)?;
        let mut random = [0u8; 16];
        use rand::RngCore;
        rand::rngs::OsRng.try_fill_bytes(&mut random).map_err(|_| libc::EIO)?;
        let id = format!("local-{:x}", Sha256::digest(random));
        let entry = Entry { shortcut: None, id: id.clone(), name: name.into(), mime_type: if folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(), parents: vec![parent.into()], modified_time: None, size: (!folder).then(|| "0".into()), version: None, content_revision: None, access: None };
        let path = self.working_path(account_id, &id);
        let file = fs::OpenOptions::new().create_new(true).write(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&path).map_err(io_errno)?;
        file.sync_all().map_err(io_errno)?;
        fs::File::open(&self.0.cache).and_then(|dir| dir.sync_all()).map_err(io_errno)?;
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).ok_or(libc::ENOENT)?;
        account.uploads.push(PendingUpload { entry_id: id.clone(), remote_id: None, parent_id: parent.into(), generation: 1, state: UploadState::Pending, baseline: None, entry: entry.clone(), committed_generation: 0, attempt_generation: None, write_denied: false });
        let listing = account.listings.iter_mut().find(|l| l.folder_id == parent).ok_or(libc::EIO)?;
        listing.entries.push(entry.clone());
        // A local unique name stays usable even if remote discovery has failed.
        listing.verified_names.insert(entry.id.clone(), entry.name.clone());
        listing.refresh_namespace();
        if folder { account.listings.push(Listing { folder_id: id, entries: vec![], state: Discovery::Complete, next_page: None, last_success: None, incomplete: false, change_cursor: None, retry_cursor: None, replay_pending: false, namespace_verified: true, duplicate_names: Default::default(), represented_collisions: Default::default(), verified_names: Default::default() }); }
        state.persist().map_err(|_| libc::EIO)?;
        Ok(entry)
    }

    pub(crate) async fn filesystem_writable(&self, account_id: &str, entry_id: &str) -> Result<fs::File, i32> {
        let _work = self.admit_account_work(account_id).map_err(|_| libc::EBUSY)?;
        let mut entry = self.filesystem_entry(account_id, entry_id).await?;
        if entry.is_folder() { return Err(libc::EISDIR); }
        if entry.mime_type.starts_with("application/vnd.google-apps.") { return Err(libc::EOPNOTSUPP); }
        let mut baseline = self.write_permission(account_id, entry_id, false).await?;
        let lock = self.0.content.lock().unwrap().entry((account_id.into(), entry_id.into())).or_default().clone();
        let _guard = lock.lock().await;
        let path = self.working_path(account_id, entry_id);
        let exists = self.0.state.lock().await.snapshot.accounts.iter().find(|a| a.identity.id == account_id).is_some_and(|a| a.uploads.iter().any(|u| u.entry_id == entry_id));
        let clean = self.0.state.lock().await.snapshot.accounts.iter().find(|a| a.identity.id == account_id).and_then(|a| a.uploads.iter().find(|u| u.entry_id == entry_id)).is_none_or(|u| matches!(u.state, UploadState::Uploaded));
        // The durable permission baseline authorizes local work. Revalidate on
        // reconciliation, not before opening already cached bytes for editing.
        let exists = exists && (!clean || self.local_content(account_id, entry_id).await.map_err(filesystem_errno)?.is_some());
        if !exists {
            let (source, downloaded) = self.download_content(account_id, entry_id).await.map_err(filesystem_errno)?;
            if let Some((downloaded_entry, remote)) = downloaded {
                if !remote.can_edit { return Err(libc::EACCES); }
                // Keep the exact downloaded version even if discovery advances again.
                entry = downloaded_entry;
                baseline = Some(remote);
            }
            let _reservation = self.reserve_space(account_id, entry_id, source.metadata().map_err(io_errno)?.len(), false).await.map_err(filesystem_errno)?;
            let mut destination = fs::OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&path).map_err(io_errno)?;
            std::io::copy(&mut &source, &mut destination).map_err(io_errno)?;
            destination.sync_all().map_err(io_errno)?;
            fs::File::open(&self.0.cache).and_then(|dir| dir.sync_all()).map_err(io_errno)?;
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).ok_or(libc::ENOENT)?;
            account.uploads.retain(|upload| upload.entry_id != entry_id);
            account.uploads.push(PendingUpload { entry_id: entry_id.into(), remote_id: Some(baseline.as_ref().map_or_else(|| entry_id.to_owned(), |r| r.entry.id.clone())), parent_id: entry.parents.first().cloned().ok_or(libc::EIO)?, generation: 0, committed_generation: 0, state: UploadState::Uploaded, baseline, entry, attempt_generation: None, write_denied: false });
            state.persist().map_err(|_| libc::EIO)?;
        }
        fs::OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOFOLLOW).open(path).map_err(io_errno)
    }

    pub(crate) async fn filesystem_write(&self, account_id: &str, entry: &str, file: &fs::File, offset: u64, bytes: &[u8], truncate: Option<u64>) -> Result<u32, i32> {
        let _work = self.admit_account_work(account_id).map_err(|_| libc::EBUSY)?;
        let lock = self.0.content.lock().unwrap().entry((account_id.into(), entry.into())).or_default().clone();
        let _guard = lock.lock().await;
        let opened_size = file.metadata().map_err(io_errno)?.len();
        let end = offset.checked_add(bytes.len() as u64).ok_or(libc::EFBIG)?;
        let required = truncate.unwrap_or(opened_size).max(end).saturating_sub(opened_size);
        let _reservation = self.reserve_space(account_id, entry, required, false).await.map_err(filesystem_errno)?;
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).ok_or(libc::ENOENT)?;
        if namespace::hidden(account, entry) { return Err(libc::ENOENT); }
        if account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).find(|known| known.id == entry)
            .and_then(|known| known.access.as_ref()).is_some_and(|access| !access.can_edit) { return Err(libc::EACCES); }
        if account.conflicts.iter().any(|c| c.entry_id == entry) { return Err(libc::EBUSY); }
        let remote_id = remote_entry_id(account, entry).unwrap_or(entry);
        if account.remote_files.iter().any(|r| r.entry.id == remote_id && !r.can_edit) { return Err(libc::EACCES); }
        if account.uploads.iter().any(|u| u.entry_id == entry && u.write_denied) { return Err(libc::EACCES); }
        let upload = account.uploads.iter_mut().find(|u| u.entry_id == entry).ok_or(libc::EBADF)?;
        let current = fs::symlink_metadata(self.working_path(account_id, entry)).map_err(io_errno)?;
        let opened = file.metadata().map_err(io_errno)?;
        if current.dev() != opened.dev() || current.ino() != opened.ino() { return Err(libc::ESTALE); }
        // Persist intent before changing the only local copy. A crash after bytes
        // settle but before the response leaves durable pending work, never clean.
        upload.generation += 1;
        upload.state = UploadState::Pending;
        state.persist().map_err(|_| libc::EIO)?;
        if let Some(size) = truncate { file.set_len(size).map_err(io_errno)?; }
        file.write_all_at(bytes, offset).map_err(io_errno)?;
        file.sync_all().map_err(io_errno)?;
        let size = file.metadata().map_err(io_errno)?.len().to_string();
        let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).ok_or(libc::ENOENT)?;
        let upload = account.uploads.iter_mut().find(|u| u.entry_id == entry).unwrap();
        upload.entry.size = Some(size.clone());
        for known in account.listings.iter_mut().flat_map(|l| &mut l.entries).chain(&mut account.shortcut_targets).filter(|e| e.id == entry) { known.size = Some(size.clone()); }
        state.persist().map_err(|_| libc::EIO)?;
        Ok(bytes.len() as u32)
    }

    pub(super) async fn local_content(&self, account: &str, entry: &str) -> Result<Option<fs::File>> {
        let state = self.0.state.lock().await;
        let account_state = state.snapshot.accounts.iter().find(|a| a.identity.id == account).context("Unknown account")?;
        let Some(upload) = account_state.uploads.iter().find(|u| u.entry_id == entry) else { return Ok(None); };
        let known = account_state.listings.iter().flat_map(|l| &l.entries).chain(&account_state.shortcut_targets).find(|e| e.id == entry);
        if matches!(upload.state, UploadState::Uploaded) && known.is_some_and(|e| upload.baseline.as_ref().is_some_and(|b| !discovery::same_content(&b.entry, e))) { return Ok(None); }
        let path = self.working_path(account, entry);
        let file = match fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&path) {
            Ok(file) => file,
            Err(error) if matches!(upload.state, UploadState::Uploaded) && error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        drop(state);
        self.touch_cache(account, &path).await?;
        Ok(Some(file))
    }

    async fn sync_uploads(&self, account: &str) {
        let locks = self.account_locks(account);
        let Ok(_sync) = locks.sync.try_lock() else { return; };
        let ids = {
            let state = self.0.state.lock().await;
            let Some(account) = state.snapshot.accounts.iter().find(|a| a.identity.id == account && !a.needs_reconnect && !a.work_offline) else { return; };
            account.uploads.iter().filter(|u| !matches!(u.state, UploadState::Uploaded) && !account.conflicts.iter().any(|c| c.entry_id == u.entry_id) && !account.namespace_changes.iter().any(|change| change.entry_id == u.entry_id) && !discovery::scope_held(account, &u.entry_id)).map(|u| u.entry_id.clone()).collect::<Vec<_>>()
        };
        for id in ids {
            if self.0.stopping.load(std::sync::atomic::Ordering::SeqCst) { return; }
            if self.network_available(account).await.is_err() { return; }
            if let Err(error) = self.upload_one(account, &id).await {
                let mut state = self.0.state.lock().await;
                if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account) {
                    // Missing visibility is not a confirmed deletion or a
                    // reviewed conflicting version; retain recoverable work.
                    let conflict = error.downcast_ref::<ProviderError>().is_some_and(|e| matches!(e, ProviderError::Conflict));
                    if conflict && !account.conflicts.iter().any(|c| c.entry_id == id) { account.conflicts.push(PendingConflict { entry_id: id.clone(), reason: error.to_string(), review: None, journal: None, deletion_review: None, deletion_journal: None }); }
                    if error.downcast_ref::<ProviderError>().is_some_and(|e| matches!(e, ProviderError::Unauthorized)) { account.needs_reconnect = true; }
                    if error.downcast_ref::<ProviderError>().is_some_and(|e| matches!(e, ProviderError::PermissionDenied(_))) {
                        let denied_parent = account.uploads.iter().find(|u| u.entry_id == id && u.baseline.is_none()).map(|u| u.parent_id.clone());
                        if let Some(upload) = account.uploads.iter_mut().find(|u| u.entry_id == id) { upload.write_denied = true; }
                        if let Some(parent) = denied_parent {
                            let parent_remote = remote_entry_id(account, &parent).unwrap_or(&parent).to_owned();
                            if let Some(remote) = account.remote_files.iter_mut().find(|r| r.entry.id == parent_remote) { remote.can_add_children = false; }
                            if let Some(upload) = account.uploads.iter_mut().find(|u| u.entry_id == parent) { upload.write_denied = true; }
                        }
                        if let Some(upload) = account.uploads.iter().find(|u| u.entry_id == id) {
                            if let Some(remote_id) = upload.remote_id.as_deref() {
                                if let Some(remote) = account.remote_files.iter_mut().find(|r| r.entry.id == remote_id) {
                                    remote.can_edit = false;
                                } else if let Some(mut remote) = upload.baseline.clone() {
                                    remote.can_edit = false;
                                    account.remote_files.push(remote);
                                }
                            }
                        }
                    }
                    if let Some(upload) = account.uploads.iter_mut().find(|u| u.entry_id == id) {
                        upload.state = UploadState::Failed(match error.downcast_ref::<ProviderError>() {
                            Some(ProviderError::PermissionDenied(_)) => format!("{error}. Ask the owner to restore write/add permission, then sync to revalidate and retry. Accepted local contents are retained, not uploaded."),
                            Some(ProviderError::NotFound) => "Drive identity is missing or no longer visible. Restore access, then sync to revalidate; absence does not confirm deletion. Accepted local contents are retained.".into(),
                            _ => error.to_string(),
                        });
                    }
                }
                state.snapshot.notice = Some(format!("Upload retained locally: {error:#}"));
                let _ = state.persist();
                if error.downcast_ref::<ProviderError>().is_some_and(|error| matches!(error, ProviderError::Unauthorized | ProviderError::Unavailable)) { return; }
            }
        }
    }

    async fn upload_one(&self, account_id: &str, entry_id: &str) -> Result<()> {
        let transfer = self.0.transfers.lock().unwrap().entry((account_id.into(), entry_id.into())).or_default().clone();
        let Ok(_transfer) = transfer.try_lock() else { return Ok(()); };
        {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Missing account")?;
            if account.conflicts.iter().any(|conflict| conflict.entry_id == entry_id) || discovery::scope_held(account, entry_id) { return Ok(()); }
        }
        let credentials = self.write_credentials(account_id).await?;
        let mut upload = self.0.state.lock().await.snapshot.accounts.iter().find(|a| a.identity.id == account_id).and_then(|a| a.uploads.iter().find(|u| u.entry_id == entry_id)).cloned().context("Missing pending upload")?;
        let parent = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Missing account")?;
            if let Some(parent) = account.uploads.iter().find(|u| u.entry_id == upload.parent_id) {
                anyhow::ensure!(matches!(parent.state, UploadState::Uploaded), "Parent folder is still pending upload");
                parent.remote_id.clone().context("Parent identity unavailable")?
            } else { upload.parent_id.clone() }
        };
        self.verify_conflict_ancestry(account_id, &credentials, &parent).await?;
        if upload.baseline.is_none() && upload.write_denied {
            let remote = self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, &parent)).await?;
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Missing account")?;
            account.remote_files.retain(|r| r.entry.id != parent);
            account.remote_files.push(remote.clone());
            if remote.can_add_children {
                if let Some(parent) = account.uploads.iter_mut().find(|u| u.entry_id == upload.parent_id) { parent.write_denied = false; }
            }
            state.persist()?;
            if !remote.can_add_children { return Err(ProviderError::PermissionDenied("Parent folder does not permit creates".into()).into()); }
        }
        if upload.remote_id.is_none() {
            let id = self.provider_call(account_id, self.0.dependencies.drive.reserve_id(&credentials)).await?;
            let mut state = self.0.state.lock().await;
            let pending = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).and_then(|a| a.uploads.iter_mut().find(|u| u.entry_id == entry_id)).context("Missing pending upload")?;
            pending.remote_id = Some(id.clone()); state.persist()?;
            upload.remote_id = Some(id);
        }
        let remote_id = upload.remote_id.clone().context("Missing remote identity")?;
        let expected = match self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, &remote_id)).await {
            Ok(remote) => {
                self.require_my_drive_entry(account_id, &credentials, &remote.entry).await?;
                {
                    let mut state = self.0.state.lock().await;
                    let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Missing account")?;
                    account.remote_files.retain(|r| r.entry.id != remote_id);
                    account.remote_files.push(remote.clone());
                    state.persist()?;
                }
                if let Some(attempt) = upload.attempt_generation {
                    let snapshot = self.working_path(account_id, &format!("{entry_id}-upload-{attempt}"));
                    let mime_matches = remote.entry.mime_type == upload.entry.mime_type
                        || (upload.baseline.is_none() && upload.entry.mime_type == "application/octet-stream"
                            && !remote.entry.mime_type.is_empty() && !remote.entry.mime_type.starts_with("application/vnd.google-apps."));
                    if remote.entry.name == upload.entry.name && remote.entry.parents == [parent.clone()] && mime_matches {
                        let verified = if remote.entry.is_folder() { true } else {
                            let verification = self.working_path(account_id, &format!("{entry_id}-verify"));
                            let _reservation = self.reserve_space(account_id, entry_id, remote.entry.size.as_deref().context("Missing verification size")?.parse()?, false).await?;
                            let downloaded = self.provider_call(account_id, self.0.dependencies.drive.download(&credentials, &remote.entry, &verification)).await;
                            let same = match downloaded {
                                Ok(()) => files_equal(&snapshot, &verification)?,
                                Err(error) => { let _ = fs::remove_file(&verification); return Err(error.into()); }
                            };
                            let _ = fs::remove_file(verification);
                            same
                        };
                        if verified {
                            self.complete_upload(account_id, entry_id, attempt, remote).await?;
                            let _ = fs::remove_file(snapshot);
                            return Ok(());
                        }
                    }
                }
                let baseline = upload.baseline.as_ref().ok_or(ProviderError::Conflict)?;
                if !same_upload_baseline(&remote, baseline) {
                    if baseline.entry.content_revision.is_none() || !discovery::same_content(&remote.entry, &baseline.entry) {
                        return Err(ProviderError::Conflict.into());
                    }
                    let (_, outside) = self.resolve_change_ancestry(account_id, &credentials, vec![MetadataChange { id: remote_id.clone(), entry: Some(remote.entry.clone()), removed: false }]).await?;
                    if outside.contains(&remote_id) {
                        let mut state = self.0.state.lock().await;
                        let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Missing account")?;
                        if !account.conflicts.iter().any(|c| c.entry_id == entry_id) { account.conflicts.push(PendingConflict { entry_id: entry_id.into(), reason: "Drive move outside streamed scope versus local edit; explicitly choose Delete both or Keep edited file on both".into(), review: None, journal: None, deletion_review: None, deletion_journal: None }); }
                        state.persist()?;
                        return Err(ProviderError::Conflict.into());
                    }
                    // Only bytes are pending: merge an independent Drive rename/move and use its fresh validator.
                    upload.entry.name = remote.entry.name.clone();
                    upload.entry.parents = remote.entry.parents.clone();
                    upload.parent_id = remote.entry.parents.first().cloned().ok_or(ProviderError::InvalidResponse)?;
                    let mut state = self.0.state.lock().await;
                    let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Missing account")?;
                    let pending = account.uploads.iter_mut().find(|u| u.entry_id == entry_id).context("Missing pending upload")?;
                    pending.entry.name = upload.entry.name.clone();
                    pending.entry.parents = upload.entry.parents.clone();
                    pending.parent_id = upload.parent_id.clone();
                    pending.baseline = Some(remote.clone());
                    let parent_id = mount_entry_id(account, &upload.parent_id).to_owned();
                    let pending = account.uploads.iter_mut().find(|u| u.entry_id == entry_id).context("Missing pending upload")?;
                    pending.parent_id = parent_id;
                    state.persist()?;
                }
                if !remote.can_edit { return Err(ProviderError::PermissionDenied("File is no longer writable".into()).into()); }
                Some(remote.revision)
            }
            Err(ProviderError::NotFound) if upload.baseline.is_none() => None,
            Err(error) => return Err(error.into()),
        };
        let lock = self.0.content.lock().unwrap().entry((account_id.into(), entry_id.into())).or_default().clone();
        let _reservation = self.reserve_space(account_id, entry_id, fs::metadata(self.working_path(account_id, entry_id))?.len(), false).await?;
        let snapshot;
        {
            let _guard = lock.lock().await;
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Missing account")?;
            anyhow::ensure!(!account.conflicts.iter().any(|conflict| conflict.entry_id == entry_id) && !discovery::scope_held(account, entry_id), "Upload held for discovery or conflict review");
            upload = account.uploads.iter().find(|u| u.entry_id == entry_id).cloned().context("Missing pending upload")?;
            snapshot = self.working_path(account_id, &format!("{entry_id}-upload-{}", upload.generation));
            let source = self.working_path(account_id, entry_id);
            fs::copy(source, &snapshot)?;
            fs::File::open(&snapshot)?.sync_all()?;
            fs::File::open(&self.0.cache)?.sync_all()?;
            let pending = account.uploads.iter_mut().find(|u| u.entry_id == entry_id).unwrap();
            pending.state = UploadState::Uploading;
            pending.attempt_generation = Some(upload.generation);
            state.persist()?;
        }
        let mut entry = upload.entry.clone(); entry.id = remote_id;
        entry.parents = vec![if upload.parent_id.starts_with("local-") { parent } else { upload.parent_id.clone() }];
        if !entry.is_folder() { entry.size = Some(fs::metadata(&snapshot)?.len().to_string()); }
        let result = self.provider_call(account_id, self.0.dependencies.drive.upload(&credentials, &UploadRequest { entry, expected_revision: expected }, &snapshot)).await;
        let remote = result?;
        self.complete_upload(account_id, entry_id, upload.generation, remote).await?;
        let _ = fs::remove_file(&snapshot);
        Ok(())
    }

    async fn complete_upload(&self, account_id: &str, entry_id: &str, generation: u64, remote: RemoteFile) -> Result<()> {
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Missing account")?;
        let pending = account.uploads.iter_mut().find(|u| u.entry_id == entry_id).context("Missing pending upload")?;
        pending.baseline = Some(remote.clone()); pending.committed_generation = generation;
        pending.attempt_generation = None;
        pending.write_denied = false;
        pending.state = if pending.generation == generation { UploadState::Uploaded } else { UploadState::Pending };
        pending.entry.version = remote.entry.version.clone();
        pending.entry.mime_type = remote.entry.mime_type.clone();
        pending.entry.content_revision = remote.entry.content_revision.clone();
        for known in account.listings.iter_mut().flat_map(|l| &mut l.entries).chain(&mut account.shortcut_targets).filter(|e| e.id == entry_id) {
            known.version = remote.entry.version.clone();
            known.mime_type = remote.entry.mime_type.clone();
            known.content_revision = remote.entry.content_revision.clone();
        }
        state.persist()?;
        drop(state);
        self.enqueue_cache_trim(account_id.into());
        Ok(())
    }
}

fn same_upload_baseline(left: &RemoteFile, right: &RemoteFile) -> bool {
    left.revision == right.revision && same_upload_metadata(&left.entry, &right.entry)
}

fn io_errno(error: std::io::Error) -> i32 { error.raw_os_error().unwrap_or(libc::EIO) }
pub(super) fn filesystem_errno(error: anyhow::Error) -> i32 {
    if let Some(error) = error.downcast_ref::<std::io::Error>() { return error.raw_os_error().unwrap_or(libc::EIO); }
    error.downcast_ref::<ProviderError>().cloned().map_or(libc::EIO, provider_errno)
}
fn provider_errno(error: ProviderError) -> i32 {
    match error { ProviderError::PermissionDenied(_) => libc::EACCES, ProviderError::NotFound => libc::ENOENT, ProviderError::Conflict => libc::EBUSY, ProviderError::Unavailable => libc::ENETDOWN, _ => libc::EIO }
}

pub(super) fn files_equal(left: &Path, right: &Path) -> Result<bool> {
    use std::io::Read;
    let mut left = fs::File::open(left)?;
    let mut right = fs::File::open(right)?;
    if left.metadata()?.len() != right.metadata()?.len() { return Ok(false); }
    let mut a = [0u8; 64 * 1024];
    let mut b = [0u8; 64 * 1024];
    loop {
        let count = left.read(&mut a)?;
        if count == 0 { return Ok(true); }
        right.read_exact(&mut b[..count])?;
        if a[..count] != b[..count] { return Ok(false); }
    }
}
