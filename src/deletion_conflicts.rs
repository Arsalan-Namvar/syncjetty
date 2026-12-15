use super::*;
use super::conflicts::{atomic_install, digest_file, durable_copy, publish_resolved};

impl Engine {
    pub(super) async fn deletion_conflict_owned(&self, account: String, entry: String, resolution: Option<(DeletionReview, DeletionChoice)>) -> Result<()> {
        let work = self.admit_account_work(&account)?;
        let engine = self.clone();
        tokio::spawn(async move {
            let _work = work;
            let result = engine.deletion_conflict_checked(&account, &entry, resolution).await;
            if let Err(error) = &result {
                let mut state = engine.0.state.lock().await;
                if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account) {
                    if error.downcast_ref::<ProviderError>().is_some_and(|e| matches!(e, ProviderError::Unauthorized)) { account.needs_reconnect = true; }
                    if let Some(conflict) = account.conflicts.iter_mut().find(|c| c.entry_id == entry) {
                        conflict.reason = format!("Deletion versus edit held: {error:#}; surviving contents and durable intent retained");
                    }
                }
                state.snapshot.notice = Some(format!("Deletion versus edit held: {error:#}"));
                state.persist()?;
            }
            result
        }).await?
    }

    async fn inspect_deletion_conflict(&self, account_id: &str, id: &str, credentials: &Credentials) -> Result<DeletionReview> {
        let (local, generation, remote_id, local_deleted, journal) = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id && a.activated).context("Unknown activated account")?;
            anyhow::ensure!(!discovery::scope_held(account, id), "Access or discovery uncertainty holds this item");
            let conflict = account.conflicts.iter().find(|c| c.entry_id == id).context("No pending conflict")?;
            if let Some(journal) = &conflict.deletion_journal {
                if journal.deleted { return Ok(journal.original.clone()); }
            }
            let change = account.namespace_changes.iter().find(|c| c.entry_id == id && c.desired.is_none());
            let upload = account.uploads.iter().find(|u| u.entry_id == id);
            let local = change.map(|c| c.original.clone()).or_else(|| upload.map(|u| u.entry.clone())).context("Missing synchronized identity")?;
            anyhow::ensure!(local.is_shortcut() || (!local.is_folder() && !local.mime_type.starts_with("application/vnd.google-apps.")), "Only ordinary-file and shortcut deletion conflicts can be resolved");
            let remote_id = remote_entry_id(account, id).context("Remote identity unavailable")?.to_owned();
            (local, upload.map_or(0, |u| u.generation), remote_id, change.is_some(), conflict.deletion_journal.clone())
        };
        anyhow::ensure!(local.parents.len() == 1, "Intended synchronized location is uncertain");
        let parent = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
            let listing = account.listings.iter().find(|l| l.folder_id == local.parents[0]).context("Intended parent not discovered")?;
            anyhow::ensure!(listing.namespace_available() && !listing.incomplete && listing.next_page.is_none(), "Complete intended parent discovery first");
            remote_entry_id(account, &local.parents[0]).context("Intended remote parent unavailable")?.to_owned()
        };
        self.verify_conflict_ancestry(account_id, credentials, &parent).await?;
        let restored = if let Some(saved) = journal.as_ref().filter(|j| j.attempted && j.destination.id != j.original.remote.file.entry.id) {
            match self.provider_call(account_id, self.0.dependencies.drive.inspect(credentials, &saved.destination.id)).await {
                Ok(remote) => {
                    anyhow::ensure!(remote.entry.id == saved.destination.id && !remote.revision.is_empty() && remote.entry.mime_type == local.mime_type, "Restored identity, type or validator changed");
                    Some(remote)
                }
                Err(ProviderError::NotFound) => None,
                Err(error) => return Err(error.into()),
            }
        } else { None };
        let remote = if local.is_shortcut() {
            // Shortcut metadata is the survivor: neither the link nor its target
            // has an ordinary-file blob to capture or recreate.
            DeletionRemote { file: self.provider_call(account_id, self.0.dependencies.drive.inspect(credentials, &remote_id)).await?, trashed: false }
        } else {
            match self.provider_call(account_id, self.0.dependencies.drive.inspect_deletion(credentials, &remote_id)).await {
                Ok(remote) => remote,
                Err(ProviderError::NotFound) if restored.is_some() => journal.as_ref().context("Restoration intent unavailable")?.original.remote.clone(),
                Err(error) => return Err(error.into()),
            }
        };
        anyhow::ensure!(remote.file.entry.id == remote_id && !remote.file.revision.is_empty() && remote.file.entry.mime_type == local.mime_type, "Remote identity, type or validator changed");
        if local.is_shortcut() {
            let revision = &remote.file.revision;
            anyhow::ensure!(revision.len() >= 2 && revision.len() <= 1024 && revision.starts_with('"') && revision.ends_with('"')
                && revision.as_bytes()[1..revision.len() - 1].iter().all(|byte| matches!(*byte, 0x21 | 0x23..=0x7e | 0x80..=0xff)), "Shortcut inspection requires a strong fresh validator");
            anyhow::ensure!(remote.file.entry.shortcut.is_some(), "Shortcut target details unavailable");
        }
        if !local_deleted && !remote.trashed {
            // A present file is a deletion-side state only after its complete
            // accessible ancestry proves that it left the synchronized scope.
            let (_, outside) = self.resolve_change_ancestry(account_id, credentials, vec![MetadataChange { id: remote_id.clone(), entry: Some(remote.file.entry.clone()), removed: false }]).await?;
            anyhow::ensure!(outside.contains(&remote_id) || journal.is_some(), "Two surviving in-scope versions require the two-version conflict review");
        }
        let local_digest = if local_deleted || local.is_shortcut() { None } else { Some(digest_file(&self.working_path(account_id, id))?) };
        Ok(DeletionReview { account_id: account_id.into(), local, local_generation: generation, local_digest, remote, local_deleted, restored })
    }

    async fn save_deletion_review(&self, account: &str, id: &str, review: Option<DeletionReview>) -> Result<()> {
        let mut state = self.0.state.lock().await;
        let conflict = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account).and_then(|a| a.conflicts.iter_mut().find(|c| c.entry_id == id)).context("Conflict no longer pending")?;
        conflict.deletion_review = review;
        state.persist()
    }

    async fn save_deletion_journal(&self, account: &str, id: &str, journal: &DeletionJournal) -> Result<()> {
        let mut state = self.0.state.lock().await;
        let conflict = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account).and_then(|a| a.conflicts.iter_mut().find(|c| c.entry_id == id)).context("Conflict no longer pending")?;
        conflict.deletion_journal = Some(journal.clone());
        state.persist()
    }

    async fn deletion_name_occupied(&self, account_id: &str, id: &str, destination: &Entry, original: &str, credentials: &Credentials) -> Result<bool> {
        let mut page = None;
        let mut seen = HashSet::new();
        loop {
            let listing = self.provider_call(account_id, self.0.dependencies.drive.list(credentials, &destination.parents[0], page.as_deref())).await?;
            anyhow::ensure!(!listing.incomplete, "Complete sibling discovery required");
            if listing.entries.iter().any(|e| e.id != original && e.id != destination.id && e.mount_name() == destination.name) { return Ok(true); }
            page = listing.next_page;
            if let Some(cursor) = &page { anyhow::ensure!(seen.insert(cursor.clone()), "Repeated sibling page"); } else { break; }
        }
        let state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
        let parent = mount_entry_id(account, &destination.parents[0]);
        Ok(account.listings.iter().filter(|l| l.folder_id == parent).flat_map(|l| &l.entries).chain(account.uploads.iter().map(|u| &u.entry))
            .any(|e| e.id != id && e.id != destination.id && e.parents.iter().any(|p| p == parent) && e.mount_name() == destination.name))
    }

    async fn resolve_shortcut_deletion(&self, account_id: &str, id: &str, current: &DeletionReview, choice: DeletionChoice, credentials: &Credentials) -> Result<()> {
        anyhow::ensure!(current.local_deleted, "Shortcut deletion review requires a local deletion intent");
        let saved = {
            let state = self.0.state.lock().await;
            state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).and_then(|a| a.conflicts.iter().find(|c| c.entry_id == id)).and_then(|c| c.deletion_journal.clone())
        };
        let mut journal = if let Some(saved) = saved {
            anyhow::ensure!(saved.choice == choice, "Interrupted resolution requires retrying its explicit choice");
            anyhow::ensure!(saved.original.local == current.local && saved.original.local_generation == current.local_generation, "Local deletion intent changed since interrupted resolution");
            saved
        } else {
            let mut destination = current.remote.file.entry.clone();
            destination.name = current.local.name.clone();
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
            destination.parents = current.local.parents.iter().map(|p| remote_entry_id(account, p).map(str::to_owned).context("Remote parent unavailable")).collect::<Result<_>>()?;
            drop(state);
            // This journal records namespace intent and receipts only. Empty
            // source/digest fields deliberately denote no captured file bytes.
            let journal = DeletionJournal { choice, original: current.clone(), source: String::new(), digest: String::new(), destination, attempted: false, result: None, deleted: false };
            self.save_deletion_journal(account_id, id, &journal).await?;
            journal
        };
        if choice == DeletionChoice::DeleteBoth {
            if !journal.deleted {
                let fresh = self.inspect_deletion_conflict(account_id, id, credentials).await?;
                if fresh != *current { self.save_deletion_review(account_id, id, Some(fresh)).await?; bail!("Deletion state changed; confirm refreshed review"); }
                journal.original = current.clone(); journal.attempted = true;
                self.save_deletion_journal(account_id, id, &journal).await?;
                anyhow::ensure!(self.provider_call(account_id, self.0.dependencies.drive.mutate_namespace(credentials, &current.remote.file, None)).await?.is_none(), "Provider returned a shortcut after deletion");
                journal.deleted = true;
                self.save_deletion_journal(account_id, id, &journal).await?;
            }
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Unknown account")?;
            namespace::finish_delete(account, id);
            account.conflicts.retain(|c| c.entry_id != id);
            state.snapshot.notice = Some("Conflict resolved: Delete both permanently applied to the shortcut; target unchanged".into());
            state.persist()?;
        } else {
            self.verify_conflict_ancestry(account_id, credentials, &journal.destination.parents[0]).await?;
            anyhow::ensure!(!self.deletion_name_occupied(account_id, id, &journal.destination, &current.remote.file.entry.id, credentials).await?, "Intended filename is occupied; no sibling will be overwritten");
            let fresh = self.inspect_deletion_conflict(account_id, id, credentials).await?;
            if fresh != *current { self.save_deletion_review(account_id, id, Some(fresh)).await?; bail!("Survivor changed; confirm refreshed review"); }
            // A reviewed newer survivor retains its own shortcut target details.
            // Only placement is restored; no target or content write is allowed.
            journal.destination = Entry { name: journal.destination.name.clone(), parents: journal.destination.parents.clone(), ..current.remote.file.entry.clone() };
            journal.original = current.clone(); journal.attempted = true;
            self.save_deletion_journal(account_id, id, &journal).await?;
            let remote = if current.remote.file.entry.name == journal.destination.name && current.remote.file.entry.parents == journal.destination.parents {
                current.remote.file.clone()
            } else {
                self.provider_call(account_id, self.0.dependencies.drive.mutate_namespace(credentials, &current.remote.file, Some(&journal.destination))).await?.context("Provider omitted restored shortcut")?
            };
            anyhow::ensure!(remote.entry.id == journal.destination.id && remote.entry.name == journal.destination.name && remote.entry.parents == journal.destination.parents
                && remote.entry.mime_type == journal.destination.mime_type && remote.entry.shortcut == journal.destination.shortcut, "Provider returned unexpected restored shortcut identity, placement or target details");
            journal.result = Some(remote.clone());
            self.save_deletion_journal(account_id, id, &journal).await?;
            anyhow::ensure!(self.provider_call(account_id, self.0.dependencies.drive.inspect(credentials, &remote.entry.id)).await? == remote, "Restored shortcut changed before local completion");
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Unknown account")?;
            anyhow::ensure!(!discovery::scope_held(account, id), "Access uncertainty appeared; restored shortcut and journal retained");
            let mut local = remote.entry.clone(); local.id = id.into();
            local.parents = local.parents.iter().map(|p| mount_entry_id(account, p).to_owned()).collect();
            account.uploads.retain(|u| u.entry_id != id);
            account.downloads.retain(|d| d.entry_id != id);
            account.pending_deletions.retain(|e| e.id != id);
            account.remote_files.retain(|r| r.entry.id != remote.entry.id); account.remote_files.push(remote);
            account.namespace_changes.retain(|c| c.entry_id != id);
            account.conflicts.retain(|c| c.entry_id != id);
            account.shortcut_errors.remove(id);
            for listing in &mut account.listings {
                listing.entries.retain(|e| e.id != id);
                if local.parents.contains(&listing.folder_id) { listing.entries.push(local.clone()); listing.verified_names.insert(id.into(), local.name.clone()); }
                listing.refresh_namespace();
            }
            state.snapshot.notice = Some("Conflict resolved: Keep edited shortcut on both applied; target unchanged".into());
            state.persist()?;
        }
        Ok(())
    }

    async fn deletion_conflict_checked(&self, account_id: &str, id: &str, resolution: Option<(DeletionReview, DeletionChoice)>) -> Result<()> {
        let transfer = self.0.transfers.lock().unwrap().entry((account_id.into(), id.into())).or_default().clone();
        let _transfer = transfer.lock().await;
        let content = self.0.content.lock().unwrap().entry((account_id.into(), id.into())).or_default().clone();
        let _content = content.lock().await;
        self.save_deletion_review(account_id, id, None).await?;
        let credentials = self.write_credentials(account_id).await?;
        let current = self.inspect_deletion_conflict(account_id, id, &credentials).await?;
        self.save_deletion_review(account_id, id, Some(current.clone())).await?;
        let Some((review, choice)) = resolution else { return Ok(()); };
        anyhow::ensure!(review == current, "Reviewed deletion conflict changed; explicitly confirm the refreshed states");
        if !current.remote.trashed {
            self.require_my_drive_entry(account_id, &credentials, &current.remote.file.entry).await?;
        }
        if current.local.is_shortcut() {
            self.resolve_shortcut_deletion(account_id, id, &current, choice, &credentials).await?;
            drop(_content);
            self.finish_remote_deletions(account_id).await?;
            return self.invalidate_namespace(account_id).await;
        }
        let saved = {
            let state = self.0.state.lock().await;
            state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).and_then(|a| a.conflicts.iter().find(|c| c.entry_id == id)).and_then(|c| c.deletion_journal.clone())
        };
        let mut journal = if let Some(saved) = saved {
            anyhow::ensure!(saved.choice == choice, "Interrupted resolution requires retrying its explicit choice");
            // A newer survivor is never silently folded into an old intent.
            anyhow::ensure!(saved.original.local_digest == current.local_digest && saved.original.local_generation == current.local_generation, "Local survivor changed since interrupted resolution");
            saved
        } else {
            let (source, digest) = if current.local_deleted {
                anyhow::ensure!(!current.remote.trashed, "No surviving edited Drive contents available");
                self.capture_conflict_remote(account_id, id, &credentials, &current.remote.file).await?
            } else {
                let digest = current.local_digest.clone().context("Local survivor unavailable")?;
                let source = self.conflict_source(account_id, id, &format!("deletion-local-{digest}"));
                let _reservation = self.reserve_space(account_id, id, fs::metadata(self.working_path(account_id, id))?.len(), false).await?;
                durable_copy(&self.working_path(account_id, id), &self.0.cache.join(&source))?;
                (source, digest)
            };
            let mut destination = current.local.clone();
            {
                let state = self.0.state.lock().await;
                let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
                destination.id = current.remote.file.entry.id.clone();
                destination.parents = destination.parents.iter().map(|p| remote_entry_id(account, p).map(str::to_owned).context("Remote parent unavailable")).collect::<Result<_>>()?;
            }
            if choice == DeletionChoice::KeepEdited && current.remote.trashed {
                destination.id = self.provider_call(account_id, self.0.dependencies.drive.reserve_id(&credentials)).await?;
                anyhow::ensure!(destination.id != current.remote.file.entry.id, "Provider did not reserve a fresh identity");
            }
            destination.size = Some(fs::metadata(self.0.cache.join(&source))?.len().to_string());
            let journal = DeletionJournal { choice, original: current.clone(), source, digest, destination, attempted: false, result: None, deleted: false };
            self.save_deletion_journal(account_id, id, &journal).await?;
            journal
        };
        if choice == DeletionChoice::DeleteBoth {
            if !journal.deleted {
                let fresh = self.inspect_deletion_conflict(account_id, id, &credentials).await?;
                if fresh != current { self.save_deletion_review(account_id, id, Some(fresh)).await?; bail!("Deletion state changed; confirm refreshed review"); }
                journal.original = current.clone(); journal.attempted = true;
                self.save_deletion_journal(account_id, id, &journal).await?;
                self.provider_call(account_id, self.0.dependencies.drive.delete_conflict_file(&credentials, &current.remote)).await?;
                journal.deleted = true;
                self.save_deletion_journal(account_id, id, &journal).await?;
            }
            // The durable successful delete receipt makes this source obsolete.
            // Do not retain a recovery copy after an explicit Delete both.
            match fs::remove_file(self.0.cache.join(&journal.source)) {
                Ok(()) => {},
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(error.into()),
            }
            fs::File::open(&self.0.cache)?.sync_all()?;
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Unknown account")?;
            namespace::finish_delete(account, id);
            account.conflicts.retain(|c| c.entry_id != id);
            state.snapshot.notice = Some("Conflict resolved: Delete both permanently applied".into());
            state.persist()?;
            drop(state); drop(_content);
            self.finish_remote_deletions(account_id).await?;
        } else {
            // A remote survivor may change after a failed move/install. Require a
            // new review, then protect that exact survivor before doing more work.
            if current.local_deleted && journal.result.as_ref() != Some(&current.remote.file) && current.remote != journal.original.remote {
                let (source, digest) = self.capture_conflict_remote(account_id, id, &credentials, &current.remote.file).await?;
                journal.source = source; journal.digest = digest;
                journal.original = current.clone(); journal.result = None;
                journal.destination.size = current.remote.file.entry.size.clone();
                self.save_deletion_journal(account_id, id, &journal).await?;
            }
            self.verify_conflict_ancestry(account_id, &credentials, &journal.destination.parents[0]).await?;
            anyhow::ensure!(!self.deletion_name_occupied(account_id, id, &journal.destination, &current.remote.file.entry.id, &credentials).await?, "Intended filename is occupied; no sibling will be overwritten");
            if journal.attempted {
                if let Some(restored) = &current.restored {
                    anyhow::ensure!(self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, &restored.entry.id)).await? == *restored, "Restored identity changed; refresh and confirm again");
                }
                match self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, &journal.destination.id)).await {
                    Ok(remote) if remote.entry.name == journal.destination.name && remote.entry.parents == journal.destination.parents
                        && self.remote_matches_source(account_id, id, &credentials, &remote, &journal.digest).await? => { journal.result = Some(remote); }
                    Ok(_) => { journal.result = None; }
                    Err(ProviderError::NotFound) if current.remote.trashed => {},
                    Err(error) => return Err(error.into()),
                }
            }
            if journal.result.is_none() {
                let fresh = self.inspect_deletion_conflict(account_id, id, &credentials).await?;
                if fresh != current { self.save_deletion_review(account_id, id, Some(fresh)).await?; bail!("Survivor changed; confirm refreshed review"); }
                journal.attempted = true;
                self.save_deletion_journal(account_id, id, &journal).await?;
                let remote = if current.local_deleted {
                    self.provider_call(account_id, self.0.dependencies.drive.mutate_namespace(&credentials, &current.remote.file, Some(&journal.destination))).await?.context("Provider omitted restored file")?
                } else {
                    // A moved-out identity is brought back conditionally before
                    // uploading. Its remote bytes are not silently discarded.
                    let mut remote = current.restored.clone().unwrap_or_else(|| current.remote.file.clone());
                    let creating = current.remote.trashed && current.restored.is_none();
                    if !creating && (remote.entry.parents != journal.destination.parents || remote.entry.name != journal.destination.name) {
                        remote = self.provider_call(account_id, self.0.dependencies.drive.mutate_namespace(&credentials, &remote, Some(&journal.destination))).await?.context("Provider omitted restored placement")?;
                    }
                    self.provider_call(account_id, self.0.dependencies.drive.upload(&credentials, &UploadRequest { entry: journal.destination.clone(), expected_revision: (!creating).then(|| remote.revision.clone()) }, &self.0.cache.join(&journal.source))).await?
                };
                anyhow::ensure!(remote.entry.id == journal.destination.id && remote.entry.name == journal.destination.name && remote.entry.parents == journal.destination.parents, "Provider returned unexpected restored identity or location");
                let remote = if current.local_deleted {
                    anyhow::ensure!(self.remote_matches_source(account_id, id, &credentials, &remote, &journal.digest).await?, "Restored contents not verified; conflict remains pending");
                    remote
                } else {
                    self.verify_conflict_upload(account_id, id, &credentials, remote, &journal.digest).await?
                };
                journal.result = Some(remote);
                self.save_deletion_journal(account_id, id, &journal).await?;
            }
            let remote = journal.result.clone().context("Restored file unavailable")?;
            anyhow::ensure!(self.provider_call(account_id, self.0.dependencies.drive.inspect(&credentials, &remote.entry.id)).await? == remote, "Restored Drive file changed before local completion");
            let _reservation = self.reserve_space(account_id, id, fs::metadata(self.0.cache.join(&journal.source))?.len(), false).await?;
            atomic_install(&self.0.cache.join(&journal.source), &self.working_path(account_id, id))?;
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Unknown account")?;
            anyhow::ensure!(!discovery::scope_held(account, id), "Access uncertainty appeared; restored contents and journal retained");
            publish_resolved(account, id, current.local_generation.checked_add(1).context("Generation exhausted")?, remote);
            account.namespace_changes.retain(|c| c.entry_id != id);
            account.conflicts.retain(|c| c.entry_id != id);
            for listing in &mut account.listings { listing.refresh_namespace(); }
            state.snapshot.notice = Some("Conflict resolved: Keep edited file on both applied at the intended synchronized location".into());
            state.persist()?;
        }
        self.invalidate_namespace(account_id).await
    }
}
