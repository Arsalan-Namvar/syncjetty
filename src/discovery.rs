use super::*;

pub(super) fn shared_section(root: &str) -> Entry {
    Entry { shortcut: None, id: SHARED_FOLDER_ID.into(), name: "Shared with you".into(), mime_type: "application/vnd.google-apps.folder".into(), parents: vec![root.into()], modified_time: None, size: None, version: None, content_revision: None, access: None }
}

pub(super) fn in_shared_scope(account: &Account, id: &str) -> bool {
    account.shortcut_targets.iter().filter(|entry| entry.is_folder()).any(|entry| entry.id == id || affected_entries(account, &entry.id).contains(id))
        || id == SHARED_FOLDER_ID || account.listings.iter().find(|listing| listing.folder_id == SHARED_FOLDER_ID)
            .is_some_and(|listing| listing.entries.iter().any(|entry| affected_entries(account, &entry.id).contains(id)))
}

// Checksums identify bytes; Drive's version/ETag also changes for names and permissions.
pub(super) fn same_content(left: &Entry, right: &Entry) -> bool {
    left.mime_type == right.mime_type && left.size == right.size && left.shortcut == right.shortcut
        && match (&left.content_revision, &right.content_revision) {
            (Some(left), Some(right)) => left == right,
            _ => left.version == right.version,
        }
}

fn hold_conflict(account: &mut Account, id: &str, reason: &str) {
    if !account.conflicts.iter().any(|conflict| conflict.entry_id == id) {
        account.conflicts.push(PendingConflict { entry_id: id.into(), reason: reason.into(), review: None, journal: None, deletion_review: None, deletion_journal: None });
    }
    if reason.contains("deletion versus") || reason.contains("move outside") {
        if let Some(conflict) = account.conflicts.iter_mut().find(|conflict| conflict.entry_id == id) { conflict.reason = reason.into(); conflict.review = None; }
    }
}

pub(super) fn reconcile_observed_entry(account: &mut Account, entry: &mut Entry) {
    // A reserved restoration belongs to its existing mounted identity until
    // resolution completes. Discovery must not expose a writable second alias.
    if let Some(conflict) = account.conflicts.iter().find(|conflict| conflict.deletion_journal.as_ref().is_some_and(|journal| journal.destination.id == entry.id && journal.destination.id != journal.original.remote.file.entry.id)) {
        if let Some(upload) = account.uploads.iter().find(|upload| upload.entry_id == conflict.entry_id) {
            *entry = upload.entry.clone();
            return;
        }
    }
    let local_id = mount_entry_id(account, &entry.id).to_owned();
    if let Some(change) = account.namespace_changes.iter().find(|change| change.entry_id == local_id) {
        *entry = change.desired.as_ref().unwrap_or(&change.original).clone();
        return;
    }
    if let Some(index) = account.uploads.iter().position(|upload| upload.remote_id.as_deref() == Some(&entry.id)) {
        let upload = &account.uploads[index];
        if account.conflicts.iter().any(|conflict| conflict.entry_id == upload.entry_id) {
            *entry = upload.entry.clone();
            return;
        }
        if !matches!(upload.state, UploadState::Uploaded) {
            if upload.baseline.as_ref().is_some_and(|baseline| baseline.entry.content_revision.is_some() && !same_content(&baseline.entry, entry)) {
                let id = upload.entry_id.clone();
                hold_conflict(account, &id, "Both local and Drive contents changed; local upload retained for review");
            } else if upload.baseline.as_ref().is_some_and(|baseline| same_content(&baseline.entry, entry)) {
                let upload = &mut account.uploads[index];
                // The local operation changes bytes, not placement. Preserve independent remote organization.
                upload.entry.name = entry.name.clone();
                upload.entry.parents = entry.parents.clone();
                upload.parent_id = entry.parents.first().cloned().unwrap_or_else(|| upload.parent_id.clone());
            }
            account.uploads[index].entry.access = entry.access.clone();
            *entry = account.uploads[index].entry.clone();
        } else {
            entry.id = upload.entry_id.clone();
        }
    }
    let id = mount_entry_id(account, &entry.id);
    if id != entry.id { entry.id = id.to_owned(); }
    for parent in &mut entry.parents {
        let id = mount_entry_id(account, parent);
        if id != parent.as_str() { *parent = id.to_owned(); }
    }
}

fn affected_entries(account: &Account, id: &str) -> HashSet<String> {
    // Build adjacency once instead of rescanning every entry at every depth.
    // Include both observed listing membership and explicit parents: incomplete
    // inventories and pending moves must retain their conservative scope.
    let mut children: HashMap<&str, Vec<&str>> = HashMap::new();
    for listing in &account.listings {
        for entry in &listing.entries {
            children.entry(&listing.folder_id).or_default().push(&entry.id);
            for parent in &entry.parents {
                if parent != &listing.folder_id { children.entry(parent).or_default().push(&entry.id); }
            }
        }
    }
    let mut affected = HashSet::from([id.to_owned()]);
    let mut pending = vec![id];
    while let Some(parent) = pending.pop() {
        if let Some(descendants) = children.get(parent) {
            for &child in descendants {
                if affected.insert(child.to_owned()) { pending.push(child); }
            }
        }
    }
    affected
}

pub(crate) fn scope_held(account: &Account, id: &str) -> bool {
    if shared_drives::containing_drive(account, id).is_some_and(|drive| !drive.available || account.shared_drive_error.is_some()) { return true; }
    let held = account.discovery_holds.keys().map(|held| mount_entry_id(account, held))
        .chain(account.listings.iter().filter(|listing| listing.incomplete).map(|listing| listing.folder_id.as_str()))
        .collect::<HashSet<_>>();
    if held.is_empty() { return false; }
    // Follow the same membership/parent edges as affected_entries in reverse,
    // once per lookup rather than rebuilding the graph for every held root.
    let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
    for listing in &account.listings {
        for entry in &listing.entries {
            let ancestors = parents.entry(&entry.id).or_default();
            ancestors.push(&listing.folder_id);
            ancestors.extend(entry.parents.iter().filter(|parent| *parent != &listing.folder_id).map(String::as_str));
        }
    }
    let mut pending = vec![id];
    let mut visited = HashSet::new();
    while let Some(entry) = pending.pop() {
        if !visited.insert(entry) { continue; }
        if held.contains(entry) { return true; }
        if let Some(ancestors) = parents.get(entry) { pending.extend(ancestors.iter().copied()); }
    }
    false
}

fn remove_observed_entry(account: &mut Account, id: &str, reason: &str) {
    if account.namespace_changes.iter().any(|change| change.entry_id == id && change.desired.is_none()) {
        hold_conflict(account, id, reason);
        return;
    }
    if account.namespace_changes.iter().any(|change| affected_entries(account, id).contains(&change.entry_id)) {
        account.discovery_holds.insert(id.into(), "Remote disappearance overlaps pending local namespace work; current access/state must be confirmed".into());
        return;
    }
    let affected = affected_entries(account, id);
    let pending = account.uploads.iter().filter(|upload| affected.contains(&upload.entry_id)
        && !matches!(upload.state, UploadState::Uploaded)).map(|upload| upload.entry_id.clone()).collect::<Vec<_>>();
    if !pending.is_empty() {
        for id in pending { hold_conflict(account, &id, reason); }
        return;
    }
    for cached in &account.cached_entries {
        if affected.contains(&cached.id) && !account.pending_deletions.contains(cached) {
            account.pending_deletions.push(cached.clone());
        }
    }
    for listing in &mut account.listings {
        for entry in &listing.entries {
            if affected.contains(&entry.id) && !account.pending_deletions.contains(entry) {
                account.pending_deletions.push(entry.clone());
            }
        }
        listing.entries.retain(|entry| !affected.contains(&entry.id));
    }
    account.listings.retain(|listing| !affected.contains(&listing.folder_id));
    account.change_scopes.retain(|folder, _| !affected.contains(folder));
    account.downloads.retain(|download| !affected.contains(&download.entry_id));
    let remote_ids = account.uploads.iter().filter(|upload| affected.contains(&upload.entry_id)).filter_map(|upload| upload.remote_id.clone()).collect::<HashSet<_>>();
    account.remote_files.retain(|remote| !affected.contains(&remote.entry.id) && !remote_ids.contains(&remote.entry.id));
    account.uploads.retain(|upload| !affected.contains(&upload.entry_id));
}

pub(super) fn apply_observations(account: &mut Account, changes: Vec<MetadataChange>, outside: &HashSet<String>) {
    // An idle changes page cannot alter namespace or local deletion visibility.
    // Avoid rebuilding every folder's name indexes on each idle poll.
    if changes.is_empty() { return; }
    // A membership event anywhere in a page invalidates destructive authority
    // for its whole scope, even when file events precede it in provider order.
    for change in &changes {
        if change.removed && account.shared_drives.iter().any(|drive| drive.id == change.id) {
            account.discovery_holds.insert(change.id.clone(), "Shared Drive root unavailable or membership changed; local data retained".into());
        }
    }
    for change in changes {
        let id = mount_entry_id(account, &change.id).to_owned();
        let known = account.listings.iter().any(|listing| listing.folder_id == id || listing.entries.iter().any(|entry| entry.id == id));
        if change.removed {
            if account.listings.iter().any(|listing| listing.incomplete && (listing.folder_id == id || affected_entries(account, &listing.folder_id).contains(&id))) || shared_drives::containing_drive(account, &id).is_some_and(|drive| !drive.available || account.shared_drive_error.is_some()) {
                account.discovery_holds.insert(id, "Incomplete or unavailable inventory cannot confirm destructive changes; retry complete discovery".into());
                continue;
            }
            if id == account.identity.root_id || account.shared_drives.iter().any(|drive| drive.id == id) {
                account.discovery_holds.insert(id, "Storage root disappeared or access was lost; data retained, reconnect or restore access".into());
            } else if known {
                if change.entry.is_some() {
                    account.discovery_holds.remove(&id);
                    if !scope_held(account, &id) {
                        remove_observed_entry(account, &id, "Drive deletion versus local edit; pending upload retained for explicit review");
                    }
                } else {
                    account.discovery_holds.insert(id, "Drive removal is ambiguous (deletion or lost access); data retained until current state is confirmed".into());
                }
            }
            continue;
        }
        let Some(mut entry) = change.entry else { continue; };
        if id == account.identity.root_id || account.shared_drives.iter().any(|drive| drive.id == id) { continue; }
        if entry.is_shared_root() && !account.listings.iter().any(|listing| listing.folder_id == SHARED_FOLDER_ID) {
            account.listings.push(Listing { folder_id: SHARED_FOLDER_ID.into(), entries: vec![], state: Discovery::NotStarted, next_page: None, last_success: None, incomplete: false, change_cursor: None, retry_cursor: None, replay_pending: false, namespace_verified: false, duplicate_names: Default::default(), verified_names: Default::default(), represented_collisions: Default::default() });
        }
        if !account.listings.iter().any(|listing| listing.folder_id == id && listing.incomplete) {
            account.discovery_holds.remove(&id);
        }
        let previous = account.listings.iter().flat_map(|listing| &listing.entries).find(|entry| entry.id == id).cloned();
        if let Some(previous) = &previous {
            if same_content(previous, &entry) {
                for download in account.downloads.iter_mut().filter(|download| download.entry_id == id) {
                    for cached in account.cached_entries.iter_mut().filter(|cached| cached.id == id && cached.version == download.version) {
                        cached.version = entry.version.clone();
                    }
                    download.version = entry.version.clone();
                }
            }
        }
        // Only identities reachable from this account's streamed root enter its namespace.
        let in_scope = entry.is_shared_root() || entry.parents.iter().any(|parent| {
            let local = mount_entry_id(account, parent);
            local == account.identity.root_id || account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).any(|entry| entry.id == local && entry.is_folder())
        });
        if !in_scope {
            if let Some(upload) = account.uploads.iter().find(|upload| upload.entry_id == id && !matches!(upload.state, UploadState::Uploaded)
                && upload.baseline.as_ref().is_some_and(|baseline| baseline.entry.content_revision.is_none() && !same_upload_metadata(&baseline.entry, &entry))) {
                let id = upload.entry_id.clone();
                hold_conflict(account, &id, "Drive placement changed without a verifiable content baseline; pending local edit retained for review");
            }
            if known && outside.contains(&id) && !scope_held(account, &id) {
                remove_observed_entry(account, &id, "Drive move outside streamed scope versus local edit; pending upload retained for review");
            } else if known {
                account.discovery_holds.insert(id, "Drive placement is uncertain; local data retained until ancestry is accessible".into());
            }
            continue;
        }
        reconcile_observed_entry(account, &mut entry);
        // A moved item disappears from the old parent without changing identity.
        for listing in &mut account.listings {
            if entry.parents.contains(&listing.folder_id) || (listing.folder_id == SHARED_FOLDER_ID && entry.is_shared_root()) {
                merge_entries(&mut listing.entries, vec![entry.clone()]);
            } else {
                listing.entries.retain(|known| known.id != entry.id);
            }
        }
    }
    let deleted = account.namespace_changes.iter().filter(|change| change.desired.is_none()).map(|change| change.entry_id.as_str()).collect::<HashSet<_>>();
    for listing in &mut account.listings { listing.entries.retain(|entry| !deleted.contains(entry.id.as_str())); }
    for listing in &mut account.listings { listing.refresh_namespace(); }
}

impl Engine {
    pub(super) async fn resolve_change_ancestry(&self, account_id: &str, credentials: &Credentials, changes: Vec<MetadataChange>) -> Result<(Vec<MetadataChange>, HashSet<String>), ProviderError> {
        let (root, mut known) = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).ok_or(ProviderError::InvalidResponse)?;
            (account.identity.root_id.clone(), account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets).filter(|entry| entry.is_folder()).map(|entry| remote_entry_id(account, &entry.id).unwrap_or(&entry.id).to_owned()).collect::<HashSet<_>>())
        };
        known.insert(root);
        {
            let state = self.0.state.lock().await;
            if let Some(account) = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id) {
                known.extend(account.shared_drives.iter().map(|drive| drive.id.clone()));
            }
        }
        let mut resolved = Vec::new();
        let mut outside = HashSet::new();
        for change in changes {
            if !change.removed {
                if let Some(entry) = &change.entry {
                    let mut parents = entry.parents.clone();
                    let mut ancestors = Vec::new();
                    let mut visited = HashSet::new();
                    let mut accessible = true;
                    let mut connected = false;
                    if entry.is_shared_root() { connected = true; parents.clear(); }
                    while let Some(parent) = parents.pop() {
                        if known.contains(&parent) { connected = true; continue; }
                        if !visited.insert(parent.clone()) { accessible = false; break; }
                        match self.provider_call(account_id, self.0.dependencies.drive.inspect(credentials, &parent)).await {
                            Ok(remote) if remote.entry.id == parent && remote.entry.is_folder() => {
                                parents.extend(remote.entry.parents.iter().cloned());
                                ancestors.push(remote.entry);
                                if ancestors.last().is_some_and(Entry::is_shared_root) { connected = true; parents.clear(); }
                            }
                            Err(error @ (ProviderError::Unauthorized | ProviderError::Unavailable)) => return Err(error),
                            _ => { accessible = false; break; }
                        }
                    }
                    if connected && accessible {
                        for ancestor in ancestors.into_iter().rev() {
                            known.insert(ancestor.id.clone());
                            resolved.push(MetadataChange { id: ancestor.id.clone(), entry: Some(ancestor), removed: false });
                        }
                        if entry.is_folder() { known.insert(entry.id.clone()); }
                    } else if accessible {
                        outside.insert(change.id.clone());
                    }
                }
            }
            resolved.push(change);
        }
        Ok((resolved, outside))
    }

    pub(super) async fn finish_remote_deletions(&self, account_id: &str) -> Result<()> {
        loop {
            let entry = self.0.state.lock().await.snapshot.accounts.iter().find(|account| account.identity.id == account_id)
                .and_then(|account| account.pending_deletions.first()).cloned();
            let Some(entry) = entry else { return Ok(()); };
            let lock = self.0.content.lock().unwrap().entry((account_id.into(), entry.id.clone())).or_default().clone();
            let _guard = lock.lock().await;
            let token = entry.content_revision.as_ref().or(entry.version.as_ref());
            let key = format!("{:x}", sha2::Sha256::digest(serde_json::to_vec(&(account_id, &entry.id, token))?));
            for path in [self.0.cache.join(&key), self.0.cache.join(format!("{key}.partial")), self.working_path(account_id, &entry.id)] {
                match fs::remove_file(path) {
                    Ok(()) => {},
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                    Err(error) => return Err(error.into()),
                }
            }
            fs::File::open(&self.0.cache)?.sync_all()?;
            let mut state = self.0.state.lock().await;
            if let Some(account) = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id) {
                account.pending_deletions.retain(|pending| pending != &entry);
                account.cached_entries.retain(|cached| cached != &entry);
            }
            state.persist()?;
        }
    }

    pub(super) async fn poll_discovery(&self, account_id: &str) -> Result<()> {
        self.network_available(account_id).await?;
        self.finish_remote_deletions(account_id).await?;
        self.refresh_shared_drives(account_id).await;
        let mut visited = HashSet::new();
        loop {
            let next = {
                let state = self.0.state.lock().await;
                let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id && account.activated).context("Unknown activated account")?;
                anyhow::ensure!(!account.listings.iter().any(|listing| listing.state == Discovery::Loading), "Account discovery is already loading; retry after it completes");
                [account.identity.root_id.as_str(), SHARED_FOLDER_ID].into_iter().chain(account.listings.iter().flat_map(|listing| &listing.entries).chain(account.shortcut_targets.iter().filter(|target| account.listings.iter().any(|listing| listing.folder_id == target.id))).filter(|entry| entry.is_folder()).map(|entry| entry.id.as_str()))
                    .find(|id| *id != SHARED_DRIVES_ROOT && !visited.contains(*id) && remote_entry_id(account, id).is_some()
                        && !shared_drives::containing_drive(account, id).is_some_and(|drive| !drive.available)
                        // Do not consume a page the browser/IPC consumer owns.
                        // Explicit Sync now can finish an interrupted inventory.
                        && (!BACKGROUND_WORK.try_with(|background| *background).unwrap_or(false)
                            || account.listings.iter().find(|listing| listing.folder_id == *id).is_none_or(|listing| listing.next_page.is_none())))
                    .map(str::to_owned)
            };
            let Some(folder) = next else {
                let state = self.0.state.lock().await;
                let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Account unavailable")?;
                anyhow::ensure!(!account.work_offline, "Work offline is enabled; no complete online check was performed");
                anyhow::ensure!(!account.needs_reconnect, "Reconnect this account in the browser");
                if let Some(error) = &account.shared_drive_error { bail!("Shared Drive check failed: {error}"); }
                if let Some(drive) = account.shared_drives.iter().find(|drive| !drive.available || drive.error.is_some()) {
                    bail!("Shared Drive {} unavailable or held: {}", drive.name, drive.error.as_deref().unwrap_or("Restore membership/access, then retry"));
                }
                if let Some(listing) = account.listings.iter().find(|listing| listing.state != Discovery::Complete || listing.incomplete) {
                    bail!("Folder {} check incomplete: {:?}", listing.folder_id, listing.state);
                }
                return Ok(());
            };
            visited.insert(folder.clone());
            let more = {
                let state = self.0.state.lock().await;
                state.snapshot.accounts.iter().find(|account| account.identity.id == account_id)
                    .and_then(|account| account.listings.iter().find(|listing| listing.folder_id == folder))
                    .is_some_and(|listing| listing.next_page.is_some() || listing.replay_pending)
            };
            self.command(Command::Browse { account_id: account_id.into(), folder_id: folder.clone(), more }).await?;
            loop {
                anyhow::ensure!(!self.0.stopping.load(std::sync::atomic::Ordering::SeqCst), "Engine shutdown interrupted check");
                let state = self.0.state.lock().await;
                let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Account unavailable")?;
                anyhow::ensure!(!account.work_offline, "Work offline is enabled; check interrupted");
                anyhow::ensure!(!account.needs_reconnect, "Reconnect this account in the browser");
                let listing = account.listings.iter().find(|listing| listing.folder_id == folder).context("Folder unavailable")?;
                if listing.state == Discovery::Loading {
                    drop(state);
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                } else if listing.next_page.is_some() || listing.replay_pending {
                    if BACKGROUND_WORK.try_with(|background| *background).unwrap_or(false) { break; }
                    if matches!(listing.state, Discovery::Failed(_)) { break; }
                    drop(state);
                    if self.command(Command::Browse { account_id: account_id.into(), folder_id: folder.clone(), more: true }).await.is_err() { break; }
                } else { break; }
            }
        }
    }
}

use sha2::Digest;
