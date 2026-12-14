use super::*;

pub(super) const PORTAL_ID: &str = "syncjetty:shortcut-targets";
pub(super) const PORTAL_NAME: &str = ".syncjetty-targets";

pub(super) fn portal_entry(root: &str) -> Entry {
    Entry { shortcut: None, id: PORTAL_ID.into(), name: PORTAL_NAME.into(), mime_type: "application/vnd.google-apps.folder".into(), parents: vec![root.into()], modified_time: None, size: None, version: None, content_revision: None, access: None }
}

fn known_entry(account: &Account, id: &str) -> Option<Entry> {
    account.listings.iter().flat_map(|listing| &listing.entries).chain(&account.shortcut_targets)
        .find(|entry| entry.id == id && !namespace::hidden(account, id)).cloned()
}

fn cycle() -> anyhow::Error {
    std::io::Error::from_raw_os_error(libc::ELOOP).into()
}

fn validate_hop(source: &Entry, target: &Entry, visited: &mut HashSet<String>) -> Result<()> {
    if !visited.insert(source.id.clone()) || visited.len() > 40 || visited.contains(&target.id) { return Err(cycle()); }
    let details = source.shortcut.as_ref().context("Shortcut target metadata is missing; refresh discovery")?;
    anyhow::ensure!(target.id == details.target_id && target.mime_type == details.target_mime_type, "Shortcut target identity/type changed; refresh discovery");
    Ok(())
}

impl Engine {
    pub(super) async fn shortcut_in_my_drive(&self, account_id: &str, credentials: &Credentials, source: &Entry) -> Result<bool, ProviderError> {
        let mut current = source.clone();
        let mut visited = HashSet::new();
        while current.is_shortcut() {
            let target = self.provider_call(account_id, self.0.dependencies.drive.shortcut_target(credentials, &current)).await?;
            validate_hop(&current, &target, &mut visited).map_err(|error| ProviderError::Configuration(format!("Shortcut traversal cycle or invalid target: {error}")))?;
            if !self.my_drive_ancestry(account_id, credentials, &target).await? { return Ok(false); }
            current = target;
        }
        Ok(true)
    }

    pub(crate) async fn shortcut_portal_target(&self, account_id: &str, source: &str) -> Result<Entry> {
        let _work = self.admit_account_work(account_id)?;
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
            // Cancellation or an offline switch can stop a refresh after cached
            // resolution already proved availability. Neither means the shortcut broke.
            Err(error) if matches!(error.downcast_ref::<ProviderError>(), Some(ProviderError::Cancelled)) => {},
            Err(error) if matches!(error.downcast_ref::<ProviderError>(), Some(ProviderError::Unavailable)) && account.work_offline => {},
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
            let details = current.shortcut.as_ref().context("Shortcut target metadata is missing; refresh discovery")?;
            let target = if let Some(credentials) = &credentials {
                self.provider_call(account_id, self.0.dependencies.drive.shortcut_target(credentials, &current)).await?
            } else {
                let state = self.0.state.lock().await;
                let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id).context("Unknown account")?;
                known_entry(account, &details.target_id).ok_or_else(|| std::io::Error::from_raw_os_error(libc::ENETDOWN))?
            };
            validate_hop(&current, &target, &mut visited)?;
            if target.is_folder() && ancestors.contains(&target.id) { return Err(cycle()); }
            if let Some(credentials) = &credentials {
                match self.my_drive_ancestry(account_id, credentials, &target).await? {
                    true => {},
                    false => {
                        let mut state = self.0.state.lock().await;
                        let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
                        discovery::invalidate_scope(account, &target.id);
                        state.persist()?;
                        bail!("Shortcut target is outside this account's My Drive");
                    },
                }
            }
            {
                let mut state = self.0.state.lock().await;
                let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
                anyhow::ensure!(known_entry(account, source).is_some(), "Shortcut removed during target access");
                account.shortcut_targets.retain(|entry| entry.id != target.id);
                account.shortcut_targets.push(target.clone());
                state.persist()?;
            }
            current = target;
        }
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|account| account.identity.id == account_id).context("Unknown account")?;
        let id = mount_entry_id(account, &current.id).to_owned();
        if id != current.id {
            for entry in account.listings.iter_mut().flat_map(|listing| &mut listing.entries)
                .chain(&mut account.shortcut_targets).chain(account.uploads.iter_mut().map(|upload| &mut upload.entry))
                .filter(|entry| entry.id == id)
            {
                entry.access = current.access.clone();
            }
            let target = known_entry(account, &id).context("Shortcut target is no longer available in the mounted namespace")?;
            state.persist()?;
            return Ok(target);
        }
        Ok(current)
    }

    pub(super) async fn pin_shortcut(&self, account_id: &str, source: &str, pinned: bool) -> Result<()> {
        if pinned {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|account| account.identity.id == account_id && account.activated).context("Unknown activated account")?;
            anyhow::ensure!(known_entry(account, source).is_some_and(|entry| entry.is_shortcut()), "Select a Drive shortcut to pin");
        }
        self.pin_file(account_id, source, pinned).await
    }
}
