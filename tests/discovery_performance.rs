mod support;
#[path = "support/discovery.rs"]
mod discovery_support;
use discovery_support::*;
use syncjetty::*;

// Engine control/state is the seam: a deep subtree removal must not remove a
// similarly named sibling, and ambiguous scope loss must survive a restart.
#[tokio::test]
async fn deep_scope_loss_retains_descendants_until_positive_confirmation() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("state");
    let cloud = Cloud::new();
    {
        let mut state = cloud.0.lock().unwrap();
        for (id, parent, folder) in [("deep", "folder", true), ("leaf", "deep", false), ("sibling", "root", false)] {
            state.items.insert(id.into(), Item { metadata: RemoteFile { entry: entry(id, id, parent, folder), revision: "etag-1".into(), can_edit: true, can_add_children: folder }, bytes: if folder { vec![] } else { ORIGINAL.to_vec() } });
        }
    }
    let engine = open(&database, &cloud);
    connect_metadata(&engine, &temp.path().join("mount")).await;
    for folder in ["root", "folder", "deep"] { browse(&engine, folder, false).await; }
    cloud.remove("folder", false);
    let held = browse(&engine, "root", false).await;
    assert_eq!(ids(&held, "deep"), ["leaf"]);
    assert!(ids(&held, "root").contains(&"sibling".into()));
    assert!(!held.accounts[0].discovery_holds.is_empty());
    assert!(engine.shutdown().await);
    drop(engine);
    let engine = open(&database, &cloud);
    let retained = engine.command(Command::Snapshot).await.unwrap();
    assert_eq!(ids(&retained, "deep"), ["leaf"]);
    assert!(retained.accounts[0].uploads.is_empty());
    // A later positively confirmed deletion removes exactly its reachable
    // descendants, while an unrelated identity remains present and durable.
    {
        let mut state = cloud.0.lock().unwrap();
        state.items.insert("folder".into(), Item { metadata: RemoteFile { entry: entry("folder", "Folder", "root", true), revision: "etag-1".into(), can_edit: true, can_add_children: true }, bytes: vec![] });
    }
    cloud.remove("folder", true);
    let confirmed = browse(&engine, "root", false).await;
    assert!(!ids(&confirmed, "root").contains(&"folder".into()));
    assert!(ids(&confirmed, "root").contains(&"sibling".into()));
    assert!(confirmed.accounts[0].listings.iter().all(|listing| listing.folder_id != "folder" && listing.folder_id != "deep"));
    assert!(engine.shutdown().await);
}
