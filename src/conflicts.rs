use super::*;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

impl Engine {
    pub(super) async fn conflict_owned(&self, account: String, entry: String, resolution: Option<(ConflictReview, ConflictChoice)>) -> Result<()> {
        let work = self.admit_account_work(&account)?;
        let engine = self.clone();
        tokio::spawn(async move {
            let _work = work;
            let result = engine.conflict_checked(&account, &entry, resolution).await;
            if let Err(error) = &result {
                let mut state = engine.0.state.lock().await;
                if let Some(account) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account) {
                    if error.downcast_ref::<ProviderError>().is_some_and(|e| matches!(e, ProviderError::Unauthorized)) { account.needs_reconnect = true; }
                    if let Some(conflict) = account.conflicts.iter_mut().find(|c| c.entry_id == entry) {
                        conflict.reason = format!("Conflict held: {error:#}. Review current versions and retry; saved versions are retained.");
                    }
                }
                state.snapshot.notice = Some(format!("Conflict held: {error:#}"));
                state.persist()?;
            }
            result
        }).await?
    }

    async fn conflict_checked(&self, account_id: &str, entry_id: &str, resolution: Option<(ConflictReview, ConflictChoice)>) -> Result<()> {
        let transfer = self.0.transfers.lock().unwrap().entry((account_id.into(), entry_id.into())).or_default().clone();
        let _transfer = transfer.lock().await;
        let lock = self.0.content.lock().unwrap().entry((account_id.into(), entry_id.into())).or_default().clone();
        let _content = lock.lock().await;
        // Invalidate an old token even when inspection fails (lost access is not deletion).
        {
            let mut state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id && a.activated).context("Unknown activated account")?;
            let conflict = account.conflicts.iter_mut().find(|c| c.entry_id == entry_id).context("No pending conflict for this account and entry")?;
            conflict.review = None;
            state.persist()?;
        }
        let credentials = self.write_credentials(account_id).await?;
        let current = self.inspect_conflict(account_id, entry_id, &credentials).await?;
        self.save_conflict_review(account_id, entry_id, current.clone(), "Current local and Drive versions reviewed; explicitly choose which version to preserve").await?;
        let Some((review, choice)) = resolution else { return Ok(()); };
        anyhow::ensure!(review == current, "Reviewed versions changed; refreshed review requires a new explicit confirmation");
        let mut journal = self.conflict_journal(account_id, entry_id).await?;
        if let Some(saved) = &journal {
            anyhow::ensure!(saved.choice == choice, "An interrupted resolution is already preserving {:?}; retry that choice before choosing another", saved.choice);
        } else {
            let local_source = self.conflict_source(account_id, entry_id, &format!("local-{}", current.local_digest));
            let _reservation = self.reserve_space(account_id, entry_id, fs::metadata(self.working_path(account_id, entry_id))?.len(), false).await?;
            durable_copy(&self.working_path(account_id, entry_id), &self.0.cache.join(&local_source))?;
            journal = Some(ConflictJournal {
                choice, original: current.clone(), local_source, copies: vec![],
                drive_source: None, drive_digest: None, drive_remote: None,
                original_attempt: None, original_result: None, rename_from: None, rename_result: None,
            });
            self.save_conflict_journal(account_id, entry_id, journal.as_ref().unwrap(), "Resolution intent saved; both versions remain protected").await?;
        }
        let mut journal = journal.unwrap();
        let local_changed = digest_file(&self.0.cache.join(&journal.local_source))? != current.local_digest;
        let installed_drive = choice == ConflictChoice::KeepDrive && journal.drive_digest.as_ref() == Some(&current.local_digest);
        if local_changed && !installed_drive {
            // A fresh confirmation can include a newer local save, without reusing
            // an immutable source associated with a previous remote attempt.
            journal.local_source = self.conflict_source(account_id, entry_id, &format!("local-{}", current.local_digest));
            let _reservation = self.reserve_space(account_id, entry_id, fs::metadata(self.working_path(account_id, entry_id))?.len(), false).await?;
            durable_copy(&self.working_path(account_id, entry_id), &self.0.cache.join(&journal.local_source))?;
            journal.original.local = current.local.clone();
            journal.original.local_generation = current.local_generation;
            journal.original.local_digest = current.local_digest.clone();
            journal.original_result = None;
            journal.original_attempt = None;
            self.save_conflict_journal(account_id, entry_id, &journal, "Newly reviewed local contents protected").await?;
        }

        if choice == ConflictChoice::KeepDrive {
            let (source, digest) = self.capture_conflict_remote(account_id, entry_id, &credentials, &current.remote).await?;
            journal.drive_source = Some(source);
            journal.drive_digest = Some(digest);
            journal.drive_remote = Some(current.remote.clone());
            self.save_conflict_journal(account_id, entry_id, &journal, "Reviewed Drive contents downloaded durably; installing locally").await?;
            self.finish_conflict(account_id, entry_id, &credentials, &current, &journal, current.remote.clone()).await?;
            return Ok(());
        }

        // Recover a write whose response or local commit was interrupted. Matching
        // bytes are verified against a stable remote inspection, never guessed from
        // its revision number or from the fact that an upload was attempted.
        let local_digest = digest_file(&self.0.cache.join(&journal.local_source))?;
        let mut original = current.remote.clone();
        if journal.original_attempt.is_some() || journal.original_result.is_some() {
            if (choice != ConflictChoice::KeepBoth || original.entry.name == journal.original.local.name)
                && self.remote_matches_source(account_id, entry_id, &credentials, &original, &local_digest).await? {
                journal.original_result = Some(original.clone());
                self.save_conflict_journal(account_id, entry_id, &journal, "Interrupted original upload verified against durable local bytes").await?;
            } else {
                journal.original_result = None;
                journal.original_attempt = None;
                self.save_conflict_journal(account_id, entry_id, &journal, "A newer Drive version was explicitly reviewed; preserving it before retry").await?;
            }
        }
        if journal.original_result.is_none() {
            if choice == ConflictChoice::KeepBoth {
                let mut already_saved = journal.copies.iter().any(|copy| copy.remote == original);
                if !already_saved && journal.rename_from.is_some() && original.entry.name == journal.original.local.name {
                    let (_, digest) = self.capture_conflict_remote(account_id, entry_id, &credentials, &original).await?;
                    already_saved = journal.copies.iter().any(|copy| copy.digest == digest && copy.remote.entry.parents == original.entry.parents);
                }
                if !already_saved {
                    let (source, digest) = self.capture_conflict_remote(account_id, entry_id, &credentials, &original).await?;
                    let siblings = self.conflict_sibling_names(account_id, entry_id, &credentials, &original).await?;
                    let id = self.0.dependencies.drive.reserve_id(&credentials).await?;
                    anyhow::ensure!(id != original.entry.id && !journal.copies.iter().any(|copy| copy.entry.id == id), "Provider did not reserve a fresh conflict-copy identity");
                    let mut entry = original.entry.clone();
                    entry.id = id;
                    entry.name = conflict_copy_name(&current.local.name, &siblings);
                    entry.version = None;
                    entry.content_revision = None;
                    journal.copies.push(ConflictCopy { source, digest, remote: original.clone(), entry, attempted: false, completed: None });
                    self.save_conflict_journal(account_id, entry_id, &journal, "Drive conflict copy identity and source saved before creation").await?;
                }
                for index in 0..journal.copies.len() {
                    self.ensure_conflict_copy(account_id, entry_id, &credentials, &mut journal, index).await?;
                }
            }
            anyhow::ensure!(original.can_edit, "Drive no longer permits replacing this file");
            anyhow::ensure!(!self.conflict_name_occupied(account_id, &original.entry, &credentials).await?, "Original Drive name is ambiguous or occupied locally; resolve names before replacing contents");
            self.revalidate_conflict(account_id, entry_id, &credentials, &current).await?;
            if choice == ConflictChoice::KeepBoth && original.entry.name != journal.original.local.name {
                let mut destination = original.entry.clone();
                destination.name = journal.original.local.name.clone();
                anyhow::ensure!(linux_name(&destination.name), "The original local name is not Linux-representable");
                anyhow::ensure!(!self.conflict_name_occupied(account_id, &destination, &credentials).await?, "The original local name is occupied; no sibling will be overwritten");
                let metadata = self.0.dependencies.drive.name_metadata(&credentials, &original.entry.id).await?;
                anyhow::ensure!(metadata.entry == original.entry && metadata.can_rename && metadata.revision.as_ref() == Some(&original.revision), "Drive rename permissions or revision changed; review again");
                journal.rename_from = Some(original.clone());
                journal.rename_result = None;
                self.save_conflict_journal(account_id, entry_id, &journal, "Restoring the local original name conditionally; Drive snapshot already preserved").await?;
                let renamed = match self.0.dependencies.drive.rename(&credentials, &metadata, &destination.name).await {
                    Ok(renamed) => renamed,
                    Err(error) => {
                        if matches!(error, ProviderError::Conflict) { self.refresh_rejected_conflict(account_id, entry_id, &credentials).await?; }
                        return Err(error.into());
                    }
                };
                original = self.0.dependencies.drive.inspect(&credentials, &original.entry.id).await?;
                anyhow::ensure!(same_destination(&original.entry, &destination) && original.entry == renamed, "Drive changed during conditional rename; sources remain protected");
                journal.rename_result = Some(original.clone());
                self.save_conflict_journal(account_id, entry_id, &journal, "Local original name restored; reviewed Drive contents remain preserved as a separate file").await?;
                let mut expected = current.clone();
                expected.remote = original.clone();
                self.revalidate_conflict(account_id, entry_id, &credentials, &expected).await?;
            }
            journal.original_attempt = Some(original.clone());
            self.save_conflict_journal(account_id, entry_id, &journal, "Replacing original Drive contents conditionally; an interrupted response will be verified on retry").await?;
            let mut entry = original.entry.clone();
            entry.size = Some(fs::metadata(self.0.cache.join(&journal.local_source))?.len().to_string());
            let result = self.0.dependencies.drive.upload(&credentials, &UploadRequest { entry: entry.clone(), expected_revision: Some(original.revision.clone()) }, &self.0.cache.join(&journal.local_source)).await;
            let remote = match result {
                Ok(remote) => remote,
                Err(error) => {
                    if matches!(error, ProviderError::Conflict) { self.refresh_rejected_conflict(account_id, entry_id, &credentials).await?; }
                    return Err(error.into());
                }
            };
            anyhow::ensure!(same_destination(&remote.entry, &entry), "Drive upload returned a different identity or placement");
            original = self.verify_conflict_upload(account_id, entry_id, &credentials, remote, &local_digest).await?;
            journal.original_result = Some(original.clone());
            self.save_conflict_journal(account_id, entry_id, &journal, "Original Drive upload verified; publishing resolved local files").await?;
        }
        self.finish_conflict(account_id, entry_id, &credentials, &current, &journal, original).await
    }

    async fn inspect_conflict(&self, account_id: &str, entry_id: &str, credentials: &Credentials) -> Result<ConflictReview> {
        let upload = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id && a.activated).context("Unknown activated account")?;
            anyhow::ensure!(!account.needs_reconnect, "Reconnect this account before reviewing conflicts");
            anyhow::ensure!(!discovery::scope_held(account, entry_id), "Discovery or access uncertainty holds this scope; restore access and refresh discovery first");
            anyhow::ensure!(account.conflicts.iter().any(|c| c.entry_id == entry_id), "Conflict no longer pending");
            anyhow::ensure!(!account.namespace_changes.iter().any(|c| c.entry_id == entry_id && c.desired.is_none()) && !account.conflicts.iter().any(|c| c.entry_id == entry_id && (c.deletion_review.is_some() || c.deletion_journal.is_some() || c.reason.to_lowercase().contains("deletion versus") || c.reason.contains("move outside"))), "Deletion-versus-edit requires Delete both or Keep edited file on both");
            account.uploads.iter().find(|u| u.entry_id == entry_id).cloned().context("Only two surviving edited file versions can be resolved here; deletion or uncertain state remains held")?
        };
        let remote_id = upload.remote_id.as_deref().context("Both surviving versions require an existing Drive identity")?;
        anyhow::ensure!(upload.baseline.is_some(), "An unconfirmed create is not a two-version edit conflict");
        let remote = self.0.dependencies.drive.inspect(credentials, remote_id).await?;
        anyhow::ensure!(remote.entry.id == remote_id && !remote.revision.is_empty(), "Drive identity or strong validator is unavailable");
        anyhow::ensure!(ordinary(&upload.entry) && ordinary(&remote.entry), "Only ordinary files with two surviving versions can be resolved here");
        anyhow::ensure!(remote.entry.parents.len() == 1, "Drive placement is uncertain; refresh discovery before resolving");
        let parent = &remote.entry.parents[0];
        {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
            let local_parent = mount_entry_id(account, parent);
            let listing = account.listings.iter().find(|l| l.folder_id == local_parent).context("Parent folder has not been discovered in this account")?;
            anyhow::ensure!(listing.namespace_available() && !listing.incomplete && listing.next_page.is_none(), "Complete parent discovery before resolving a conflict");
        }
        self.verify_conflict_ancestry(account_id, credentials, parent).await?;
        let path = self.working_path(account_id, entry_id);
        let metadata = fs::symlink_metadata(&path).context("The surviving local pending contents are unavailable; conflict remains held")?;
        anyhow::ensure!(metadata.is_file() && !metadata.file_type().is_symlink(), "Pending contents must be a regular private file");
        let mut local = upload.entry;
        local.size = Some(metadata.len().to_string());
        Ok(ConflictReview { local, local_generation: upload.generation, local_digest: digest_file(&path)?, remote })
    }

    pub(super) async fn verify_conflict_ancestry(&self, account_id: &str, credentials: &Credentials, parent: &str) -> Result<()> {
        let root = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
            account.identity.root_id.clone()
        };
        let mut next = parent.to_owned();
        let mut visited = HashSet::new();
        while next != root {
            anyhow::ensure!(visited.insert(next.clone()), "Drive ancestry is cyclic or uncertain");
            let remote = self.provider_call(account_id, self.0.dependencies.drive.inspect(credentials, &next)).await?;
            anyhow::ensure!(remote.entry.id == next && remote.entry.is_folder() && remote.entry.parents.len() == 1, "Drive ancestry is outside this account's streamed scope or uncertain");
            next = remote.entry.parents[0].clone();
        }
        self.provider_call(account_id, self.0.dependencies.drive.verify_scope(credentials, &root)).await?;
        Ok(())
    }

    async fn revalidate_conflict(&self, account: &str, entry: &str, credentials: &Credentials, expected: &ConflictReview) -> Result<()> {
        let current = self.inspect_conflict(account, entry, credentials).await?;
        if &current != expected {
            self.save_conflict_review(account, entry, current, "Versions changed during resolution; review and explicitly confirm the refreshed versions").await?;
            bail!("Reviewed versions changed during resolution; refreshed confirmation required");
        }
        Ok(())
    }
    async fn refresh_rejected_conflict(&self, account: &str, entry: &str, credentials: &Credentials) -> Result<()> {
        match self.inspect_conflict(account, entry, credentials).await {
            Ok(review) => self.save_conflict_review(account, entry, review, "Drive rejected the stale conditional write; explicitly confirm the refreshed versions").await,
            Err(error) => {
                let mut state = self.0.state.lock().await;
                if let Some(conflict) = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account).and_then(|a| a.conflicts.iter_mut().find(|c| c.entry_id == entry)) { conflict.review = None; }
                state.persist()?;
                Err(error)
            }
        }
    }


    async fn save_conflict_review(&self, account: &str, entry: &str, review: ConflictReview, reason: &str) -> Result<()> {
        let mut state = self.0.state.lock().await;
        let conflict = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account).and_then(|a| a.conflicts.iter_mut().find(|c| c.entry_id == entry)).context("Conflict no longer pending")?;
        conflict.review = Some(review);
        conflict.reason = reason.into();
        state.persist()
    }

    async fn conflict_journal(&self, account: &str, entry: &str) -> Result<Option<ConflictJournal>> {
        let state = self.0.state.lock().await;
        Ok(state.snapshot.accounts.iter().find(|a| a.identity.id == account).and_then(|a| a.conflicts.iter().find(|c| c.entry_id == entry)).context("Conflict no longer pending")?.journal.clone())
    }

    async fn save_conflict_journal(&self, account: &str, entry: &str, journal: &ConflictJournal, reason: &str) -> Result<()> {
        let mut state = self.0.state.lock().await;
        let conflict = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account).and_then(|a| a.conflicts.iter_mut().find(|c| c.entry_id == entry)).context("Conflict no longer pending")?;
        conflict.journal = Some(journal.clone());
        conflict.reason = reason.into();
        state.persist()
    }

    pub(super) fn conflict_source(&self, account: &str, entry: &str, purpose: &str) -> String {
        format!("conflict-{:x}", Sha256::digest(serde_json::to_vec(&(account, entry, purpose)).expect("string identities serialize")))
    }

    pub(super) async fn capture_conflict_remote(&self, account: &str, entry: &str, credentials: &Credentials, remote: &RemoteFile) -> Result<(String, String)> {
        let source = self.conflict_source(account, entry, &format!("drive-{}-{}", remote.entry.id, remote.revision));
        let path = self.0.cache.join(&source);
        if !path.exists() {
            let partial = path.with_extension("partial");
            match fs::remove_file(&partial) { Ok(()) => {}, Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}, Err(e) => return Err(e.into()) }
            let _reservation = self.reserve_space(account, entry, remote.entry.size.as_deref().context("Missing conflict download size")?.parse()?, false).await?;
            self.0.dependencies.drive.download(credentials, &remote.entry, &partial).await?;
            fs::File::open(&partial)?.sync_all()?;
            anyhow::ensure!(self.0.dependencies.drive.inspect(credentials, &remote.entry.id).await? == *remote, "Drive changed while downloading; no mutation was made using that snapshot");
            fs::rename(&partial, &path)?;
            fs::File::open(&self.0.cache)?.sync_all()?;
        } else {
            anyhow::ensure!(self.0.dependencies.drive.inspect(credentials, &remote.entry.id).await? == *remote, "Drive changed since this snapshot; review again");
        }
        Ok((source, digest_file(&path)?))
    }

    pub(super) async fn remote_matches_source(&self, account: &str, entry: &str, credentials: &Credentials, remote: &RemoteFile, digest: &str) -> Result<bool> {
        let (_, actual) = self.capture_conflict_remote(account, entry, credentials, remote).await?;
        Ok(actual == digest)
    }

    pub(super) async fn verify_conflict_upload(&self, account: &str, entry: &str, credentials: &Credentials, mut receipt: RemoteFile, digest: &str) -> Result<RemoteFile> {
        let path = self.0.cache.join(self.conflict_source(account, entry, &format!("upload-{}-{}", receipt.entry.id, receipt.revision))).with_extension("partial");
        match fs::remove_file(&path) { Ok(()) => {}, Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}, Err(e) => return Err(e.into()) }
        let _reservation = self.reserve_space(account, entry, receipt.entry.size.as_deref().context("Missing upload verification size")?.parse()?, false).await?;
        self.0.dependencies.drive.download(credentials, &receipt.entry, &path).await?;
        let actual = digest_file(&path)?;
        fs::remove_file(&path)?;
        anyhow::ensure!(actual == digest, "Drive upload contents could not be verified; resolution remains pending");
        let fresh = self.0.dependencies.drive.inspect(credentials, &receipt.entry.id).await?;
        if fresh != receipt {
            anyhow::ensure!(receipt.entry.content_revision.as_deref() == Some(digest) && fresh.entry.content_revision.as_deref() == Some(digest), "Drive upload checksum changed; resolution remains pending");
            // Only a successful upload receipt may mature, never a reviewed or
            // interrupted-write snapshot. Every other metadata field stays exact.
            receipt.entry.version = fresh.entry.version.clone();
            receipt.revision = fresh.revision.clone();
            anyhow::ensure!(receipt == fresh, "Drive upload metadata changed beyond its version; resolution remains pending");
        }
        Ok(fresh)
    }

    async fn conflict_sibling_names(&self, account_id: &str, entry_id: &str, credentials: &Credentials, remote: &RemoteFile) -> Result<HashSet<String>> {
        let parent = remote.entry.parents.first().context("Drive parent unavailable")?;
        let mut names = HashSet::new();
        let mut page = None;
        let mut cursors = HashSet::new();
        loop {
            let siblings = self.0.dependencies.drive.list(credentials, parent, page.as_deref()).await?;
            anyhow::ensure!(!siblings.incomplete, "Complete Drive sibling discovery is required; no conflict copy was created");
            names.extend(siblings.entries.into_iter().map(|e| e.mount_name().into_owned()));
            page = siblings.next_page;
            if let Some(cursor) = &page { anyhow::ensure!(cursors.insert(cursor.clone()), "Drive repeated a sibling page; complete discovery unavailable"); } else { break; }
        }
        let state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
        let parent = mount_entry_id(account, parent);
        for listing in account.listings.iter().filter(|l| l.folder_id == parent) { names.extend(listing.entries.iter().map(|e| e.mount_name().into_owned())); }
        names.extend(account.uploads.iter().filter(|u| u.parent_id == parent).map(|u| u.entry.mount_name().into_owned()));
        if let Some(journal) = account.conflicts.iter().find(|c| c.entry_id == entry_id).and_then(|c| c.journal.as_ref()) { names.extend(journal.copies.iter().map(|c| c.entry.name.clone())); }
        Ok(names)
    }

    async fn ensure_conflict_copy(&self, account: &str, entry: &str, credentials: &Credentials, journal: &mut ConflictJournal, index: usize) -> Result<()> {
        let copy = journal.copies[index].clone();
        match self.0.dependencies.drive.inspect(credentials, &copy.entry.id).await {
            Ok(remote) => {
                anyhow::ensure!(copy.attempted && same_destination(&remote.entry, &copy.entry), "Reserved conflict identity is already occupied; no existing identity will be overwritten");
                anyhow::ensure!(self.remote_matches_source(account, entry, credentials, &remote, &copy.digest).await?, "Conflict copy changed or its creation is uncertain; both protected sources remain held");
                journal.copies[index].completed = Some(remote);
                self.save_conflict_journal(account, entry, journal, "Drive conflict copy verified; original versions remain protected").await?;
                return Ok(());
            }
            Err(ProviderError::NotFound) => {
                anyhow::ensure!(copy.completed.is_none(), "A completed Drive conflict copy disappeared; original contents remain held");
            }
            Err(error) => return Err(error.into()),
        }
        let names = self.conflict_sibling_names(account, entry, credentials, &copy.remote).await?;
        // The journal itself reserves this name locally. Ignore that reservation,
        // but never a real local or provider sibling with the same name.
        if self.conflict_name_occupied(account, &copy.entry, credentials).await? {
            journal.copies[index].entry.name = conflict_copy_name(&journal.original.local.name, &names);
            self.save_conflict_journal(account, entry, journal, "Conflict-copy name collision avoided without overwriting any identity").await?;
        }
        journal.copies[index].attempted = true;
        self.save_conflict_journal(account, entry, journal, "Creating Drive conflict copy; reserved identity permits safe retry").await?;
        let copy = &journal.copies[index];
        let remote = self.0.dependencies.drive.upload(credentials, &UploadRequest { entry: copy.entry.clone(), expected_revision: None }, &self.0.cache.join(&copy.source)).await?;
        anyhow::ensure!(same_destination(&remote.entry, &copy.entry), "Conflict copy returned unexpected identity or placement");
        let remote = self.verify_conflict_upload(account, entry, credentials, remote, &copy.digest).await?;
        journal.copies[index].completed = Some(remote);
        self.save_conflict_journal(account, entry, journal, "Drive conflict copy saved and verified before replacing original").await
    }

    pub(super) async fn conflict_name_occupied(&self, account_id: &str, entry: &Entry, credentials: &Credentials) -> Result<bool> {
        let mut page = None;
        let mut cursors = HashSet::new();
        loop {
            let siblings = self.0.dependencies.drive.list(credentials, &entry.parents[0], page.as_deref()).await?;
            anyhow::ensure!(!siblings.incomplete, "Complete Drive sibling discovery is required");
            if siblings.entries.iter().any(|e| e.id != entry.id && e.mount_name() == entry.name) { return Ok(true); }
            page = siblings.next_page;
            if let Some(cursor) = &page { anyhow::ensure!(cursors.insert(cursor.clone()), "Drive repeated a sibling page"); } else { break; }
        }
        let state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
        let parent = mount_entry_id(account, &entry.parents[0]);
        let local_id = mount_entry_id(account, &entry.id);
        Ok(account.listings.iter().filter(|l| l.folder_id == parent).flat_map(|l| &l.entries).any(|e| e.id != local_id && e.mount_name() == entry.name)
            || account.uploads.iter().any(|u| u.parent_id == parent && u.entry_id != local_id && u.entry.mount_name() == entry.name))
    }

    async fn finish_conflict(&self, account_id: &str, entry_id: &str, credentials: &Credentials, review: &ConflictReview, journal: &ConflictJournal, remote: RemoteFile) -> Result<()> {
        // Copies may already be exposed after discovery of a partial resolution.
        // Serialize with their uploads and saves before examining or installing
        // working contents; never replace an acknowledged newer local save.
        let copy_ids = {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
            let mut ids = journal.copies.iter().map(|copy| mount_entry_id(account, &copy.entry.id).to_owned()).collect::<Vec<_>>();
            ids.sort(); ids.dedup(); ids
        };
        let mut copy_guards = Vec::new();
        for id in &copy_ids {
            anyhow::ensure!(id != entry_id, "Conflict copy aliases the original identity");
            let transfer = self.0.transfers.lock().unwrap().entry((account_id.into(), id.clone())).or_default().clone();
            copy_guards.push(transfer.lock_owned().await);
            let content = self.0.content.lock().unwrap().entry((account_id.into(), id.clone())).or_default().clone();
            copy_guards.push(content.lock_owned().await);
        }
        let inspected = self.0.dependencies.drive.inspect(credentials, &remote.entry.id).await?;
        if inspected != remote {
            let fresh = self.inspect_conflict(account_id, entry_id, credentials).await?;
            self.save_conflict_review(account_id, entry_id, fresh, "Drive changed before completion; explicitly confirm the refreshed review to resume").await?;
            bail!("Drive changed before completion; resolution remains held");
        }
        self.verify_conflict_ancestry(account_id, credentials, &remote.entry.parents[0]).await?;
        anyhow::ensure!(!self.conflict_name_occupied(account_id, &remote.entry, credentials).await?, "The final original filename is occupied by another identity; resolution remains held");
        let actual = digest_file(&self.working_path(account_id, entry_id))?;
        anyhow::ensure!(actual == review.local_digest || (journal.choice == ConflictChoice::KeepDrive && journal.drive_digest.as_ref() == Some(&actual)), "Local contents changed before completion; review again");
        for copy in &journal.copies {
            let completed = copy.completed.as_ref().context("Drive conflict copy is not yet verified")?;
            anyhow::ensure!(self.0.dependencies.drive.inspect(credentials, &completed.entry.id).await? == *completed, "A preserved Drive copy changed; resolution remains held rather than hiding that change");
            anyhow::ensure!(!self.conflict_name_occupied(account_id, &completed.entry, credentials).await?, "Drive conflict-copy name became ambiguous; resolution remains held");
        }
        let source = if journal.choice == ConflictChoice::KeepDrive { journal.drive_source.as_ref().context("Drive snapshot unavailable")? } else { &journal.local_source };
        let mut install_bytes = fs::metadata(self.0.cache.join(source))?.len();
        for copy in &journal.copies { install_bytes = install_bytes.checked_add(fs::metadata(self.0.cache.join(&copy.source))?.len()).context("Conflict copies exceed local storage")?; }
        let _reservation = self.reserve_space(account_id, entry_id, install_bytes, false).await?;
        // Always replace the inode. A pre-resolution writable descriptor cannot
        // later write into the newly chosen data through filesystem_write.
        {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
            for copy in &journal.copies {
                let id = mount_entry_id(account, &copy.entry.id);
                anyhow::ensure!(!account.uploads.iter().any(|upload| upload.entry_id == id && (!matches!(upload.state, UploadState::Uploaded) || upload.generation != upload.committed_generation))
                    && !account.conflicts.iter().any(|conflict| conflict.entry_id == id), "A preserved conflict copy has newer local edits; its pending contents are retained and this resolution remains held");
                let path = self.working_path(account_id, id);
                if path.exists() { anyhow::ensure!(digest_file(&path)? == copy.digest, "A preserved conflict copy has newer local contents; nothing was overwritten"); }
            }
        }
        atomic_install(&self.0.cache.join(source), &self.working_path(account_id, entry_id))?;
        for copy in &journal.copies {
            let state = self.0.state.lock().await;
            let account = state.snapshot.accounts.iter().find(|a| a.identity.id == account_id).context("Unknown account")?;
            atomic_install(&self.0.cache.join(&copy.source), &self.working_path(account_id, mount_entry_id(account, &copy.entry.id)))?;
        }
        let mut state = self.0.state.lock().await;
        let account = state.snapshot.accounts.iter_mut().find(|a| a.identity.id == account_id).context("Unknown account")?;
        let mut copy_names = HashSet::new();
        for copy in &journal.copies {
            let completed = copy.completed.as_ref().context("Drive conflict copy is not yet verified")?;
            let parent = mount_entry_id(account, &completed.entry.parents[0]);
            anyhow::ensure!(copy_names.insert((parent.to_owned(), completed.entry.name.clone())), "Conflict-copy names collide; resolution remains held");
            anyhow::ensure!(!account.listings.iter().filter(|listing| listing.folder_id == parent).flat_map(|listing| &listing.entries).any(|known| known.id != completed.entry.id && known.mount_name() == completed.entry.name)
                && !account.uploads.iter().any(|upload| upload.parent_id == parent && upload.entry_id != completed.entry.id && upload.entry.mount_name() == completed.entry.name), "A local sibling occupied the conflict-copy name; resolution remains held");
        }
        anyhow::ensure!(!discovery::scope_held(account, entry_id), "Discovery uncertainty appeared before completion; installed contents and journal remain protected");
        let generation = account.uploads.iter().find(|u| u.entry_id == entry_id).context("Pending local identity unavailable")?.generation.checked_add(1).context("Local generation exhausted")?;
        publish_resolved(account, entry_id, generation, remote);
        for copy in &journal.copies {
            let id = mount_entry_id(account, &copy.entry.id).to_owned();
            let generation = account.uploads.iter().find(|upload| upload.entry_id == id).map_or(1, |upload| upload.generation.saturating_add(1));
            publish_resolved(account, &id, generation, copy.completed.clone().unwrap());
        }
        account.conflicts.retain(|c| c.entry_id != entry_id);
        for listing in &mut account.listings { listing.refresh_namespace(); }
        state.snapshot.notice = Some(match journal.choice {
            ConflictChoice::KeepLocal => "Conflict resolved: local contents kept on both sides".into(),
            ConflictChoice::KeepDrive => "Conflict resolved: reviewed Drive contents kept on both sides".into(),
            ConflictChoice::KeepBoth => "Conflict resolved: local original and dated Drive conflict copies kept on both sides".into(),
        });
        state.persist()?;
        drop(state);
        for source in std::iter::once(&journal.local_source).chain(journal.drive_source.iter()).chain(journal.copies.iter().map(|copy| &copy.source)) {
            match fs::remove_file(self.0.cache.join(source)) { Ok(()) => {}, Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}, Err(error) => return Err(error.into()) }
        }
        fs::File::open(&self.0.cache)?.sync_all()?;
        self.enqueue_cache_trim(account_id.into());
        self.invalidate_namespace(account_id).await
    }
}

fn ordinary(entry: &Entry) -> bool { !entry.mime_type.is_empty() && !entry.mime_type.starts_with("application/vnd.google-apps.") }

fn linux_name(name: &str) -> bool { !name.is_empty() && name != "." && name != ".." && name.len() <= 255 && !name.contains(['/', '\0']) }

fn same_destination(left: &Entry, right: &Entry) -> bool {
    left.id == right.id && left.name == right.name && left.parents == right.parents && left.mime_type == right.mime_type
}

pub(super) fn digest_file(path: &Path) -> Result<String> {
    let mut file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path)?;
    anyhow::ensure!(file.metadata()?.is_file(), "Protected source is not an ordinary file");
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 { break; }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{digest:x}", digest = digest.finalize()))
}

pub(super) fn durable_copy(source: &Path, destination: &Path) -> Result<()> {
    if destination.exists() {
        anyhow::ensure!(digest_file(source)? == digest_file(destination)?, "Immutable protected source differs; no overwrite permitted");
        return Ok(());
    }
    let partial = destination.with_extension("partial");
    match fs::remove_file(&partial) { Ok(()) => {}, Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}, Err(e) => return Err(e.into()) }
    let mut input = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(source)?;
    let mut output = fs::OpenOptions::new().create_new(true).write(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&partial)?;
    std::io::copy(&mut input, &mut output)?;
    output.flush()?;
    output.sync_all()?;
    fs::rename(partial, destination)?;
    fs::File::open(destination.parent().context("Protected source parent unavailable")?)?.sync_all()?;
    Ok(())
}

pub(super) fn atomic_install(source: &Path, destination: &Path) -> Result<()> {
    let temporary = destination.with_extension("conflict-install");
    match fs::remove_file(&temporary) { Ok(()) => {}, Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}, Err(e) => return Err(e.into()) }
    durable_copy(source, &temporary)?;
    fs::rename(temporary, destination)?;
    fs::File::open(destination.parent().context("Working contents parent unavailable")?)?.sync_all()?;
    Ok(())
}

pub(super) fn publish_resolved(account: &mut Account, entry_id: &str, generation: u64, remote: RemoteFile) {
    let mut local = remote.entry.clone();
    if local.access.is_none() {
        local.access = account.listings.iter().flat_map(|listing| &listing.entries).find(|entry| entry.id == entry_id).and_then(|entry| entry.access.clone());
    }
    local.id = entry_id.into();
    local.parents = local.parents.iter().map(|id| mount_entry_id(account, id).to_owned()).collect();
    let parent = local.parents[0].clone();
    account.uploads.retain(|u| u.entry_id != entry_id);
    account.uploads.push(PendingUpload {
        entry_id: entry_id.into(), remote_id: Some(remote.entry.id.clone()), parent_id: parent.clone(), generation,
        committed_generation: generation, state: UploadState::Uploaded, baseline: Some(remote.clone()), entry: local.clone(),
        attempt_generation: None, write_denied: false,
    });
    account.remote_files.retain(|r| r.entry.id != remote.entry.id);
    account.remote_files.push(remote);
    account.downloads.retain(|d| d.entry_id != entry_id);
    account.pending_deletions.retain(|e| e.id != entry_id);
    for listing in &mut account.listings {
        listing.entries.retain(|e| e.id != entry_id);
        if listing.folder_id == parent {
            // Resolution verified this destination's siblings even if a
            // concurrent refresh has not yet completed its changes replay.
            listing.verified_names.insert(local.id.clone(), local.name.clone());
            listing.entries.push(local.clone());
        }
    }
}

fn conflict_copy_name(name: &str, occupied: &HashSet<String>) -> String {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let mut timestamp = seconds.min(i64::MAX as u64) as libc::time_t;
    let mut date: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::gmtime_r(&mut timestamp, &mut date); }
    let day = format!("{:04}-{:02}-{:02}", date.tm_year + 1900, date.tm_mon + 1, date.tm_mday);
    let sanitized = name.replace(['/', '\0'], "_");
    for counter in 1u64.. {
        let suffix = if counter == 1 { format!(" (Drive conflict {day})") } else { format!(" (Drive conflict {day} {counter})") };
        let mut end = sanitized.len().min(255 - suffix.len());
        while !sanitized.is_char_boundary(end) { end -= 1; }
        let candidate = format!("{}{suffix}", &sanitized[..end]);
        if !occupied.contains(&candidate) { return candidate; }
    }
    unreachable!("finite sibling inventory cannot occupy every counter")
}
