use super::*;

pub(super) fn hidden(account: &Account, id: &str) -> bool {
    account.namespace_changes.iter().any(|change| change.entry_id == id && change.desired.is_none())
}

fn install(account: &mut Account, entry: &Entry) {
    for listing in &mut account.listings {
        if entry.parents.contains(&listing.folder_id) {
            merge_entries(&mut listing.entries, vec![entry.clone()]);
            listing.verified_names.insert(entry.id.clone(), entry.name.clone());
        } else { listing.entries.retain(|known| known.id != entry.id); }
        listing.refresh_namespace();
    }
}

fn remote_entry(account: &Account, entry: &Entry) -> Option<Entry> {
    let mut entry = entry.clone();
    entry.id = remote_entry_id(account, &entry.id)?.to_owned();
    for parent in &mut entry.parents { *parent = remote_entry_id(account, parent)?.to_owned(); }
    Some(entry)
}

fn same_review(left: &Entry, right: &Entry) -> bool {
    same_upload_metadata(left, right) && left.version == right.version && left.content_revision == right.content_revision
}

// Capabilities and resource versions may change without changing the state the
// user asked to organize/remove. Only a content checksum (not a fresh ETag)
// proves ordinary-file bytes unchanged; the mutation still uses the fresh tag.
fn same_intent_state(left: &Entry, right: &Entry) -> bool {
    same_upload_metadata(left, right)
        && (left.is_folder() || (left.is_shortcut() && left.shortcut == right.shortcut) || (left.content_revision.is_some() && right.content_revision.is_some() && discovery::same_content(left, right)))
}

fn protected(account: &Account, id: &str) -> bool {
    id == account.identity.root_id || id == SHARED_FOLDER_ID || id == SHARED_DRIVES_ROOT || id == shortcuts::PORTAL_ID
        || account.shared_drives.iter().any(|drive| drive.id == id)
        || account.listings.iter().find(|listing| listing.folder_id == SHARED_FOLDER_ID).is_some_and(|listing| listing.entries.iter().any(|entry| entry.id == id))
}

fn queue(account: &mut Account, entry: Entry, desired: Option<Entry>) {
    if let Some(change) = account.namespace_changes.iter_mut().find(|change| change.entry_id == entry.id) {
        change.desired = desired;
        change.error = None;
    } else {
        let baseline = remote_entry(account, &entry).and_then(|mapped| account.uploads.iter().find(|upload| upload.entry_id == entry.id).and_then(|upload| upload.baseline.as_ref())
            .filter(|baseline| desired.is_some() || discovery::same_content(&baseline.entry, &mapped)).cloned()
            .or_else(|| account.remote_files.iter().find(|remote| remote.entry.id == mapped.id && same_review(&remote.entry, &mapped)).cloned()));
        account.namespace_changes.push(PendingNamespace { entry_id: entry.id.clone(), original: entry, baseline, desired, error: None, attempted: false, observed: None });
    }
    let deleted = account.namespace_changes.iter().filter(|change| change.desired.is_none()).map(|change| change.entry_id.as_str()).collect::<HashSet<_>>();
    for listing in &mut account.listings { listing.entries.retain(|entry| !deleted.contains(entry.id.as_str())); listing.refresh_namespace(); }
}

impl Engine {
    pub(crate) async fn filesystem_rename(&self, account_id: &str, entry_id: &str, parent_id: &str, name: &str, replace: bool) -> Result<Entry, i32> {
        let _work = self.admit_account_work(account_id).map_err(|_| libc::EBUSY)?;
        if name.is_empty() || name == "." || name == ".." || name.len() > 255 || name.contains(['/', '\0']) { return Err(libc::EINVAL); }
        // Serialize intent with uploads and conflict resolutions, including uncertain requests.
        let locks = self.account_locks(account_id);
        let _sync = locks.sync.lock().await;
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id && account.activated).ok_or(libc::ENOENT)?;
        if protected(account, entry_id) || parent_id == SHARED_FOLDER_ID || parent_id == SHARED_DRIVES_ROOT { return Err(libc::EACCES); }
        if parent_id == shortcuts::PORTAL_ID || name == shortcuts::PORTAL_NAME { return Err(libc::EACCES); }
        if hidden(account, entry_id) { return Err(libc::ENOENT); }
        let entry = account.listings.iter().flat_map(|listing| &listing.entries).find(|entry| entry.id == entry_id).cloned().ok_or(libc::ENOENT)?;
        if shared_drives::containing_drive(account, entry_id).map(|drive| &drive.id) != shared_drives::containing_drive(account, parent_id).map(|drive| &drive.id) { return Err(libc::EXDEV); }
        if account.conflicts.iter().any(|conflict| conflict.entry_id == entry_id) { return Err(libc::EBUSY); }
        if entry.access.as_ref().is_some_and(|access| !access.can_edit) { return Err(libc::EACCES); }
        if name == "Shared with you" && parent_id == account.identity.root_id { return Err(libc::EACCES); }
        if parent_id == account.identity.root_id && name == shared_drives::shared_drives_basename(account) { return Err(libc::EACCES); }
        let listing = account.listings.iter().find(|listing| listing.folder_id == parent_id && listing.namespace_available()).ok_or(libc::ENETDOWN)?;
        if parent_id != account.identity.root_id {
            let parent = account.listings.iter().flat_map(|listing| &listing.entries).find(|entry| entry.id == parent_id).ok_or(libc::ENOENT)?;
            if !parent.is_folder() { return Err(libc::ENOTDIR); }
            if parent.access.as_ref().is_some_and(|access| !access.can_add_children) { return Err(libc::EACCES); }
        }
        if entry.is_folder() {
            let mut cursor = parent_id;
            let mut visited = HashSet::new();
            loop {
                if cursor == entry_id || !visited.insert(cursor) { return Err(libc::EINVAL); }
                match account.listings.iter().flat_map(|listing| &listing.entries).find(|entry| entry.id == cursor).and_then(|entry| entry.parents.first()) {
                    Some(parent) => cursor = parent,
                    None => break,
                }
            }
        }
        let destination = listing.entries.iter().find(|candidate| candidate.mount_name() == name && candidate.id != entry_id && !hidden(account, &candidate.id)).cloned();
        if let Some(destination) = &destination {
            if !replace { return Err(libc::EEXIST); }
            if entry.is_folder() != destination.is_folder() { return Err(if entry.is_folder() { libc::ENOTDIR } else { libc::EISDIR }); }
            if protected(account, &destination.id) { return Err(libc::EACCES); }
            if account.conflicts.iter().any(|conflict| conflict.entry_id == destination.id) { return Err(libc::EBUSY); }
            if destination.is_folder() && account.listings.iter().find(|listing| listing.folder_id == destination.id).is_none_or(|listing| !listing.namespace_available() || listing.entries.iter().any(|entry| !hidden(account, &entry.id))) { return Err(libc::ENOTEMPTY); }
        }
        let mut desired = entry.clone();
        desired.name = if let Some((suffix, _, _)) = entry.native_kind() { name.strip_suffix(&format!(".{suffix}")).ok_or(libc::EINVAL)?.to_owned() } else { name.into() };
        if desired.name.is_empty() { return Err(libc::EINVAL); }
        desired.parents = vec![parent_id.into()];
        if desired.name == entry.name && desired.parents == entry.parents { return Ok(entry); }
        if let Some(destination) = destination { queue(account, destination, None); }
        queue(account, entry, Some(desired.clone()));
        install(account, &desired);
        state.persist().map_err(|_| libc::EIO)?;
        Ok(desired)
    }

    pub(crate) async fn filesystem_delete(&self, account_id: &str, entry_id: &str) -> Result<(), i32> {
        let _work = self.admit_account_work(account_id).map_err(|_| libc::EBUSY)?;
        let locks = self.account_locks(account_id);
        let _sync = locks.sync.lock().await;
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id && account.activated).ok_or(libc::ENOENT)?;
        if protected(account, entry_id) { return Err(libc::EACCES); }
        if hidden(account, entry_id) { return Err(libc::ENOENT); }
        let mut entry = account.listings.iter().flat_map(|listing| &listing.entries).find(|entry| entry.id == entry_id).cloned().ok_or(libc::ENOENT)?;
        if account.conflicts.iter().any(|conflict| conflict.entry_id == entry_id) { return Err(libc::EBUSY); }
        if entry.is_folder() && account.listings.iter().find(|listing| listing.folder_id == entry_id).is_none_or(|listing| !listing.namespace_available() || listing.entries.iter().any(|entry| !hidden(account, &entry.id))) { return Err(libc::ENOTEMPTY); }
        // unlink also completes cross-filesystem moves. Never adopt a newer
        // discovery version than a copy already handed to a reader.
        if let Some(download) = account.downloads.iter().find(|download| download.entry_id == entry_id) {
            let copied = download.completed_entry.as_ref().or_else(|| {
                matches!(download.state, ContentState::Cached { .. }).then(|| account.cached_entries.iter().find(|cached| cached.id == entry_id && cached.version == download.version)).flatten()
            });
            if let Some(copied) = copied {
                if !discovery::same_content(copied, &entry) { entry = copied.clone(); }
            } else if matches!(download.state, ContentState::Cached { .. }) { return Err(libc::EBUSY); }
        }
        queue(account, entry, None);
        state.persist().map_err(|_| libc::EIO)?;
        Ok(())
    }

    pub(super) async fn sync_namespace(&self, account_id: &str) {
        let locks = self.account_locks(account_id);
        let Ok(_sync) = locks.sync.try_lock() else { return; };
        let ids = {
            let state = self.0.state.lock().await;
            let Some(account) = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id && !account.work_offline && !account.needs_reconnect) else { return; };
            account.namespace_changes.iter().map(|change| change.entry_id.clone()).collect::<Vec<_>>()
        };
        for id in ids {
            if self.0.stopping.load(std::sync::atomic::Ordering::SeqCst) { return; }
            if let Err(error) = self.namespace_one(account_id, &id).await {
                let mut state = self.0.state.lock().await;
                if let Some(change) = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).and_then(|account| account.namespace_changes.iter_mut().find(|change| change.entry_id == id)) {
                    change.error = Some(match error.downcast_ref::<ProviderError>() {
                        Some(ProviderError::PermissionDenied(_)) => format!("{error}. Ask the owner to restore the requested permission, then sync to revalidate and retry. Accepted intent remains pending; no substitute action is authorized."),
                        Some(ProviderError::NotFound) => "Drive identity or parent is missing or no longer visible. Restore access, then sync to revalidate; absence does not confirm deletion. Accepted intent remains pending.".into(),
                        _ => format!("{error:#}"),
                    });
                }
                state.snapshot.notice = Some(format!("Namespace work held: {error:#}"));
                let _ = state.persist();
            }
        }
    }

    async fn namespace_one(&self, account_id: &str, id: &str) -> Result<()> {
        let (change, original, desired, root, parents, local_only) = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Unknown account")?;
            let Some(change) = account.namespace_changes.iter().find(|change| change.entry_id == id) else { return Ok(()); };
            anyhow::ensure!(!account.conflicts.iter().any(|conflict| conflict.entry_id == id), "Pending namespace conflict requires explicit review");
            anyhow::ensure!(!discovery::scope_held(account, id) && !discovery::scope_held(account, &account.identity.root_id), "Storage scope unavailable or uncertain; content retained");
            for parent in change.original.parents.iter().chain(change.desired.iter().flat_map(|entry| &entry.parents)) {
                anyhow::ensure!(!discovery::scope_held(account, parent), "Parent scope unavailable or uncertain; content retained");
            }
            // A replacement may not move the source until the destination deletion has completed.
            if let Some(desired) = &change.desired {
                anyhow::ensure!(!account.namespace_changes.iter().any(|other| other.entry_id != id && other.desired.is_none() && other.original.name == desired.name && other.original.parents == desired.parents), "Replacement destination deletion is still pending");
            }
            if change.desired.is_none() && change.original.is_folder() {
                anyhow::ensure!(!account.namespace_changes.iter().any(|other| other.entry_id != id && other.original.parents.contains(&id.to_owned())), "Folder deletion waits for child operations");
            }
            let local = account.uploads.iter().find(|upload| upload.entry_id == id).is_some_and(|upload| upload.baseline.is_none() && upload.attempt_generation.is_none());
            let original = remote_entry(account, &change.original);
            let desired = if local { None } else { change.desired.as_ref().map(|entry| remote_entry(account, entry).context("Destination folder is still pending upload")).transpose()? };
            let parents = change.original.parents.iter().chain(change.desired.iter().flat_map(|entry| &entry.parents)).filter_map(|parent| remote_entry_id(account, parent).map(str::to_owned)).collect::<HashSet<_>>();
            (change.clone(), original, desired, account.identity.root_id.clone(), parents, local)
        };
        let recover_create = {
            let state = self.0.state.lock().await;
            state.snapshot.accounts.iter().find(|account| account.identity.id == account_id)
                .and_then(|account| account.uploads.iter().find(|upload| upload.entry_id == id))
                .is_some_and(|upload| upload.baseline.is_none() && upload.attempt_generation.is_some())
        };
        if recover_create {
            let upload = self.0.state.lock().await.snapshot.accounts.iter().find(|account| account.identity.id == account_id).and_then(|account| account.uploads.iter().find(|upload| upload.entry_id == id)).cloned().context("Missing create attempt")?;
            let credentials = self.write_credentials(account_id).await?;
            let remote_id = upload.remote_id.as_deref().context("Missing reserved identity")?;
            let remote = match self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, remote_id)).await {
                Ok(remote) => {
                    let mime_matches = remote.entry.mime_type == upload.entry.mime_type || (upload.entry.mime_type == "application/octet-stream" && !remote.entry.mime_type.is_empty() && !remote.entry.mime_type.starts_with("application/vnd.google-apps."));
                    anyhow::ensure!(remote.entry.name == upload.entry.name && mime_matches, "Uncertain create differs from attempted content; retained for review");
                    anyhow::ensure!(remote.entry.parents == original.as_ref().context("Missing attempted placement")?.parents, "Uncertain create placement changed; retained for review");
                    if !remote.entry.is_folder() {
                        let verification = self.working_path(account_id, &format!("{id}-namespace-verify"));
                        let _reservation = self.reserve_space(account_id, id, remote.entry.size.as_deref().context("Missing verification size")?.parse()?, false).await?;
                        self.provider_call(account_id, self.0.dependencies.drive.download(&credentials, &remote.entry, &verification)).await?;
                        let same = uploads::files_equal(&self.working_path(account_id, &format!("{id}-upload-{}", upload.attempt_generation.unwrap())), &verification)?;
                        fs::remove_file(verification)?;
                        anyhow::ensure!(same, "Uncertain create contents changed; retained for review");
                    }
                    Some(remote)
                },
                Err(ProviderError::NotFound) => anyhow::bail!("Uncertain create identity missing or inaccessible; local contents and attempted identity retained"),
                Err(error) => return Err(error.into()),
            };
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
            let pending = account.uploads.iter_mut().find(|upload| upload.entry_id == id).context("Missing create attempt")?;
            pending.baseline = remote.clone(); pending.attempt_generation = None;
            if let Some(remote) = &remote { pending.entry.mime_type = remote.entry.mime_type.clone(); }
            if let Some(change) = account.namespace_changes.iter_mut().find(|change| change.entry_id == id) {
                if let (Some(desired), Some(remote)) = (&mut change.desired, &remote) {
                    *desired = Entry { id: desired.id.clone(), name: desired.name.clone(), parents: desired.parents.clone(), ..remote.entry.clone() };
                }
                change.baseline = remote;
            }
            state.persist()?;
            return Ok(());
        }
        if local_only {
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
            if let Some(desired) = &change.desired {
                let upload = account.uploads.iter_mut().find(|upload| upload.entry_id == id).context("Missing local upload")?;
                upload.entry = desired.clone(); upload.parent_id = desired.parents[0].clone();
                account.namespace_changes.retain(|change| change.entry_id != id);
            } else { finish_delete(account, id); }
            state.persist()?;
            drop(state);
            self.finish_remote_deletions(account_id).await?;
            return Ok(());
        }
        let original = original.context("Remote identity is not yet available")?;
        let credentials = self.write_credentials(account_id).await?;
        self.provider_call(account_id, self.0.dependencies.drive.verify_scope(&credentials, &root)).await?;
        for parent in &parents { self.provider_call(account_id, self.0.dependencies.drive.verify_scope(&credentials, parent)).await?; }
        let current = self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, &original.id)).await?;
        // Permission-only changes are recoverable without an overwrite choice.
        // Changed bytes/placement, or missing content evidence, still conflict.
        let baseline = change.baseline.as_ref().map_or(&original, |baseline| &baseline.entry);
        let baseline_matches = change.baseline.as_ref().map_or_else(|| same_review(&current.entry, &original), |baseline| current.revision == baseline.revision && same_review(&current.entry, &baseline.entry))
            || same_intent_state(&current.entry, baseline);
        let completed = change.attempted && desired.as_ref().is_some_and(|desired| current.entry.id == desired.id && current.entry.name == desired.name && current.entry.parents == desired.parents && discovery::same_content(&current.entry, &original));
        if !baseline_matches && !completed {
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
            let pending = account.namespace_changes.iter_mut().find(|change| change.entry_id == id).context("Missing intent")?;
            pending.observed = Some(current);
            if !account.conflicts.iter().any(|conflict| conflict.entry_id == id) { account.conflicts.push(PendingConflict { entry_id: id.into(), reason: if change.desired.is_none() { "Local deletion versus Drive edit or concurrent move; explicitly choose Delete both or Keep edited file on both" } else { "Local namespace change versus Drive edit or placement change; choose the current Drive state or explicitly confirm local intent" }.into(), review: None, journal: None, deletion_review: None, deletion_journal: None }); }
            state.persist()?;
            anyhow::bail!("Drive changed since the local operation; pending conflict preserves remote content");
        }
        anyhow::ensure!(desired.is_some() || !current.entry.is_folder(), "Folder deletion held: Drive cannot atomically guarantee emptiness; restoring permissions does not authorize recursive deletion. Remote completion is unconfirmed.");
        let result = if completed { Some(current) } else {
            if let Some(desired) = &desired {
                if desired.parents != current.entry.parents {
                    let parent = &desired.parents[0];
                    let target = self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, parent)).await?;
                    if !target.entry.is_folder() { return Err(ProviderError::Conflict.into()); }
                    if !target.can_add_children { return Err(ProviderError::PermissionDenied("Destination folder no longer permits moves. Ask its owner to restore add permission, then sync to revalidate and retry; the requested move remains pending.".into()).into()); }
                }
            }
            {
                let mut state = self.0.state.lock().await;
                let pending = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).and_then(|account| account.namespace_changes.iter_mut().find(|change| change.entry_id == id)).context("Missing intent")?;
                pending.baseline = Some(current.clone()); pending.attempted = true;
                state.persist()?;
            }
            self.provider_call(account_id, self.0.dependencies.drive.mutate_namespace(&credentials, &current, desired.as_ref())).await?
        };
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
        if let Some(remote) = result {
            let desired = change.desired.as_ref().context("Provider returned content for deletion")?;
            anyhow::ensure!(remote.entry.id == original.id && remote.entry.name == desired.name && remote.entry.parents == desired.parents.iter().map(|parent| remote_entry_id(account, parent).unwrap_or(parent).to_owned()).collect::<Vec<_>>(), "Provider returned an unexpected namespace result");
            let mut entry = remote.entry.clone(); entry.id = id.into(); entry.parents = desired.parents.clone();
            install(account, &entry);
            if let Some(upload) = account.uploads.iter_mut().find(|upload| upload.entry_id == id) { upload.entry.name = entry.name.clone(); upload.entry.parents = entry.parents.clone(); upload.parent_id = entry.parents[0].clone(); upload.baseline = Some(remote.clone()); }
            account.remote_files.retain(|known| known.entry.id != remote.entry.id); account.remote_files.push(remote);
            account.namespace_changes.retain(|change| change.entry_id != id);
        } else {
            anyhow::ensure!(change.desired.is_none(), "Provider omitted renamed identity");
            finish_delete(account, id);
        }
        state.persist()?;
        drop(state);
        self.finish_remote_deletions(account_id).await?;
        Ok(())
    }

    pub(super) async fn resolve_namespace(&self, account_id: &str, id: &str, local: Entry, remote: RemoteFile, keep_local: bool) -> Result<()> {
        let locks = self.account_locks(account_id);
        let _sync = locks.sync.lock().await;
        let credentials = self.write_credentials(account_id).await?;
        let current = self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, &remote.entry.id)).await?;
        if current != remote {
            let mut state = self.0.state.lock().await;
            if let Some(change) = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).and_then(|account| account.namespace_changes.iter_mut().find(|change| change.entry_id == id)) { change.observed = Some(current); }
            state.persist()?;
            anyhow::bail!("Drive changed since review; review the refreshed pending conflict");
        }
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
        let index = account.namespace_changes.iter().position(|change| change.entry_id == id).context("No pending namespace intent")?;
        anyhow::ensure!(account.namespace_changes[index].desired.is_some(), "Deletion-versus-edit requires a current deletion review and explicit Delete both or Keep edited choice");
        anyhow::ensure!(account.namespace_changes[index].desired.as_ref() == Some(&local), "Review expired: local namespace changed since review; refresh and choose again");
        anyhow::ensure!(account.namespace_changes[index].observed.as_ref() == Some(&remote), "Review the current namespace conflict first");
        if keep_local {
            let pending = &mut account.namespace_changes[index];
            pending.baseline = Some(current); pending.observed = None; pending.error = None; pending.attempted = false;
        } else {
            let mut entry = current.entry.clone(); entry.id = id.into();
            for parent in &mut entry.parents { *parent = mount_entry_id(account, parent).to_owned(); }
            install(account, &entry);
            account.namespace_changes.remove(index);
        }
        account.conflicts.retain(|conflict| conflict.entry_id != id);
        state.persist()?;
        drop(state);
        drop(_sync);
        self.invalidate_namespace(account_id).await?;
        Ok(())
    }
}

pub(super) fn finish_delete(account: &mut Account, id: &str) {
    if let Some(change) = account.namespace_changes.iter().find(|change| change.entry_id == id) {
        if !account.pending_deletions.contains(&change.original) { account.pending_deletions.push(change.original.clone()); }
    }
    for entry in account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.cached_entries).filter(|entry| entry.id == id) {
        if !account.pending_deletions.contains(entry) { account.pending_deletions.push(entry.clone()); }
    }
    if let Some(upload) = account.uploads.iter().find(|upload| upload.entry_id == id) {
        if !account.pending_deletions.contains(&upload.entry) { account.pending_deletions.push(upload.entry.clone()); }
    }
    for listing in &mut account.listings { listing.entries.retain(|entry| entry.id != id); listing.refresh_namespace(); }
    account.listings.retain(|listing| listing.folder_id != id);
    account.uploads.retain(|upload| upload.entry_id != id);
    account.downloads.retain(|download| download.entry_id != id);
    account.namespace_changes.retain(|change| change.entry_id != id);
    account.change_scopes.remove(id);
    account.remote_files.retain(|remote| remote.entry.id != id);
    account.pinned_shortcuts.retain(|shortcut| shortcut != id);
    account.pins.retain(|pin| pin.entry_id != id);
    account.shortcut_errors.remove(id);
}
