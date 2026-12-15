use std::process::Command;

use syncjetty::{
    Account, ContentState, Discovery, Download, Entry, Identity, Listing, MountState,
    ConflictChoice, ConflictCopy, ConflictJournal, ConflictReview, PendingConflict, PendingUpload, RemoteFile, Snapshot, UploadState,
};

// Compile against the production model so public-status schema changes reach Python.
fn account_snapshot() -> Snapshot {
    let entry = Entry { shortcut: None, id: "entry-b".into(), name: "entry-b".into(), mime_type: "text/plain".into(),
    parents: vec!["root".into()], modified_time: Some("2026-11-30T10:00:00Z".into()),
    size: Some("1".into()), version: Some("2".into()),
    content_revision: None,
    access: Some(syncjetty::EntryAccess { shared_with_me: true, owners: vec!["owner@example.invalid".into()], can_edit: false, can_add_children: false }), };
    let mut entries = vec![entry.clone(), Entry { id: "entry-a".into(), name: "entry-a".into(), ..entry.clone() }];
    for (id, mime_type) in [
        ("native-doc", "application/vnd.google-apps.document"),
        ("native-sheet", "application/vnd.google-apps.spreadsheet"),
        ("native-slides", "application/vnd.google-apps.presentation"),
    ] {
        entries.push(Entry { shortcut: None, id: id.into(), name: id.into(), mime_type: mime_type.into(),
        size: None, version: None, modified_time: None, ..entry.clone() });
    }
    let remote = RemoteFile {
        entry: entry.clone(), revision: "reviewed-etag".into(),
        can_edit: true, can_add_children: false,
    };
    let upload = PendingUpload {
        entry_id: entry.id.clone(), remote_id: Some(entry.id.clone()), parent_id: "root".into(),
        generation: 2, state: UploadState::Failed("Permission denied".into()),
        baseline: Some(remote.clone()), entry: entry.clone(), committed_generation: 1,
        attempt_generation: Some(2), write_denied: true,
    };
    let identity = Identity {
        id: "account-1".into(), email: "test@example.invalid".into(),
        name: "Dedicated test".into(), root_id: "root".into(),
    };
    let export = syncjetty::DisconnectExport {
        destination: "/private/recovery".into(), manifest_digest: "manifest-digest".into(),
    };
    Snapshot {
        accounts: vec![Account {
            identity: identity.clone(),
            mount_path: "/private/test-drive".into(), cache_bytes: 1024,
            activated: true, needs_reconnect: false, work_offline: false, mount: MountState::Unmounted,
            paused: false, checking: false, last_successful_check: None, check_error: None,
            mount_identity: Some((42, 17)),
            downloads: vec![Download {
                entry_id: "entry-a".into(), version: Some("2".into()),
                state: ContentState::Cached { bytes: 1 },
                completed_entry: Some(entry.clone()),
            }, Download {
                entry_id: "evicted-entry".into(), version: Some("1".into()),
                state: ContentState::Evicted, completed_entry: None,
            }],
            listings: vec![Listing {
                folder_id: "root".into(), state: Discovery::Partial,
                next_page: Some("page-2".into()), last_success: Some(10), incomplete: true,
                change_cursor: Some("cursor-1".into()), retry_cursor: None, replay_pending: false,
                namespace_verified: true, duplicate_names: Default::default(),
                verified_names: entries.iter().map(|item| (item.id.clone(), item.name.clone())).collect(),
                represented_collisions: ["report.gdoc".into()].into_iter().collect(), entries,
            }],
            uploads: vec![upload.clone(), PendingUpload {
                entry_id: "local-create".into(), remote_id: None, generation: 1,
                state: UploadState::Pending, baseline: None, committed_generation: 0,
                attempt_generation: None, write_denied: false,
                entry: Entry { id: "local-create".into(), name: "new-file".into(), ..entry },
                ..upload
            }],
            conflicts: vec![PendingConflict {
                entry_id: "entry-b".into(), reason: "Remote edit".into(),
                deletion_review: None, deletion_journal: None,
                review: Some(ConflictReview { local: remote.entry.clone(), local_generation: 2, local_digest: "local-digest".into(), remote: remote.clone() }),
                journal: Some(ConflictJournal {
                    choice: ConflictChoice::KeepBoth,
                    original: ConflictReview { local: remote.entry.clone(), local_generation: 2, local_digest: "local-digest".into(), remote: remote.clone() },
                    local_source: "local-source".into(), drive_source: Some("drive-source".into()), drive_digest: Some("drive-digest".into()),
                    drive_remote: Some(remote.clone()), original_attempt: Some(remote.clone()), original_result: None,
                    rename_from: None, rename_result: None,
                    copies: vec![ConflictCopy { source: "drive-source".into(), digest: "drive-digest".into(), remote: remote.clone(),
                        entry: remote.entry.clone(), attempted: true, completed: None }],
                }),
            }],
            remote_files: vec![remote.clone()],
            discovery_holds: Default::default(), pending_deletions: vec![], cached_entries: vec![],
            cache_usage: syncjetty::CacheUsage { evictable_bytes: 10, protected_bytes: 20, reclaimable_bytes: 5 },
            cache_access: [("cached-content".into(), 7)].into_iter().collect(),
            shortcut_targets: vec![], shortcut_errors: Default::default(), pinned_shortcuts: vec![],
            pins: vec![syncjetty::FilePin { entry_id: "entry-b".into(), state: syncjetty::PinState::Error("Partial folder availability".into()), progress: Some(syncjetty::PinProgress {
                entries: vec![syncjetty::PinEntry { entry_id: "entry-b".into(), state: syncjetty::PinState::Available { bytes: 1 } }],
                exceptions: vec![syncjetty::PinException { entry_id: "native-doc".into(), reason: "Browser only".into() }],
                discovery_complete: true,
            }) }],
            namespace_changes: vec![syncjetty::PendingNamespace {
                entry_id: "entry-b".into(), original: remote.entry.clone(), baseline: Some(remote.clone()),
                desired: None, error: Some("Remote edit requires review".into()), attempted: false, observed: Some(remote),
            }],
        }],
        authorizing: false, authorization_operation: None, authorization_reservation: None, authorization_outcomes: vec![], notice: None,
        notifications: syncjetty::notifications::DeliveryState {
            status: "Desktop notifications available".into(),
            problems: vec![
                syncjetty::notifications::Problem {
                    key: "[\"account-1\",\"upload\",\"entry-b\"]".into(),
                    account_id: "account-1".into(), account_email: "test@example.invalid".into(),
                    kind: "upload".into(), reason: "Local bytes are retained".into(),
                    entry_id: Some("entry-b".into()), outcome: syncjetty::notifications::Outcome::Accepted,
                    native_id: Some(42), server_owner: Some(":1.27".into()),
                },
                syncjetty::notifications::Problem {
                    key: "[\"account-1\",\"mount\",null]".into(),
                    account_id: "account-1".into(), account_email: "test@example.invalid".into(),
                    kind: "mount".into(), reason: "Review mount permissions".into(),
                    entry_id: None, outcome: syncjetty::notifications::Outcome::Pending,
                    native_id: None, server_owner: None,
                },
            ],
        },
        disconnect_reviews: vec![syncjetty::DisconnectReview {
            identity: identity.clone(), mount_path: "/private/test-drive".into(),
            mount: MountState::Failed("Busy files retain the drive".into()),
            pending_uploads: 2, conflicts: 1, namespace_changes: 1,
            revision: "disconnect-revision".into(), export: Some(export.clone()), removing: true,
        }],
        disconnect_removals: vec![syncjetty::DisconnectRemoval {
            identity, revision: "disconnect-revision".into(), export: Some(export),
            cache_files: vec!["pending-content".into()], credentials_removed: false,
        }],
        drive_presentation_error: Some("Desktop device publication unavailable".into()),
        drive_unmount_errors: [("account-1".into(), "Busy files retain the drive".into())].into(),
    }
}

fn authorization_snapshots() -> serde_json::Value {
    let mut snapshots = serde_json::Map::new();
    for (name, reconnect) in [("connect", None), ("reconnect", Some("account-1"))] {
        let operation = syncjetty::AuthorizationOperation {
            id: format!("{name}-operation"), reconnect: reconnect.map(str::to_owned),
        };
        let mut active = account_snapshot();
        active.authorizing = true;
        active.authorization_operation = Some(operation.clone());
        snapshots.insert(name.into(), serde_json::to_value(active).unwrap());
        let mut reserved = account_snapshot();
        reserved.authorization_reservation = Some(operation);
        snapshots.insert(format!("{name}-reservation"), serde_json::to_value(reserved).unwrap());
    }
    let mut settled = account_snapshot();
    settled.authorization_outcomes = vec![
        syncjetty::AuthorizationOutcome {
            operation_id: "connect-success".into(), account_id: Some("account-1".into()), notice: None,
        },
        syncjetty::AuthorizationOutcome {
            operation_id: "reconnect-success".into(), account_id: Some("account-1".into()), notice: None,
        },
        syncjetty::AuthorizationOutcome {
            operation_id: "connect-failed".into(), account_id: None,
            notice: Some("Authorization failed: consent denied".into()),
        },
        syncjetty::AuthorizationOutcome {
            operation_id: "reconnect-cancelled".into(), account_id: None,
            notice: Some("Authorization cancelled".into()),
        },
    ];
    snapshots.insert("settled".into(), serde_json::to_value(settled).unwrap());
    serde_json::Value::Object(snapshots)
}

#[test]
fn acceptance_steps_stop_on_failure() {
    let output = Command::new("python3")
        .args(["-m", "unittest", "discover", "-s", "tests/acceptance", "-v"])
        .env("SYNCJETTY_ACCEPTANCE_BINARY", env!("CARGO_BIN_EXE_syncjetty"))
        .env("SYNCJETTY_ACCEPTANCE_SNAPSHOT", serde_json::to_string(&account_snapshot()).unwrap())
        .env("SYNCJETTY_ACCEPTANCE_AUTHORIZATION_SNAPSHOTS", authorization_snapshots().to_string())
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .output().unwrap();
    println!("{}", String::from_utf8_lossy(&output.stdout));
    eprintln!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "acceptance runner regressions failed");
}
