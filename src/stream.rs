use super::*;

// mountinfo escapes exactly these four bytes, including in non-UTF-8 paths.
fn mountinfo_path(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    let mut encoded = Vec::new();
    for byte in path.as_os_str().as_bytes() {
        match byte {
            b' ' => encoded.extend_from_slice(b"\\040"),
            b'\t' => encoded.extend_from_slice(b"\\011"),
            b'\n' => encoded.extend_from_slice(b"\\012"),
            b'\\' => encoded.extend_from_slice(b"\\134"),
            _ => encoded.push(*byte),
        }
    }
    encoded
}

fn kernel_mount_id(path: &Path, identity: (u64, u64)) -> Result<u64> {
    let encoded = mountinfo_path(path);
    let device = format!("{}:{}", libc::major(identity.0), libc::minor(identity.0));
    let mounts = fs::read("/proc/self/mountinfo").context("Read mounted drive identity")?;
    let mut matched = None;
    for line in mounts.split(|byte| *byte == b'\n') {
        let mut fields = line.split(|byte| *byte == b' ');
        let id = fields.next().unwrap_or_default();
        let mounted_device = fields.nth(1);
        let root = fields.next();
        if fields.next() != Some(encoded.as_slice()) { continue; }
        anyhow::ensure!(matched.is_none(), "Multiple mounts occupy the account location; refusing ambiguous ownership");
        anyhow::ensure!(mounted_device == Some(device.as_bytes()) && root == Some(b"/"), "Account mount location is occupied by a different filesystem");
        matched = Some(std::str::from_utf8(id)?.parse()?);
    }
    matched.context("Streamed mount disappeared before its identity could be recorded")
}

fn kernel_session_connected(connection: &std::os::fd::OwnedFd) -> Result<bool> {
    use std::os::fd::AsRawFd;
    let mut descriptor = libc::pollfd { fd: connection.as_raw_fd(), events: 0, revents: 0 };
    loop {
        if unsafe { libc::poll(&mut descriptor, 1, 0) } >= 0 {
            return Ok(descriptor.revents & (libc::POLLERR | libc::POLLHUP) == 0);
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted { return Err(error).context("Check streamed drive connection"); }
    }
}

async fn recover_disconnected_mount(account: &Account) -> Result<()> {
    let path = &account.mount_path;
    anyhow::ensure!(account.activated && account.mount_identity.is_some(), "Only approved account mounts can be recovered");
    anyhow::ensure!(path.is_absolute() && path.parent().is_some(), "Invalid approved mount location");
    let mut current = PathBuf::new();
    for component in path.components() {
        anyhow::ensure!(matches!(component, Component::RootDir | Component::Normal(_)), "Invalid approved mount path");
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => anyhow::ensure!(!metadata.file_type().is_symlink(), "Mount path cannot traverse symbolic links"),
            Err(error) if current == *path && error.raw_os_error() == Some(libc::ENOTCONN) => break,
            // Missing/replaced/unavailable roots are not disconnected FUSE
            // ownership evidence. Normal activation validation handles them.
            Err(_) => return Ok(()),
        }
        if current == *path { return Ok(()); }
    }
    let encoded = mountinfo_path(path);
    let mounts = fs::read("/proc/self/mountinfo").context("Read mount ownership before disconnected-drive recovery")?;
    let owner = format!("user_id={}", unsafe { libc::geteuid() });
    let mut matched = false;
    for line in mounts.split(|byte| *byte == b'\n') {
        let mut fields = line.split(|byte| *byte == b' ');
        let root = fields.nth(3);
        if fields.next() != Some(encoded.as_slice()) { continue; }
        anyhow::ensure!(!matched, "Multiple mounts occupy the approved location; refusing automatic recovery");
        matched = true;
        let separator = fields.find(|field| *field == b"-");
        let kind = fields.next();
        let source = fields.next();
        let options = fields.next().unwrap_or_default();
        anyhow::ensure!(root == Some(b"/") && separator.is_some()
            && matches!(kind, Some(b"fuse") | Some(b"fuse.syncjetty"))
            && source == Some(b"syncjetty")
            && options.split(|byte| *byte == b',').any(|option| option == owner.as_bytes()),
            "Disconnected mount is not this user's Syncjetty filesystem; refusing recovery");
    }
    anyhow::ensure!(matched, "Disconnected mount has no verified Syncjetty ownership; refusing recovery");
    anyhow::ensure!(fs::symlink_metadata(path).is_err_and(|error| error.raw_os_error() == Some(libc::ENOTCONN)),
        "Mount changed while recovering; refusing to unmount a live filesystem");
    // A disconnected FUSE server cannot serve requests. Still never force or
    // lazy-detach it: kernel busy checks protect remaining handles/directories.
    let output = tokio::process::Command::new("fusermount3").arg("-u").arg("--").arg(path).output().await?;
    anyhow::ensure!(output.status.success(), "Cannot recover disconnected drive at {}: {}. Close remaining files/directories and retry Mount", path.display(), String::from_utf8_lossy(&output.stderr).trim());
    Ok(())
}

impl Engine {
    /// Metadata-only desktop projection of live, engine-owned mount sessions.
    pub async fn mounted_drives(&self) -> Result<Vec<crate::drives::MountedDrive>> {
        let _lifecycle = self.0.lifecycle.lock().await;
        self.reconcile_mounts_locked().await?;
        let state = self.0.state.lock().await;
        let sessions = self.0.mounts.lock().unwrap();
        state.snapshot.accounts.iter().filter_map(|account| {
            let session = sessions.get(&account.identity.id)?;
            if kernel_mount_id(&account.mount_path, session.root_identity).ok() != Some(session.mount_id) {
                return Some(Err(anyhow::anyhow!("Account {} mount location changed; desktop publication refused to expose unrelated storage. Restore its approved mounted root and retry", account.identity.id)));
            }
            Some(url::Url::from_file_path(&account.mount_path)
                .map_err(|_| anyhow::anyhow!("Approved mount location cannot be represented as a file URI"))
                .map(|uri| crate::drives::MountedDrive {
                    account_id: account.identity.id.clone(), email: account.identity.email.clone(),
                    mount_id: session.presentation_token, root_uri: uri.into(), icon: "folder-google-drive".into(),
                }))
        }).collect()
    }

    /// Acknowledged, session-fenced safe removal for desktop adapters. Caller
    /// cancellation never cancels an admitted filesystem lifecycle operation.
    pub async fn unmount_drive(&self, account_id: &str, mount_id: u64) -> Result<()> {
        let work = self.admit_account_work(account_id)?;
        let engine = self.clone();
        let id = account_id.to_owned();
        tokio::spawn(async move {
            let _work = work;
            let _lifecycle = engine.0.lifecycle.lock().await;
            engine.reconcile_mounts_locked().await?;
            anyhow::ensure!(engine.0.mounts.lock().unwrap().get(&id).is_some_and(|session| session.presentation_token == mount_id),
                "This account drive changed or was unmounted. Refresh the device list before retrying; no mount was removed");
            let success = engine.unmount_locked(&id).await;
            let mut state = engine.0.state.lock().await;
            if !success {
                anyhow::bail!("{}", state.snapshot.drive_unmount_errors.get(&id).map(String::as_str).unwrap_or("Safe unmount failed; review account status and retry"));
            }
            state.snapshot.notifications.problems.retain(|problem| problem.account_id != id || problem.kind != "mount");
            state.snapshot.notice = Some(format!("Account {id} safely unmounted. Pending contents and credentials retained; this does not confirm cloud completion."));
            state.persist()
        }).await?
    }

    pub(crate) async fn drive_presentation_error(&self, error: Option<String>) -> Result<()> {
        let mut state = self.0.state.lock().await;
        if state.snapshot.drive_presentation_error != error {
            state.snapshot.drive_presentation_error = error;
            state.persist()?;
        }
        Ok(())
    }

    pub(super) async fn reconcile_mounts(&self) -> Result<()> {
        // Snapshot polling must remain available while mounting or an opener is
        // handing off. Those lifecycle owners publish their own final outcome.
        let Ok(_lifecycle) = self.0.lifecycle.try_lock() else { return Ok(()); };
        self.reconcile_mounts_locked().await
    }

    pub(super) async fn reconcile_mounts_locked(&self) -> Result<()> {
        if self.0.mounts.lock().unwrap().is_empty() { return Ok(()); }
        let mounts = fs::read("/proc/self/mountinfo").context("Reconcile streamed drive availability")?;
        let live = mounts.split(|byte| *byte == b'\n').filter_map(|line| {
            std::str::from_utf8(line.split(|byte| *byte == b' ').next()?).ok()?.parse::<u64>().ok()
        }).collect::<HashSet<_>>();
        let mut state = self.0.state.lock().await;
        let retired = {
            let mut sessions = self.0.mounts.lock().unwrap();
            let mut ids = Vec::new();
            for (id, mount) in sessions.iter() {
                // Kernel mount IDs and filesystem device numbers can both be
                // recycled before this session's background thread exits. The
                // original FUSE connection distinguishes that new filesystem.
                if !live.contains(&mount.mount_id) || !kernel_session_connected(&mount.fuse_connection)? { ids.push(id.clone()); }
            }
            ids.into_iter().map(|id| { let mount = sessions.remove(&id).unwrap(); (id, mount) }).collect::<Vec<_>>()
        };
        if retired.is_empty() { return Ok(()); }
        for (id, _) in &retired {
            if let Some(account) = state.snapshot.accounts.iter_mut().find(|account| &account.identity.id == id) {
                account.mount = MountState::Unmounted;
            }
            state.snapshot.drive_unmount_errors.remove(id);
        }
        let persisted = state.persist();
        drop(state);
        // Joining a retired FUSE thread is cleanup, not lifecycle admission or
        // status retrieval. It may still be finishing an old filesystem request.
        for (_, mount) in retired {
            // This resource was already owned before retirement; cleanup must
            // remain tracked even after Quit closes admission for new work.
            let work = {
                let mut active = self.0.work.lock().unwrap();
                active.active += 1;
                WorkGuard(self.0.clone(), None)
            };
            // fuser's mount guard checks its original FUSE fd on drop, so this
            // does not unmount a replacement filesystem at the old path.
            tokio::task::spawn_blocking(move || { let _work = work; mount.session.join(); });
        }
        persisted
    }

    pub(super) fn enqueue_mount(&self, account_id: String, work: WorkGuard) {
        let engine = self.clone();
        tokio::spawn(async move { let _work = work; engine.mount_account(&account_id).await; });
    }
    pub async fn resume_mounts(&self) -> Result<()> {
        let state = self.0.state.lock().await;
        let ids = state.snapshot.accounts.iter().filter(|a| a.activated && !state.snapshot.disconnect_removals.iter().any(|removal| removal.identity.id == a.identity.id)).map(|a| a.identity.id.clone()).collect::<Vec<_>>();
        drop(state);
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
            recover_disconnected_mount(&account).await?;
            let _ = BACKGROUND_WORK.scope(true, self.write_permission(id, &account.identity.root_id, true)).await;
            let path = empty_mount(&account.mount_path)?;
            let metadata = fs::metadata(&path)?;
            anyhow::ensure!(account.mount_identity == Some((metadata.dev(), metadata.ino())), "Approved mount directory was replaced or predates streaming activation; select/reapprove its location before mounting");
            anyhow::ensure!(metadata.uid() == unsafe { libc::geteuid() }, "Mount directory must belong to this user");
            let namespace = Arc::new(StdMutex::new(crate::filesystem::Namespace::default()));
            let adapter = crate::filesystem::StreamedFs::new(EngineRef(Arc::downgrade(&self.0)), tokio::runtime::Handle::current(), id.to_owned(), account.identity.root_id, namespace.clone());
            let mounted_path = path.clone();
            // Kernel mount IDs may be reused immediately after unmount. Desktop
            // actions must identify this engine session, not a recycled mount ID.
            let presentation_token = self.0.next_mount_token.try_update(std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst, |token| token.checked_add(1))
                .map_err(|_| anyhow::anyhow!("Mount session tokens exhausted; restart the engine before mounting"))?;
            let (session, fuse_connection, root_identity, mount_id) = tokio::task::spawn_blocking(move || {
                use std::os::fd::AsFd;
                let session = fuser::Session::new(adapter, path, &[fuser::MountOption::RW, fuser::MountOption::NoExec, fuser::MountOption::NoSuid, fuser::MountOption::NoDev, fuser::MountOption::FSName("syncjetty".into())])?;
                let fuse_connection = session.as_fd().try_clone_to_owned()?;
                let session = session.spawn()?;
                let metadata = fs::symlink_metadata(&mounted_path)?;
                let root_identity = (metadata.dev(), metadata.ino());
                let mount_id = kernel_mount_id(&mounted_path, root_identity)?;
                Ok::<_, anyhow::Error>((session, fuse_connection, root_identity, mount_id))
            }).await??;
            self.0.mounts.lock().unwrap().insert(id.to_owned(), MountedSession { session, fuse_connection, namespace, root_identity, mount_id, presentation_token, storage_opens: Arc::new(std::sync::atomic::AtomicUsize::new(0)) });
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
        if !self.unmount_locked(id).await { return false; }
        // Only an explicit successful unmount retires an unavailable-drive
        // problem. Shutdown also unmounts, but must preserve it for restart.
        let mut state = self.0.state.lock().await;
        if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == id) {
            account.mount = MountState::Unmounted;
        }
        state.snapshot.notifications.problems.retain(|p| p.account_id != id || p.kind != "mount");
        state.persist().is_ok()
    }
    pub(super) async fn unmount_locked(&self, id: &str) -> bool {
        let result = async {
            self.reconcile_mounts_locked().await.context("Reconcile account before safe unmount")?;
            let account = self.0.state.lock().await.snapshot.accounts.iter().find(|a| a.identity.id == id).cloned().context("Unknown account")?;
            if !self.0.mounts.lock().unwrap().contains_key(id) {
                recover_disconnected_mount(&account).await?;
                return Ok::<_, anyhow::Error>(());
            }
            let (opening, expected) = {
                let sessions = self.0.mounts.lock().unwrap();
                let mount = sessions.get(id).unwrap();
                (mount.storage_opens.load(std::sync::atomic::Ordering::SeqCst) != 0, (mount.root_identity, mount.mount_id))
            };
            anyhow::ensure!(!opening, "while its storage opener is running. Close the file manager if needed, then retry");
            anyhow::ensure!(kernel_mount_id(&account.mount_path, expected.0).ok() == Some(expected.1),
                "its mount location changed; refusing to remove unrelated storage. Restore the account mount location and retry");
            // Never use lazy (-z) or forced unmount. Kernel busy checks retain
            // active open files and working directories, including other apps.
            let output = tokio::process::Command::new("fusermount3").arg("-u").arg("--").arg(&account.mount_path).output().await
                .context("Could not run fusermount3; install fuse3 and retry")?;
            anyhow::ensure!(output.status.success(), "fusermount3 exited {}: {}. Close files and working directories or fix the unmount error, then retry", output.status, String::from_utf8_lossy(&output.stderr).trim());
            let session = self.0.mounts.lock().unwrap().remove(id);
            if let Some(mount) = session { let _ = tokio::task::spawn_blocking(move || mount.session.join()).await; }
            Ok(())
        }.await;
        let mut state = self.0.state.lock().await;
        match result {
            Ok(()) => {
                if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == id) { account.mount = MountState::Unmounted; }
                state.snapshot.drive_unmount_errors.remove(id);
            }
            Err(error) => {
                let message = format!("Cannot unmount account {id}: {error:#}; the drive remains mounted.");
                state.snapshot.notice = Some(message.clone());
                state.snapshot.drive_unmount_errors.insert(id.into(), message);
                let _ = state.persist();
                return false;
            }
        }
        state.persist().is_ok()
    }
    pub async fn shutdown(&self) -> bool {
        let engine = self.clone();
        tokio::spawn(async move { engine.shutdown_checked().await.is_ok() }).await.unwrap_or(false)
    }

    pub(super) async fn shutdown_checked(&self) -> Result<()> {
        let _quit = self.0.quit.lock().await;
        if self.0.stopped.is_cancelled() { return Ok(()); }
        self.reconcile_mounts().await?;
        {
            let _active = self.0.work.lock().unwrap();
            self.0.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let result = async {
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
            // Cancel consent, but never cancel a provider mutation or an
            // acknowledged save. Its registered owner must finish publishing.
            {
                // A credential save already in publication must commit its
                // account identity before Quit can cancel any later consent.
                // Timing out only drops this waiter, never the publication.
                let _publication = tokio::time::timeout_at(deadline, self.0.publication.lock()).await
                    .context("Cannot quit while credential publication is still in flight. Let the keyring save finish and retry; the engine remains running")?;
                let mut state = self.0.state.lock().await;
                state.authorization.cancel();
                // The authorization worker owns final settlement and clears
                // its projection only after consent/publication has stopped.
                state.authorization_reservations.clear();
                self.0.discovery_cancellation.lock().unwrap().cancel();
                for account in &mut state.snapshot.accounts {
                    if account.checking {
                        account.checking = false;
                        account.check_error = Some("Check interrupted by Quit; use Sync now to retry. Pending work retained.".into());
                    }
                }
                // Commit these transient fields with the final success/refusal
                // below; serializing a large inventory here delays admitted
                // owners and consumes their drain deadline without new durability.
                state.snapshot.notice = Some("Stopping: waiting for admitted operations; pending contents and conflicts are retained.".into());
            }
            let opening = self.0.mounts.lock().unwrap().iter().filter(|(_, mount)| mount.storage_opens.load(std::sync::atomic::Ordering::SeqCst) != 0).map(|(id, _)| id.clone()).collect::<Vec<_>>();
            anyhow::ensure!(opening.is_empty(), "Cannot quit: account(s) {} have a running storage/file opener. Close it and retry; the engine remains running.", opening.join(", "));
            tokio::time::timeout_at(deadline, async {
                loop {
                    let idle = self.0.idle.notified();
                    tokio::pin!(idle);
                    idle.as_mut().enable();
                    if self.0.work.lock().unwrap().active == 0 { break; }
                    idle.await;
                }
            }).await.context("Cannot quit while operations are still in flight. Let them finish and retry; the engine remains running")?;
            let _lifecycle = self.0.lifecycle.lock().await;
            let ids = self.0.state.lock().await.snapshot.accounts.iter().filter(|account| account.activated).map(|account| account.identity.id.clone()).collect::<Vec<_>>();
            let mut blocked = Vec::new();
            for id in ids {
                if !self.unmount_locked(&id).await {
                    let reason = self.0.state.lock().await.snapshot.notice.clone().unwrap_or_else(|| "Unmount did not complete".into());
                    blocked.push(format!("{id}: {reason}"));
                }
            }
            anyhow::ensure!(blocked.is_empty(), "Cannot quit: account(s) {} could not be safely unmounted. Close open files, working directories and file managers, check the status notice, then retry Quit; the engine remains running.", blocked.join(", "));
            // Unmount reconciliation can retire a disconnected session after
            // the first drain. Keep lifecycle ownership until cleanup finishes.
            tokio::time::timeout_at(deadline, async {
                loop {
                    let idle = self.0.idle.notified();
                    tokio::pin!(idle);
                    idle.as_mut().enable();
                    if self.0.work.lock().unwrap().active == 0 { break; }
                    idle.await;
                }
            }).await.context("Cannot quit while retired drive cleanup is still in flight. Let it finish and retry; the engine remains running")?;
            let mut state = self.0.state.lock().await;
            state.snapshot.notice = Some("Quit completed: all drives safely unmounted. Pending contents and conflicts retained for restart.".into());
            state.persist()?;
            Ok::<_, anyhow::Error>(())
        }.await;
        match result {
            Ok(()) => { self.0.stopped.cancel(); Ok(()) }
            Err(error) => {
                {
                    let mut cancel = self.0.discovery_cancellation.lock().unwrap();
                    if cancel.is_cancelled() { *cancel = CancellationToken::new(); }
                }
                self.0.stopping.store(false, std::sync::atomic::Ordering::SeqCst);
                let mut state = self.0.state.lock().await;
                state.snapshot.notice = Some(format!("Quit refused: {error:#}"));
                let _ = state.persist();
                eprintln!("syncjetty: Quit refused: {error:#}");
                Err(error)
            }
        }
    }
    pub(super) async fn invalidate_namespace(&self, account_id: &str) -> Result<()> {
        let mounted = self.0.mounts.lock().unwrap().get(account_id).map(|mount| (mount.session.notifier(), mount.namespace.clone()));
        let Some((notifier, namespace)) = mounted else { return Ok(()); };
        let invalidations = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Unknown account")?;
            let invalidations = namespace.lock().unwrap().take_invalidations(account.listings.iter().filter(|listing| listing.namespace_available())
                .flat_map(|listing| listing.entries.iter().filter(|entry| account.entry_hold(listing, entry).is_none() && !namespace::hidden(account, &entry.id)).map(|entry| (listing.folder_id.as_str(), entry))));
            invalidations
        };
        if invalidations.is_empty() { return Ok(()); }
        // Kernel invalidation can wait for an in-flight lookup: hold no state,
        // namespace or mount lock, and keep the async runtime available to FUSE.
        // Published, previously exposed parents stay namespace-readable before
        // this await, so their lookups never depend on discovery finishing.
        let result = tokio::task::spawn_blocking(move || {
            let error = invalidations.iter().find_map(|entry| notifier.inval_entry(entry.parent, std::ffi::OsStr::new(&entry.name)).err());
            if let Some(error) = error { return Err((invalidations, error)); }
            Ok(())
        }).await?;
        if let Err((invalidations, error)) = result {
            namespace.lock().unwrap().restore(invalidations);
            return Err(error.into());
        }
        Ok(())
    }

    pub(crate) async fn filesystem_listing(&self, account_id: &str, folder_id: &str) -> Result<Vec<Entry>> {
        let _work = self.admit_account_work(account_id)?;
        // FUSE consumes a complete namespace, unlike the UI's paginated metadata view.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(90);
        let mut retried = false;
        loop {
            anyhow::ensure!(tokio::time::Instant::now() < deadline, "Directory discovery timed out; retry when online");
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
            let listing = account.listings.iter().find(|l| l.folder_id == folder_id);
            if !listing.is_some_and(Listing::namespace_available) && account.work_offline {
                return Err(std::io::Error::from_raw_os_error(libc::ENETDOWN).into());
            }
            if !listing.is_some_and(Listing::namespace_available) && account.needs_reconnect { return Err(ProviderError::Unauthorized.into()); }
            if !listing.is_some_and(Listing::namespace_available) && account.listings.iter().any(|l| l.state == Discovery::Loading) {
                drop(state);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                continue;
            }
            let more = match listing {
                Some(listing) if listing.namespace_available() => {
                    return Ok(listing.entries.iter().filter(|entry| account.entry_hold(listing, entry).is_none() && !namespace::hidden(account, &entry.id)).cloned().collect());
                },
                Some(listing) if listing.state == Discovery::Loading => { drop(state); tokio::time::sleep(std::time::Duration::from_millis(10)).await; continue; }
                Some(listing) if matches!(listing.state, Discovery::Failed(_))
                    || (listing.state == Discovery::Partial && listing.next_page.is_none() && !listing.replay_pending) => {
                    anyhow::ensure!(!retried, "Directory discovery remains incomplete; no namespace can be safely exposed");
                    retried = true;
                    false
                },
                Some(listing) => listing.next_page.is_some() || listing.replay_pending,
                None => false,
            };
            if account.listings.iter().any(|l| l.state == Discovery::Loading) { drop(state); tokio::time::sleep(std::time::Duration::from_millis(10)).await; continue; }
            drop(state);
            self.command(Command::Browse { account_id: account_id.into(), folder_id: folder_id.into(), more }).await?;
        }
    }
    pub(crate) async fn filesystem_content(&self, account_id: &str, entry_id: &str) -> Result<fs::File, i32> {
        let _work = self.admit_account_work(account_id).map_err(|_| libc::EBUSY)?;
        let lock = self.0.content.lock().unwrap().entry((account_id.to_owned(), entry_id.to_owned())).or_default().clone();
        let _content = lock.lock().await;
        let result = self.download_content(account_id, entry_id).await.map(|(file, _)| file);
        match result {
            Ok(file) => {
                let mut state = self.0.state.lock().await;
                if state.snapshot.current_download_error.as_ref().is_some_and(|(account, entry, _)| account == account_id && entry == entry_id) {
                    let (_, _, notice) = state.snapshot.current_download_error.take().unwrap();
                    if state.snapshot.notice.as_ref() == Some(&notice) { state.snapshot.notice = None; }
                    let _ = state.persist();
                }
                Ok(file)
            },
            Err(error) => {
                let mut state = self.0.state.lock().await;
                if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id) {
                    if let Some(download) = account.downloads.iter_mut().find(|d| d.entry_id == entry_id) { download.state = ContentState::Failed(format!("{error:#}. Open again to retry.")); }
                    else {
                        let version = account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).find(|entry| entry.id == entry_id).and_then(|entry| entry.version.clone());
                        account.downloads.push(Download { entry_id: entry_id.into(), version, state: ContentState::Failed(format!("{error:#}. Open again to retry.")), completed_entry: None });
                    }
                }
                let notice = format!("Download failed: {error:#}. Open again to retry.");
                state.snapshot.current_download_error = Some((account_id.into(), entry_id.into(), notice.clone()));
                state.snapshot.notice = Some(notice);
                let _ = state.persist();
                Err(uploads::filesystem_errno(error))
            }
        }
    }
    pub(super) async fn download_content(&self, account_id: &str, entry_id: &str) -> Result<(fs::File, Option<(Entry, RemoteFile)>)> {
        if let Some(file) = self.local_content(account_id, entry_id).await? { return Ok((file, None)); }
        let (mut entry, mut remote_entry, cached, held) = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id && a.activated).context("Unknown activated account")?;
            let entry = account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).find(|entry| entry.id == entry_id).context("File not discovered in this account")?.clone();
            anyhow::ensure!(!entry.is_folder() && !entry.mime_type.starts_with("application/vnd.google-apps."), "Only ordinary file targets have downloadable contents");
            if let Some(listing) = account.listings.iter().find(|listing| listing.entries.iter().any(|entry| entry.id == entry_id)) {
                if let Some(reason) = account.entry_hold(listing, &entry) { bail!("{reason}"); }
            }
            anyhow::ensure!(entry.version.is_some(), "Refresh metadata before downloading versioned content");
            let cached = account.downloads.iter().any(|d| d.entry_id == entry_id && d.version == entry.version && matches!(d.state, ContentState::Cached { .. }));
            let mut remote_entry = entry.clone();
            remote_entry.id = remote_entry_id(account, &entry.id).context("File identity is still pending upload")?.to_owned();
            for parent in &mut remote_entry.parents {
                let id = remote_entry_id(account, parent).context("Parent identity is still pending upload")?;
                if id != parent.as_str() { *parent = id.to_owned(); }
            }
            let held = discovery::scope_held(account, entry_id);
            (entry, remote_entry, cached, held)
        };
        let key = cache::content_key(account_id, &entry);
        let complete = self.0.cache.join(&key);
        if cached {
            if let Ok(file) = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&complete) {
                if file.metadata()?.len() == entry.size.as_deref().context("Missing file size")?.parse::<u64>()? {
                    self.touch_cache(account_id, &complete).await?;
                    return Ok((file, None));
                }
            }
        }
        anyhow::ensure!(!held, "Entry scope is held; cloud contents withheld, accepted local work retained");
        self.network_available(account_id).await?;
        let credentials = self.write_credentials(account_id).await?;
        let current = self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, &remote_entry.id)).await?;
        self.require_my_drive_entry(account_id, &credentials, &current.entry).await?;
        {
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Account unavailable")?;
            let changed = entry != current.entry;
            if changed {
                discovery::apply_observations(account, vec![MetadataChange { id: current.entry.id.clone(), removed: false, entry: Some(current.entry.clone()) }], &HashSet::new());
                // Shortcut targets need not have a browsed parent listing; use
                // the same local-save reconciliation as ordinary discovery.
                let mut target = current.entry.clone();
                discovery::reconcile_observed_entry(account, &mut target);
                if let Some(known) = account.shortcut_targets.iter_mut().find(|known| known.id == entry_id) {
                    *known = target;
                }
            }
            entry = account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).find(|known| known.id == entry_id).context("File no longer discovered")?.clone();
            if let Some(listing) = account.listings.iter().find(|listing| listing.entries.iter().any(|known| known.id == entry_id)) {
                anyhow::ensure!(account.entry_hold(listing, &entry).is_none(), "Updated file name or access is held; contents withheld");
            }
            if changed { state.persist()?; }
        }
        // The open consumes this fresh version, not the version seen when the
        // directory was first browsed. Local saves still take precedence.
        if let Some(file) = self.local_content(account_id, entry_id).await? { return Ok((file, None)); }
        remote_entry = current.entry.clone();
        anyhow::ensure!(discovery::same_content(&entry, &remote_entry), "File changed locally during discovery; retry");
        let key = cache::content_key(account_id, &entry);
        let complete = self.0.cache.join(&key);
        let partial = self.0.cache.join(format!("{key}.partial"));
        let expected = entry.size.as_deref().context("Missing file size")?.parse::<u64>()?;
        let _reservation = self.reserve_space(account_id, entry_id, expected, true).await?;
        {
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Unknown account")?;
            let completed_entry = account.downloads.iter().find(|download| download.entry_id == entry_id).and_then(|download| download.completed_entry.clone().or_else(|| {
                matches!(download.state, ContentState::Cached { .. }).then(|| account.cached_entries.iter().find(|cached| cached.id == entry_id && cached.version == download.version).cloned()).flatten()
            }));
            account.downloads.retain(|d| d.entry_id != entry_id);
            account.downloads.push(Download { entry_id: entry_id.into(), version: entry.version.clone(), state: ContentState::Downloading, completed_entry });
            if !account.cached_entries.iter().any(|cached| cached.id == entry.id && cached.content_revision.as_ref().or(cached.version.as_ref()) == entry.content_revision.as_ref().or(entry.version.as_ref())) {
                account.cached_entries.push(entry.clone());
            }
            state.persist()?;
        }
        let _ = fs::remove_file(&partial);
        let result = async {
            self.provider_call(account_id, self.0.dependencies.drive.download(&credentials, &remote_entry, &partial)).await?;
            let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&partial)?;
            let bytes = file.metadata()?.len();
            anyhow::ensure!(bytes == entry.size.as_deref().context("Missing file size")?.parse::<u64>()?, "Incomplete download; no contents published");
            file.sync_all()?;
            fs::rename(&partial, &complete)?;
            fs::File::open(&self.0.cache)?.sync_all()?;
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Account unavailable")?;
            anyhow::ensure!(account.listings.iter().flat_map(|l| &l.entries).chain(&account.shortcut_targets).any(|known| known == &entry), "Metadata changed during download; retry");
            // unlink cannot identify which reader copied a file outside the mount.
            // A later reader must not authorize deletion of an earlier copy's counterpart.
            let completed_entry = account.downloads.iter().find(|download| download.entry_id == entry_id).and_then(|download| download.completed_entry.clone()).unwrap_or_else(|| entry.clone());
            account.downloads.retain(|d| d.entry_id != entry_id);
            account.downloads.push(Download { entry_id: entry_id.into(), version: entry.version.clone(), state: ContentState::Cached { bytes }, completed_entry: Some(completed_entry) });
            state.persist()?;
            drop(state);
            self.touch_cache(account_id, &complete).await?;
            // download verified this exact inspected version before and after the
            // transfer. Reuse its write baseline instead of another network call.
            let mut state = self.0.state.lock().await;
            if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id) {
                if account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).any(|known| known == &entry)
                    && remote_entry_id(account, entry_id) == Some(remote_entry.id.as_str())
                    && entry.parents.iter().zip(&remote_entry.parents).all(|(local, remote)| remote_entry_id(account, local) == Some(remote.as_str())) {
                    account.remote_files.retain(|known| known.entry.id != remote_entry.id);
                    account.remote_files.push(current.clone());
                    state.persist()?;
                }
            }
            Ok::<_, anyhow::Error>((file, Some((entry, current))))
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
    async fn desktop_access(&self, account_id: &str, entry_id: &str) -> Result<()> {
        let state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id && account.activated && matches!(account.mount, MountState::Mounted)).context("Mount this account before opening")?;
        anyhow::ensure!(!discovery::scope_held(account, entry_id), "Entry access is held; refresh this account before opening");
        anyhow::ensure!(!namespace::hidden(account, entry_id), "Entry is no longer available in this account");
        if let Some(reason) = account.shortcut_errors.get(entry_id) { bail!("{reason}"); }
        if let Some(listing) = account.listings.iter().find(|listing| listing.entries.iter().any(|entry| entry.id == entry_id)) {
            let entry = listing.entries.iter().find(|entry| entry.id == entry_id).unwrap();
            if let Some(reason) = account.entry_hold(listing, entry) { bail!("{reason}"); }
        }
        Ok(())
    }

    pub(super) async fn open_storage_default(&self, account_id: &str) -> Result<()> {
        // Serialize with mount/unmount so a queued open cannot target an exposed
        // backing directory after its streamed filesystem has been removed.
        let _lifecycle = self.0.lifecycle.lock().await;
        anyhow::ensure!(!self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine shutdown in progress");
        let path = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
            anyhow::ensure!(account.activated && matches!(account.mount, MountState::Mounted), "Mount this account before opening storage");
            account.mount_path.clone()
        };
        let expected = self.0.mounts.lock().unwrap().get(account_id).map(|mount| mount.root_identity).context("Account mount session is unavailable; remount this account")?;
        let checked_path = path.clone();
        let metadata = tokio::task::spawn_blocking(move || fs::symlink_metadata(checked_path)).await??;
        anyhow::ensure!(metadata.is_dir() && !metadata.file_type().is_symlink() && (metadata.dev(), metadata.ino()) == expected, "Account mount was removed or replaced; remount this account before opening storage");
        let mut child = Self::start_default_opener(&path)?;
        let storage_opens = self.0.mounts.lock().unwrap().get(account_id).context("Account mount session is unavailable")?.storage_opens.clone();
        storage_opens.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _handoff = StorageOpenGuard(storage_opens);
        drop(_lifecycle);
        anyhow::ensure!(child.wait().await?.success(), "The default application rejected the storage folder; configure xdg-utils and a default file manager");
        Ok(())
    }

    pub(super) async fn reveal_default(&self, account_id: &str, entry_id: &str) -> Result<()> {
        self.desktop_access(account_id, entry_id).await?;
        self.filesystem_entry(account_id, entry_id).await.map_err(std::io::Error::from_raw_os_error)?;
        let path = self.mounted_entry_path(account_id, entry_id).await?;
        let parent = path.parent().context("Entry has no containing mounted directory")?;
        self.open_mounted_path(account_id, parent).await
    }

    fn start_default_opener(path: &Path) -> Result<tokio::process::Child> {
        tokio::process::Command::new("xdg-open").arg(path).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().context("Install/configure xdg-utils and a default application")
    }

    async fn open_mounted_path(&self, account_id: &str, path: &Path) -> Result<()> {
        let _lifecycle = self.0.lifecycle.lock().await;
        anyhow::ensure!(!self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine shutdown in progress");
        let storage_opens = self.0.mounts.lock().unwrap().get(account_id).context("Account mount session is unavailable")?.storage_opens.clone();
        storage_opens.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let handoff = StorageOpenGuard(storage_opens);
        let mut child = Self::start_default_opener(path)?;
        drop(_lifecycle);
        match tokio::time::timeout(std::time::Duration::from_secs(2), child.wait()).await {
            Ok(status) => anyhow::ensure!(status?.success(), "The default application rejected the entry; configure xdg-utils and its MIME association"),
            Err(_) => { tokio::spawn(async move { let _handoff = handoff; let _ = child.wait().await; }); }
        }
        Ok(())
    }

    pub(super) fn open_default<'a>(&'a self, account_id: &'a str, entry_id: &'a str) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
        self.desktop_access(account_id, entry_id).await?;
        let entry = self.filesystem_entry(account_id, entry_id).await.map_err(std::io::Error::from_raw_os_error)?;
        if entry.is_shortcut() {
            let target = self.resolve_shortcut(account_id, entry_id).await?;
            if target.native_kind().is_some() { return self.open_native_document(account_id, &target.id).await; }
            anyhow::ensure!(target.is_folder() || !target.mime_type.starts_with("application/vnd.google-apps."), "Unsupported Google-native item; open it in Google Drive");
            if !target.is_folder() { self.filesystem_content(account_id, &target.id).await.map_err(std::io::Error::from_raw_os_error)?; }
            self.mounted_entry_path(account_id, entry_id).await?;
            let path = self.shortcut_link(account_id, entry_id).await?;
            return self.open_mounted_path(account_id, &path).await;
        }
        let native = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
            if let Some(listing) = account.listings.iter().find(|l| l.entries.iter().any(|e| e.id == entry_id)) {
                if let Some(reason) = account.entry_hold(listing, &entry) { bail!("{reason}"); }
            }
            entry.native_kind().is_some()
        };
        if native { return self.open_native_document(account_id, entry_id).await; }
        anyhow::ensure!(entry.is_folder() || !entry.mime_type.starts_with("application/vnd.google-apps."), "Unsupported Google-native item; open it in Google Drive");
        let path = self.mounted_entry_path(account_id, entry_id).await?;
        // Preflight through the same engine so errors are visible even when the desktop opener exits early.
        if !entry.is_folder() {
            self.filesystem_content(account_id, entry_id).await.map_err(|_| anyhow::anyhow!("Download failed; see per-file status"))?;
        }
        // Recheck the mounted namespace after any content fetch before dispatching externally.
        let current_path = self.mounted_entry_path(account_id, entry_id).await?;
        self.desktop_access(account_id, entry_id).await?;
        anyhow::ensure!(current_path == path, "Entry moved while opening; retry");
        self.open_mounted_path(account_id, &path).await
        })
    }
    pub(crate) async fn native_link_available(&self, account_id: &str, entry_id: &str) -> bool {
        let state = self.0.state.lock().await;
        state.snapshot.accounts.iter().filter(|a| a.identity.id == account_id && matches!(a.mount, MountState::Mounted))
            .any(|account| account.listings.iter().any(|listing| listing.entries.iter().any(|entry| entry.id == entry_id && entry.native_kind().is_some() && account.entry_hold(listing, entry).is_none())) || account.shortcut_targets.iter().any(|entry| entry.id == entry_id && entry.native_kind().is_some()))
    }
    async fn open_native_document(&self, account_id: &str, entry_id: &str) -> Result<()> {
        self.desktop_access(account_id, entry_id).await?;
        let expected = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id && matches!(a.mount, MountState::Mounted)).context("Mount this account before opening")?;
            anyhow::ensure!(!account.needs_reconnect, "Reconnect this account before opening Google documents");
            account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).find(|entry| entry.id == entry_id).context("Document not discovered in this account")?.clone()
        };
        let credentials = self.write_credentials(account_id).await?;
        let current = self.provider_call(account_id, self.0.dependencies.drive.native_document(&credentials, entry_id)).await.context("Google document unavailable; browser links do not provide offline editing")?;
        self.require_my_drive_entry(account_id, &credentials, &current).await?;
        anyhow::ensure!(current.id == expected.id && current.mime_type == expected.mime_type && current.parents == expected.parents && current.name == expected.name, "Document metadata changed; refresh before opening");
        anyhow::ensure!(self.native_link_available(account_id, entry_id).await, "Document or account mount changed while opening; retry");
        self.desktop_access(account_id, entry_id).await?;
        self.network_available(account_id).await?;
        let url = current.native_url().context("Unsupported native document")?;
        let mut child = tokio::process::Command::new("xdg-open").arg(url).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().context("Install xdg-utils and configure a browser")?;
        match tokio::time::timeout(std::time::Duration::from_secs(2), child.wait()).await {
            Ok(status) => anyhow::ensure!(status?.success(), "Browser rejected Google document"),
            Err(_) => { tokio::spawn(async move { let _ = child.wait().await; }); }
        }
        Ok(())
    }
    pub(super) fn open_native_path<'a>(&'a self, path: &'a Path) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
        anyhow::ensure!(path.is_absolute() && path.components().all(|c| matches!(c, Component::RootDir | Component::Normal(_))), "Browser link requires an absolute path without traversal");
        let (account_id, root, mount_path, relative) = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| matches!(a.mount, MountState::Mounted) && path.starts_with(&a.mount_path)).context("Path is not in an active Syncjetty mount")?;
            (account.identity.id.clone(), account.identity.root_id.clone(), account.mount_path.clone(), path.strip_prefix(&account.mount_path)?.to_path_buf())
        };
        let _account_work = self.admit_account_work(&account_id)?;
        let mut ancestor = mount_path.to_path_buf();
        while ancestor.parent().is_some() {
            anyhow::ensure!(!fs::symlink_metadata(&ancestor)?.file_type().is_symlink(), "Symbolic-link paths outside the streamed drive cannot open Google documents");
            ancestor.pop();
        }
        let metadata = fs::metadata(path)?;
        anyhow::ensure!(metadata.is_file() && metadata.dev() == fs::metadata(&mount_path)?.dev() && self.0.mounts.lock().unwrap().contains_key(&account_id), "Browser link is not an active mounted entry");
        let mut id = root.clone();
        let mut components = relative.components();
        while let Some(component) = components.next() {
            let Component::Normal(name) = component else { bail!("Invalid browser-link path"); };
            if name == std::ffi::OsStr::new(shortcuts::PORTAL_NAME) && id == root {
                let Some(Component::Normal(source)) = components.next() else { bail!("Missing shortcut identity"); };
                id = self.resolve_shortcut(&account_id, source.to_str().context("Invalid shortcut identity")?).await?.id;
            } else {
                let entries = self.filesystem_listing(&account_id, &id).await?;
                let entry = entries.iter().find(|entry| std::ffi::OsStr::new(entry.mount_name().as_ref()) == name).context("Browser-link path is stale or blocked; refresh metadata")?;
                id = if entry.is_shortcut() { self.resolve_shortcut(&account_id, &entry.id).await?.id } else { entry.id.clone() };
            }
        }
        let verified = fs::metadata(path)?;
        anyhow::ensure!(verified.dev() == metadata.dev() && verified.ino() == metadata.ino(), "Mounted browser link changed while opening; retry");
        self.open_native_document(&account_id, &id).await
        })
    }
}

#[cfg(test)]
mod cold_read_tests {
    use super::*;
    use async_trait::async_trait;
    use std::{io::Read, sync::atomic::{AtomicUsize, Ordering}};

    struct Vault;
    impl CredentialStore for Vault {
        fn load(&self, _: &str) -> Result<Credentials> { Ok(Credentials { access_token: "test".into(), refresh_token: "test".into() }) }
        fn save(&self, _: &str, _: &Credentials) -> Result<()> { Ok(()) }
        fn remove(&self, _: &str) -> Result<()> { unreachable!() }
    }

    #[derive(Default)]
    struct Cloud { transfers: AtomicUsize, listings: AtomicUsize, editable_inspections: AtomicUsize }
    fn entry(id: &str, version: &str) -> Entry {
        Entry { id: id.into(), name: id.into(), mime_type: if id == "root" { "application/vnd.google-apps.folder" } else { "text/plain" }.into(),
            parents: if id == "root" { vec![] } else { vec!["root".into()] }, size: Some(if version == "1" { "100" } else { "6" }.into()),
            version: Some(version.into()), content_revision: None, modified_time: None, access: None, shortcut: None }
    }
    #[async_trait]
    impl Drive for Cloud {
        async fn authorize(&self, _: CancellationToken) -> Result<(Identity, Credentials), ProviderError> {
            Ok((Identity { id: "account".into(), root_id: "root".into(), email: "test@example.test".into(), name: "Test".into() }, Vault.load("account").unwrap()))
        }
        async fn refresh(&self, c: &Credentials) -> Result<Credentials, ProviderError> { Ok(c.clone()) }
        async fn verify_scope(&self, _: &Credentials, folder: &str) -> Result<(), ProviderError> { assert_eq!(folder, "root"); Ok(()) }
        async fn list(&self, _: &Credentials, _: &str, _: Option<&str>) -> Result<Page, ProviderError> {
            self.listings.fetch_add(1, Ordering::SeqCst);
            Ok(Page { entries: vec![entry("file", "1"), entry("editable", "1")], next_page: None, incomplete: false })
        }
        async fn start_changes(&self, _: &Credentials) -> Result<String, ProviderError> { Ok("start".into()) }
        async fn changes(&self, _: &Credentials, _: &str) -> Result<ChangesPage, ProviderError> { Ok(ChangesPage { changes: vec![], next_page: None, new_start: Some("end".into()) }) }
        async fn inspect(&self, _: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
            let version = if id == "editable" && self.editable_inspections.fetch_add(1, Ordering::SeqCst) == 0 { "1" } else { "2" };
            Ok(RemoteFile { entry: entry(id, version), revision: format!("etag-{version}"), can_edit: true, can_add_children: id == "root" })
        }
        async fn download(&self, _: &Credentials, file: &Entry, path: &Path) -> Result<(), ProviderError> {
            assert_eq!(file.version.as_deref(), Some("2"), "cold read must use fresh metadata");
            self.transfers.fetch_add(1, Ordering::SeqCst);
            fs::write(path, b"latest").unwrap(); Ok(())
        }
    }

    #[tokio::test]
    async fn unpinned_cold_read_refreshes_metadata_and_retries_unverified_directory() {
        let temp = tempfile::tempdir().unwrap();
        let cloud = Arc::new(Cloud::default());
        let engine = Engine::open(&temp.path().join("state.sqlite"), Dependencies { drive: cloud.clone(), credentials: Arc::new(Vault) }).unwrap();
        engine.command(Command::Connect { reconnect: None }).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let snapshot = engine.command(Command::Snapshot).await.unwrap();
                if !snapshot.authorizing && !snapshot.accounts.is_empty() { break; }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        {
            let mut state = engine.0.state.lock().await;
            let account = &mut state.snapshot.accounts[0];
            account.activated = true;
            account.mount_path = temp.path().join("unused-mount");
            fs::create_dir(&account.mount_path).unwrap();
            let metadata = fs::metadata(&account.mount_path).unwrap();
            account.mount_identity = Some((metadata.dev(), metadata.ino()));
            state.persist().unwrap();
        }
        engine.command(Command::Browse { account_id: "account".into(), folder_id: "root".into(), more: false }).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let mut state = engine.0.state.lock().await;
                if state.snapshot.accounts.first().is_some_and(|account| !account.checking && !account.listings.is_empty() && account.listings.iter().all(|listing| listing.state == Discovery::Complete)) {
                    let listing = &mut state.snapshot.accounts[0].listings[0];
                    listing.state = Discovery::Failed("Temporary directory failure".into());
                    listing.namespace_verified = false;
                    state.persist().unwrap();
                    break;
                }
                drop(state);
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        let before = cloud.listings.load(Ordering::SeqCst);
        let entries = engine.filesystem_listing("account", "root").await.unwrap();
        assert_eq!(entries[0].version.as_deref(), Some("1"));
        assert!(cloud.listings.load(Ordering::SeqCst) > before, "failed unverified directory must retry online");
        for _ in 0..2 {
            let mut file = engine.filesystem_content("account", "file").await.unwrap();
            let mut bytes = Vec::new(); file.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, b"latest");
        }
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        assert!(snapshot.accounts[0].pins.is_empty());
        assert_eq!(cloud.transfers.load(Ordering::SeqCst), 1, "cached repeat opens must not transfer again");
        let mut writable = engine.filesystem_writable("account", "editable").await.unwrap();
        let mut bytes = Vec::new(); writable.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"latest");
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        let upload = snapshot.accounts[0].uploads.iter().find(|upload| upload.entry_id == "editable").unwrap();
        assert_eq!(upload.entry.version.as_deref(), Some("2"));
        assert_eq!(upload.baseline.as_ref().unwrap().revision, "etag-2", "saving freshly downloaded bytes must not manufacture a stale-baseline conflict");
        assert_eq!(cloud.editable_inspections.load(Ordering::SeqCst), 2);
        {
            let mut state = engine.0.state.lock().await;
            let account = &mut state.snapshot.accounts[0];
            discovery::apply_observations(account, vec![MetadataChange { id: "editable".into(), removed: false, entry: Some(entry("editable", "3")) }], &HashSet::new());
            state.persist().unwrap();
        }
        engine.filesystem_write("account", "editable", &writable, 0, b"edited", None).await.unwrap();
        let snapshot = engine.command(Command::Snapshot).await.unwrap();
        let upload = snapshot.accounts[0].uploads.iter().find(|upload| upload.entry_id == "editable").unwrap();
        assert_eq!(upload.baseline.as_ref().unwrap().revision, "etag-2", "later discovery cannot authorize overwriting bytes that were never downloaded");
        assert!(engine.shutdown().await);
    }
}
