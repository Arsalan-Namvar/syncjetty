use super::*;

pub(super) const PORTAL_ID: &str = "syncjetty:shortcut-targets";
pub(super) const PORTAL_NAME: &str = ".syncjetty-targets";

pub(super) fn portal_entry(root: &str) -> Entry {
    shared_drives::folder_entry(PORTAL_ID, PORTAL_NAME, root)
}

fn known_entry(account: &Account, id: &str) -> Option<Entry> {
    account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets)
        .find(|entry| entry.id == id && !namespace::hidden(account, id)).cloned()
}

fn cycle() -> anyhow::Error {
    std::io::Error::from_raw_os_error(libc::ELOOP).into()
}

impl Engine {
    pub(crate) async fn shortcut_portal_target(&self, account_id: &str, source: &str) -> Result<Entry> {
        self.resolve_shortcut(account_id, source).await
    }

    pub(crate) async fn shortcut_link(&self, account_id: &str, source: &str) -> Result<PathBuf> {
        let state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Unknown account")?;
        anyhow::ensure!(known_entry(account, source).is_some_and(|entry| entry.is_shortcut()), "Shortcut no longer exists");
        anyhow::ensure!(!source.is_empty() && !source.contains(['/', '\0']) && source != "." && source != "..", "Invalid shortcut identity");
        Ok(account.mount_path.join(PORTAL_NAME).join(source))
    }

    pub(super) async fn mounted_entry_path(&self, account_id: &str, entry_id: &str) -> Result<PathBuf> {
        let state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id && matches!(account.mount, MountState::Mounted)).context("Mount this account before opening")?;
        let mut id = entry_id;
        let mut names = Vec::new();
        let mut visited = HashSet::new();
        let base = loop {
            anyhow::ensure!(visited.insert(id), "Remote parent cycle; cannot resolve path");
            if id == account.identity.root_id { break account.mount_path.clone(); }
            if id == SHARED_FOLDER_ID { break account.mount_path.join("Shared with you"); }
            if id == SHARED_DRIVES_ROOT { break account.mount_path.join(shared_drives::shared_drives_basename(account)); }
            if account.shortcut_targets.iter().any(|target| target.id == id) {
                if let Some(source) = account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets)
                    .find(|entry| entry.is_shortcut() && !namespace::hidden(account, &entry.id) && entry.shortcut.as_ref().is_some_and(|details| details.target_id == id)) {
                    anyhow::ensure!(!source.id.is_empty() && !source.id.contains(['/', '\0']) && source.id != "." && source.id != "..", "Invalid shortcut identity");
                    break account.mount_path.join(PORTAL_NAME).join(&source.id);
                }
            }
            let listing = account.listings.iter().find(|listing| listing.entries.iter().any(|entry| entry.id == id)).context("Parent path not discovered; browse from My Drive first")?;
            let entry = listing.entries.iter().find(|entry| entry.id == id).unwrap();
            if let Some(reason) = account.entry_hold(listing, entry) { bail!("{reason}"); }
            names.push(entry.mount_name());
            id = &listing.folder_id;
        };
        let mut path = base;
        for name in names.into_iter().rev() { path.push(name.as_ref()); }
        Ok(path)
    }

    pub(super) async fn resolve_shortcut(&self, account_id: &str, source: &str) -> Result<Entry> {
        let result = self.resolve_shortcut_inner(account_id, source).await;
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
        match &result {
            Ok(_) => { account.shortcut_errors.remove(source); },
            Err(error) => { account.shortcut_errors.insert(source.into(), format!("Broken/inaccessible shortcut or traversal cycle: {error:#}; only this account is used")); },
        }
        state.persist()?;
        result
    }

    async fn resolve_shortcut_inner(&self, account_id: &str, source: &str) -> Result<Entry> {
        let (mut current, offline, ancestors) = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id && account.activated).context("Unknown activated account")?;
            let entry = known_entry(account, source).context("Shortcut not discovered in this account")?;
            anyhow::ensure!(entry.is_shortcut(), "Selected entry is not a Drive shortcut");
            let mut ancestors = HashSet::new();
            let mut pending = entry.parents.clone();
            while let Some(id) = pending.pop() {
                if ancestors.insert(id.clone()) {
                    if let Some(parent) = known_entry(account, &id) { pending.extend(parent.parents); }
                }
            }
            (entry, account.work_offline, ancestors)
        };
        let credentials = if offline { None } else { Some(self.write_credentials(account_id).await?) };
        let mut visited = HashSet::new();
        while current.is_shortcut() {
            if !visited.insert(current.id.clone()) || visited.len() > 40 { return Err(cycle()); }
            let details = current.shortcut.as_ref().context("Shortcut target metadata is missing; refresh discovery")?;
            let target = if let Some(credentials) = &credentials {
                self.provider_call(account_id, self.0.dependencies.drive.shortcut_target(credentials, &current)).await?
            } else {
                let state = self.0.state.lock().await;
                let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Unknown account")?;
                known_entry(account, &details.target_id).ok_or_else(|| std::io::Error::from_raw_os_error(libc::ENETDOWN))?
            };
            anyhow::ensure!(target.id == details.target_id && target.mime_type == details.target_mime_type, "Shortcut target identity/type changed; refresh discovery");
            if visited.contains(&target.id) || (target.is_folder() && ancestors.contains(&target.id)) { return Err(cycle()); }
            let mut parents = target.parents.clone();
            let mut parent_entries = Vec::new();
            if let Some(credentials) = &credentials {
                let mut seen_parents = HashSet::new();
                while let Some(parent) = parents.pop() {
                    if !seen_parents.insert(parent.clone()) || seen_parents.len() > 40 { break; }
                    {
                        let state = self.0.state.lock().await;
                        let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Unknown account")?;
                        if parent == account.identity.root_id || account.shared_drives.iter().any(|drive| drive.id == parent) || known_entry(account, &parent).is_some() { continue; }
                    }
                    match self.provider_call(account_id, self.0.dependencies.drive.inspect(credentials, &parent)).await {
                        Ok(remote) if remote.entry.id == parent && remote.entry.is_folder() => {
                            if remote.entry.parents.is_empty() { self.refresh_shared_drives(account_id).await; }
                            parents.extend(remote.entry.parents.iter().cloned());
                            parent_entries.push(remote.entry);
                        },
                        // Access to a target need not grant access to its parent.
                        Err(ProviderError::NotFound | ProviderError::PermissionDenied(_)) => {},
                        Err(error) => return Err(error.into()),
                        _ => bail!("Shortcut target ancestry changed; refresh discovery"),
                    }
                }
            }
            {
                let mut state = self.0.state.lock().await;
                let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
                anyhow::ensure!(known_entry(account, source).is_some(), "Shortcut removed during target access");
                for parent in parent_entries {
                    account.shortcut_targets.retain(|entry| entry.id != parent.id);
                    account.shortcut_targets.push(parent);
                }
                account.shortcut_targets.retain(|entry| entry.id != target.id);
                account.shortcut_targets.push(target.clone());
                state.persist()?;
            }
            current = target;
        }
        Ok(current)
    }

    pub(super) async fn pin_shortcut(&self, account_id: &str, source: &str, pinned: bool) -> Result<()> {
        {
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id && account.activated).context("Unknown activated account")?;
            anyhow::ensure!(known_entry(account, source).is_some_and(|entry| entry.is_shortcut()), "Select a Drive shortcut to pin");
            account.pinned_shortcuts.retain(|id| id != source);
            if pinned { account.pinned_shortcuts.push(source.into()); }
            else { account.shortcut_errors.remove(source); }
            state.persist()?;
        }
        if pinned { self.cache_shortcut(account_id, source).await?; }
        if !pinned { self.reclaim_cache(account_id, false).await?; }
        Ok(())
    }

    async fn cache_shortcut(&self, account_id: &str, source: &str) -> Result<()> {
        let result = async {
            let target = self.resolve_shortcut(account_id, source).await?;
            let mut pending = vec![(target, HashSet::new())];
            let mut completed = HashSet::new();
            while let Some((mut entry, mut ancestors)) = pending.pop() {
                if entry.is_shortcut() { entry = self.resolve_shortcut(account_id, &entry.id).await?; }
                if !ancestors.insert(entry.id.clone()) { return Err(cycle()); }
                if !completed.insert(entry.id.clone()) { continue; }
                if entry.is_folder() {
                    for child in self.filesystem_listing(account_id, &entry.id).await? { pending.push((child, ancestors.clone())); }
                } else {
                    anyhow::ensure!(!entry.mime_type.starts_with("application/vnd.google-apps."), "Shortcut target is a native Google document; browser only, not available offline");
                    self.filesystem_content(account_id, &entry.id).await.map_err(std::io::Error::from_raw_os_error)?;
                }
            }
            Ok(())
        }.await;
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
        match &result {
            Ok(()) => { account.shortcut_errors.remove(source); },
            Err(error) => { account.shortcut_errors.insert(source.into(), format!("Shortcut offline availability incomplete: {error:#}")); },
        }
        state.persist()?;
        result
    }

    pub(super) async fn sync_shortcut_pins(&self, account_id: &str) {
        let pins = {
            let state = self.0.state.lock().await;
            let Some(account) = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id && !account.work_offline && !account.needs_reconnect) else { return; };
            account.pinned_shortcuts.clone()
        };
        for source in pins { let _ = self.cache_shortcut(account_id, &source).await; }
    }
}
