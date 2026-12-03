#[path = "support/discovery.rs"]
mod discovery_support;
mod support;
#[path = "support/performance.rs"]
mod performance_support;
use performance_support::*;
use serde_json::{Value, json};
use std::{collections::HashSet, io::{Read, Write}, path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};
use syncjetty::*;

fn entry(id: String, name: String, parent: String, folder: bool, size: u64) -> Entry {
    Entry { id, name, parents: vec![parent], mime_type: if folder { "application/vnd.google-apps.folder" } else { "application/octet-stream" }.into(), modified_time: None, size: (!folder).then(|| size.to_string()), version: None, content_revision: None, access: None, shortcut: None }
}
async fn wait(engine: &Engine, seconds: u64, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    tokio::time::timeout(Duration::from_secs(seconds), async {
        loop {
            let state = engine.command(Command::Snapshot).await.unwrap();
            if ready(&state) { return state; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.expect("benchmark public-state deadline exceeded; evidence retained")
}
async fn check(engine: &Engine, account: &str) -> Snapshot {
    engine.command(Command::SyncNow { account_id: account.into() }).await.unwrap();
    wait(engine, 1800, |state| !state.accounts[0].checking).await
}
fn report(recorder: &Recorder, phase: &str, start: Instant, target_ms: Option<f64>, conditions_valid: bool) {
    let elapsed = start.elapsed().as_secs_f64() * 1000.;
    let valid = conditions_valid && !recorder.invalid();
    recorder.event(json!({"kind":"phase", "phase":phase, "elapsed_ms":elapsed, "target_ms":target_ms,
        "finished_unix":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64(),
        "outcome":if target_ms.is_none() { "measured" } else if !valid { "invalid-conditions" } else if elapsed <= target_ms.unwrap() { "within-target" } else { "missed-target" },
        "conditions_valid":valid, "counters":recorder.totals()}));
}
async fn provision(drive: &ScopedDrive, c: &Credentials, parent: &str, name: &str, folder: bool, source: &Path) -> RemoteFile {
    let id = drive.reserve_id(c).await.unwrap();
    let item = entry(id, name.into(), parent.into(), folder, if folder { 0 } else { std::fs::metadata(source).unwrap().len() });
    // Persist the reserved identity BEFORE the network mutation, including failures.
    drive.remember(&item);
    drive.provision(c, &UploadRequest { entry:item, expected_revision:None }, source).await.unwrap()
}
fn source(path: &Path, bytes: u64) {
    let mut output = std::fs::OpenOptions::new().create_new(true).write(true).open(path).unwrap();
    let block = [0x5a; 64 * 1024];
    let mut remaining = bytes;
    while remaining > 0 { let count = remaining.min(block.len() as u64) as usize; output.write_all(&block[..count]).unwrap(); remaining -= count as u64; }
    output.sync_all().unwrap();
}
fn read_verified(path: &Path, expected: u64, byte: u8) {
    let mut file = std::fs::File::open(path).unwrap();
    let mut block = [0; 64 * 1024]; let mut total = 0;
    loop { let count = file.read(&mut block).unwrap(); if count == 0 { break; } assert!(block[..count].iter().all(|value| *value == byte)); total += count as u64; }
    assert_eq!(total, expected);
}

#[test]
fn concurrent_fixture_intents_remain_complete_before_mutation() {
    let temp = tempfile::tempdir().unwrap();
    let journal_path = temp.path().join("owned-identities.jsonl");
    let cloud = discovery_support::Cloud::new();
    let credentials = Credentials { access_token:"alice".into(),refresh_token:"alice-refresh".into() };
    let drive = ScopedDrive {
        inner:cloud.clone(), identity:Identity { id:"alice".into(),name:"Journal test".into(),email:"alice@example.test".into(),root_id:"root".into() },
        credentials, root:"root".into(), owned:Mutex::new(HashSet::new()),
        recorder:Recorder::new(&temp.path().join("events.jsonl")), block_uploads:AtomicBool::new(false),unavailable:AtomicBool::new(false),
        journal:Mutex::new(std::fs::OpenOptions::new().create_new(true).append(true).open(&journal_path).unwrap()),
    };
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for worker in 0..8 {
            let drive = &drive; let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                for index in 0..4 {
                    drive.remember(&entry(format!("reserved-{worker}-{index}"),format!("quoted-\"-\\-{}-{worker}-{index}","x".repeat(128)),"root".into(),false,1024));
                }
            });
        }
    });
    let records = std::fs::read_to_string(journal_path).unwrap().lines().map(|line| serde_json::from_str::<Value>(line).unwrap()).collect::<Vec<_>>();
    assert_eq!(records.len(),32);
    for worker in 0..8 {
        for index in 0..4 {
            let id = format!("reserved-{worker}-{index}");
            let matching = records.iter().filter(|record| record["id"] == id).collect::<Vec<_>>();
            assert_eq!(matching.len(),1);
            assert_eq!(matching[0]["parent"],json!(["root"]));
            assert_eq!(matching[0]["folder"],false);
            assert_eq!(matching[0]["name"],format!("quoted-\"-\\-{}-{worker}-{index}","x".repeat(128)));
            assert!(drive.owned.lock().unwrap().contains(&id));
            assert!(!cloud.0.lock().unwrap().items.contains_key(&id),"intent must exist before provider mutation");
        }
    }
}

struct InterruptedCreate {
    cloud: Arc<discovery_support::Cloud>,
    missing: bool,
    race: bool,
    mutations: std::sync::atomic::AtomicUsize,
}
#[async_trait::async_trait]
impl Drive for InterruptedCreate {
    async fn authorize(&self, cancel: tokio_util::sync::CancellationToken) -> Result<(Identity, Credentials), ProviderError> { self.cloud.authorize(cancel).await }
    async fn refresh(&self, c: &Credentials) -> Result<Credentials, ProviderError> { self.cloud.refresh(c).await }
    async fn verify_scope(&self, c: &Credentials, folder: &str) -> Result<(), ProviderError> { self.cloud.verify_scope(c, folder).await }
    async fn list(&self, c: &Credentials, folder: &str, page: Option<&str>) -> Result<Page, ProviderError> { self.cloud.list(c, folder, page).await }
    async fn start_changes(&self, c: &Credentials) -> Result<String, ProviderError> { self.cloud.start_changes(c).await }
    async fn changes(&self, c: &Credentials, cursor: &str) -> Result<ChangesPage, ProviderError> { self.cloud.changes(c, cursor).await }
    async fn upload(&self, _: &Credentials, _: &UploadRequest, _: &Path) -> Result<RemoteFile, ProviderError> {
        self.mutations.fetch_add(1, Ordering::SeqCst);
        Err(ProviderError::Conflict)
    }
    async fn inspect(&self, c: &Credentials, id: &str) -> Result<RemoteFile, ProviderError> {
        if self.missing { return Err(ProviderError::NotFound); }
        self.cloud.inspect(c, id).await
    }
    async fn download(&self, c: &Credentials, entry: &Entry, destination: &Path) -> Result<(), ProviderError> {
        self.cloud.download(c, entry, destination).await?;
        if self.race { self.cloud.move_to(&entry.id, "renamed-during-verification.bin", "root"); }
        Ok(())
    }
}

#[tokio::test]
async fn provisioning_conflict_requires_exact_committed_identity_metadata_and_bytes() {
    for changed in ["none", "bytes", "name", "parent", "missing", "race", "size", "mime", "validator", "unowned"] {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        std::fs::write(&source, b"expected\0bytes").unwrap();
        let cloud = discovery_support::Cloud::new();
        let c = Credentials { access_token:"alice".into(), refresh_token:"alice-refresh".into() };
        let expected = entry("reserved-1".into(), "fixture.bin".into(), "root".into(), false, 14);
        let request = UploadRequest { entry:expected.clone(), expected_revision:None };
        cloud.upload(&c, &request, &source).await.unwrap();
        {
            let mut state = cloud.0.lock().unwrap();
            let item = state.items.get_mut("reserved-1").unwrap();
            match changed {
                "bytes" => item.bytes = b"differentbytes".to_vec(),
                "name" => item.metadata.entry.name = "other.bin".into(),
                "parent" => item.metadata.entry.parents = vec!["elsewhere".into()],
                "size" => item.metadata.entry.size = Some("15".into()),
                "mime" => item.metadata.entry.mime_type = "text/plain".into(),
                "validator" => item.metadata.revision.clear(),
                _ => {},
            }
        }
        let interrupted = Arc::new(InterruptedCreate { cloud:cloud.clone(), missing:changed == "missing", race:changed == "race", mutations:std::sync::atomic::AtomicUsize::new(0) });
        let drive = ScopedDrive {
            inner:interrupted.clone(), identity:Identity { id:"alice".into(), name:"Alice".into(), email:"alice@example.test".into(), root_id:"root".into() },
            credentials:c.clone(), root:"root".into(), owned:Mutex::new(HashSet::from(["root".into()])),
            recorder:Recorder::new(&temp.path().join("events.jsonl")), block_uploads:AtomicBool::new(false), unavailable:AtomicBool::new(false),
            journal:Mutex::new(std::fs::OpenOptions::new().create_new(true).append(true).open(temp.path().join("owned-identities.jsonl")).unwrap()),
        };
        if changed != "unowned" { drive.remember(&expected); }
        let result = drive.provision(&c, &request, &source).await;
        assert_eq!(interrupted.mutations.load(Ordering::SeqCst), usize::from(changed != "unowned"), "no repeated mutations for {changed}");
        if changed == "none" {
            let committed = result.unwrap();
            assert_eq!(committed.entry.id, "reserved-1");
            assert_eq!(cloud.item("reserved-1").bytes, b"expected\0bytes");
            let totals = drive.recorder.totals();
            assert_eq!(totals["completed_download_content_bytes"], 14);
            assert_eq!(totals["completed_upload_content_bytes"], 14);
            assert_eq!(totals["provider_operations"]["reconcile_download"], 1);
            assert_eq!(totals["provider_operations"]["reconcile_inspect"], 2);
            let events = std::fs::read_to_string(temp.path().join("events.jsonl")).unwrap();
            assert!(events.lines().map(|line| serde_json::from_str::<Value>(line).unwrap())
                .any(|event| event["kind"] == "provisioning_reconciliation" && event["mutation_retried"] == false));
        } else {
            assert!(result.is_err(), "must not adopt {changed}");
        }
    }
}

fn retained_fixture(path: &Path, account: &Identity, full: bool) -> (Entry, Vec<Entry>, Vec<Entry>) {
    let conditions: Value = serde_json::from_slice(&std::fs::read(path.join("conditions.json")).unwrap()).unwrap();
    assert_eq!(conditions["provider"], "real-provider");
    assert_eq!(conditions["size"], if full { "full" } else { "micro" });
    let original: Identity = serde_json::from_slice(&std::fs::read(path.join("identity.json")).unwrap()).unwrap();
    assert_eq!(original.id, account.id);
    assert_eq!(original.root_id, account.root_id);
    let events = std::fs::read_to_string(path.join("events.jsonl")).unwrap();
    assert!(events.lines().map(|line| serde_json::from_str::<Value>(line).unwrap())
        .any(|event| event["kind"] == "phase" && event["phase"] == "provisioning" && event["outcome"] == "measured"), "fixture provisioning must have completed");
    let root: Entry = serde_json::from_slice(&std::fs::read(path.join("root-intent.json")).unwrap()).unwrap();
    assert!(root.is_folder() && root.parents == [account.root_id.clone()]);
    let journal = std::fs::read_to_string(path.join("owned-identities.jsonl")).unwrap();
    let mut names = std::collections::HashMap::<String, Value>::new();
    let mut ids = HashSet::new();
    for line in journal.lines() {
        let record: Value = serde_json::from_str(line).unwrap();
        let name = record["name"].as_str().unwrap().to_owned();
        if let Some(previous) = names.get(&name) { assert_eq!(previous, &record, "conflicting fixture intents"); }
        else { assert!(ids.insert(record["id"].as_str().unwrap().to_owned()), "duplicate identity"); names.insert(name, record); }
    }
    let mut take = |name: &str, parent: &str, folder: bool, size: u64| {
        let record = names.remove(name).expect("missing fixture intent");
        assert_eq!(record["parent"], json!([parent]));
        assert_eq!(record["folder"], folder);
        entry(record["id"].as_str().unwrap().into(), name.into(), parent.into(), folder, size)
    };
    assert_eq!(take(&root.name, &account.root_id, true, 0).id, root.id);
    let folders = if full { 10 } else { 2 };
    let dirs: Vec<_> = (0..folders).map(|i| take(&format!("small-{i:02}"), &root.id, true, 0)).collect();
    let mut files: Vec<_> = (0..if full { 10_000 } else { 20 }).map(|i| take(&format!("file-{i:05}.bin"), &dirs[i % folders].id, false, 1024)).collect();
    for (i, size) in if full { [8*1024*1024,16*1024*1024,32*1024*1024] } else { [8192,16384,32768] }.into_iter().enumerate() {
        files.push(take(&format!("large-{i}.bin"), &root.id, false, size));
    }
    assert!(names.is_empty(), "unexpected fixture identities");
    (root, dirs, files)
}

#[test]
fn retained_fixture_rejects_incomplete_foreign_and_ambiguous_intents() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path();
    let account = Identity { id:"alice".into(), name:"Alice".into(), email:"alice@example.test".into(), root_id:"root".into() };
    std::fs::write(path.join("identity.json"),serde_json::to_vec(&account).unwrap()).unwrap();
    std::fs::write(path.join("conditions.json"),br#"{"provider":"real-provider","size":"micro"}"#).unwrap();
    let events = "{\"kind\":\"phase\",\"phase\":\"provisioning\",\"outcome\":\"measured\"}\n";
    std::fs::write(path.join("events.jsonl"),events).unwrap();
    let root = entry("fixture".into(),"disposable".into(),"root".into(),true,0);
    std::fs::write(path.join("root-intent.json"),serde_json::to_vec(&root).unwrap()).unwrap();
    let dirs: Vec<_> = (0..2).map(|i| entry(format!("dir-{i}"),format!("small-{i:02}"),root.id.clone(),true,0)).collect();
    let mut entries = vec![root]; entries.extend(dirs.iter().cloned());
    for i in 0..20 { entries.push(entry(format!("file-{i}"),format!("file-{i:05}.bin"),dirs[i%2].id.clone(),false,1024)); }
    for i in 0..3 { entries.push(entry(format!("large-{i}"),format!("large-{i}.bin"),"fixture".into(),false,8192 << i)); }
    let journal: String = entries.iter().map(|e| format!("{}\n",json!({"id":e.id,"parent":e.parents,"folder":e.is_folder(),"name":e.name}))).collect();
    std::fs::write(path.join("owned-identities.jsonl"),&journal).unwrap();
    let (_, dirs, files) = retained_fixture(path,&account,false);
    assert_eq!(dirs.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),["dir-0","dir-1"]);
    assert_eq!(files.iter().find(|e| e.name == "file-00000.bin").unwrap().id,"file-0");
    assert_eq!(files.iter().find(|e| e.name == "large-2.bin").unwrap().size.as_deref(),Some("32768"));
    let foreign = Identity { id:"other".into(),..account.clone() };
    assert!(std::panic::catch_unwind(|| retained_fixture(path,&foreign,false)).is_err());
    std::fs::write(path.join("events.jsonl"),"").unwrap();
    assert!(std::panic::catch_unwind(|| retained_fixture(path,&account,false)).is_err());
    std::fs::write(path.join("events.jsonl"),events).unwrap();
    std::fs::write(path.join("owned-identities.jsonl"),format!("{journal}{}\n",json!({"id":"other","parent":["dir-0"],"folder":false,"name":"file-00000.bin"}))).unwrap();
    assert!(std::panic::catch_unwind(|| retained_fixture(path,&account,false)).is_err());
}

/// Opt-in because it mounts real FUSE and the live mode writes authorized Drive
/// storage. scripts/discovery_benchmark.py owns process/environment isolation.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "explicit disposable-storage performance scenario"]
async fn discovery_workload() {
    let run = PathBuf::from(std::env::var_os("SYNCJETTY_BENCH_RUN").expect("use benchmark harness"));
    let live = std::env::var("SYNCJETTY_BENCH_PROVIDER").unwrap() == "real-provider";
    let full = std::env::var("SYNCJETTY_BENCH_SIZE").unwrap() == "full";
    let resume = std::env::var_os("SYNCJETTY_BENCH_RESUME").map(PathBuf::from);
    assert!(resume.is_none() || live, "only real-provider fixtures may resume");
    let bulk = std::env::var("SYNCJETTY_BENCH_BULK_DOWNLOADS").as_deref() == Ok("yes");
    let conditions: Value = serde_json::from_slice(&std::fs::read(run.join("conditions.json")).unwrap()).unwrap();
    let valid = conditions["online"] == true && conditions["idle"] == true && conditions["unthrottled"] == true && conditions["load"] == "idle";
    let recorder = Recorder::new(&run.join("events.jsonl"));
    let small_count = if full { 10_000 } else { 20 };
    let folders = if full { 10 } else { 2 };
    let large_sizes: Vec<u64> = if full { vec![8*1024*1024,16*1024*1024,32*1024*1024] } else { vec![8192,16384,32768] };
    let mut sources = vec![run.join("small.bin")]; source(&sources[0],1024);
    for (index, size) in large_sizes.iter().enumerate() { let path = run.join(format!("large-{index}.bin")); source(&path,*size); sources.push(path); }
    let (inner, identity, credentials): (Arc<dyn Drive>, Identity, Credentials) = if live {
        let identity: Identity = serde_json::from_slice(&std::fs::read(run.join("identity.json")).unwrap()).unwrap();
        assert_eq!(identity.email, "syncjetty@gmail.com", "only designated authorized account");
        let google = Arc::new(google::Google::new().unwrap());
        let credentials = google::SecretService.load(&identity.id).unwrap();
        let credentials = recorder.call("refresh",0,0,google.refresh(&credentials)).await.unwrap();
        let parent = recorder.call("verify_account_root",0,0,google.inspect(&credentials,&identity.root_id)).await.unwrap();
        assert!(parent.entry.is_folder() && parent.can_add_children);
        (google,identity,credentials)
    } else {
        let cloud = discovery_support::Cloud::new();
        cloud.0.lock().unwrap().items.retain(|id,_| id == "root");
        (cloud,Identity { id:"alice".into(),name:"Controlled benchmark".into(),email:"alice@example.test".into(),root_id:"root".into() },Credentials { access_token:"alice".into(),refresh_token:"alice-refresh".into() })
    };
    recorder.event(json!({"kind":"fixture", "evidence":if live {"real-provider"} else {"controlled-adapter"},"small_files":small_count,"small_bytes_each":1024,"large_bytes":large_sizes,"folders_below_root":folders,"conditions":conditions}));
    let retained = resume.as_ref().map(|path| retained_fixture(path, &identity, full));
    recorder.begin(if retained.is_some() { "fixture_resume" } else { "provisioning" }); let start = Instant::now();
    let root = if let Some((expected, _, _)) = &retained {
        let current = recorder.call("verify_disposable_root",0,0,inner.inspect(&credentials,&expected.id)).await.unwrap();
        assert!(current.entry.is_folder() && current.entry.name == expected.name && current.entry.parents == expected.parents && current.can_add_children);
        current
    } else {
        let root_id = recorder.call("reserve_root",0,0,inner.reserve_id(&credentials)).await.unwrap();
        let root_entry = entry(root_id,format!("syncjetty-benchmark-{}",std::env::var("SYNCJETTY_BENCH_ID").unwrap()),identity.root_id.clone(),true,0);
        let mut root_intent = std::fs::OpenOptions::new().create_new(true).write(true).open(run.join("root-intent.json")).unwrap();
        root_intent.write_all(&serde_json::to_vec(&root_entry).unwrap()).unwrap();
        root_intent.sync_all().unwrap();
        std::fs::File::open(&run).unwrap().sync_all().unwrap();
        recorder.call("create_disposable_root",0,0,inner.upload(&credentials,&UploadRequest { entry:root_entry,expected_revision:None },&sources[0])).await.unwrap()
    };
    let root_id = root.entry.id.clone();
    let mut scoped_identity = identity.clone(); scoped_identity.root_id = root_id.clone();
    let journal = std::fs::OpenOptions::new().create_new(true).append(true).open(run.join("owned-identities.jsonl")).unwrap();
    journal.sync_all().unwrap();
    std::fs::File::open(&run).unwrap().sync_all().unwrap();
    let drive = Arc::new(ScopedDrive { inner,identity:scoped_identity,credentials:credentials.clone(),root:root_id.clone(),owned:Mutex::new(HashSet::from([root_id.clone()])),recorder:recorder.clone(),block_uploads:AtomicBool::new(false),unavailable:AtomicBool::new(false),journal:Mutex::new(journal) });
    drive.remember(&root.entry);
    let (dirs, mut files) = if let Some((_, dirs, files)) = retained {
        for item in dirs.iter().chain(files.iter()) { drive.remember(item); }
        (dirs, files)
    } else {
        let mut dirs = Vec::new();
        for index in 0..folders { dirs.push(provision(&drive,&credentials,&root_id,&format!("small-{index:02}"),true,&sources[0]).await.entry); }
        let mut files = Vec::new();
        let mut tasks = tokio::task::JoinSet::new();
        for index in 0..small_count {
            let drive = drive.clone(); let c = credentials.clone(); let parent = dirs[index % folders].id.clone(); let path = sources[0].clone();
            tasks.spawn(async move { provision(&drive,&c,&parent,&format!("file-{index:05}.bin"),false,&path).await.entry });
            if tasks.len() >= 8 { files.push(tasks.join_next().await.unwrap().unwrap()); }
        }
        while let Some(result) = tasks.join_next().await { files.push(result.unwrap()); }
        for index in 0..3 { files.push(provision(&drive,&credentials,&root_id,&format!("large-{index}.bin"),false,&sources[index+1]).await.entry); }
        (dirs, files)
    };
    files.sort_by(|left,right| left.name.cmp(&right.name));
    report(&recorder,if resume.is_some() { "fixture_resume" } else { "provisioning" },start,None,valid);
    let vault = Arc::new(Vault(Mutex::new(credentials.clone())));
    let database = run.join("metadata.sqlite");
    let engine = Engine::open(&database,Dependencies { drive:drive.clone(),credentials:vault.clone() }).unwrap();
    engine.command(Command::Connect { reconnect:None }).await.unwrap();
    wait(&engine,30,|snapshot| !snapshot.authorizing).await;
    recorder.begin("metadata_activation"); let start = Instant::now();
    let mount = run.join("mount");
    engine.command(Command::Activate { account_id:identity.id.clone(),mount_path:mount.clone(),cache_bytes:DEFAULT_CACHE_BYTES,accept_deletion:true }).await.unwrap();
    let mounted = wait(&engine,30,|snapshot| matches!(snapshot.accounts[0].mount,MountState::Mounted|MountState::Failed(_))).await;
    assert_eq!(mounted.accounts[0].mount,MountState::Mounted,"real FUSE required");
    let inventory = check(&engine,&identity.id).await;
    assert!(inventory.accounts[0].check_error.is_none(),"incomplete initial discovery");
    for folder in std::iter::once(&root.entry).chain(dirs.iter()) {
        let listing = inventory.accounts[0].listings.iter().find(|listing| listing.folder_id == folder.id).unwrap();
        assert_eq!(listing.state,Discovery::Complete);
        assert!(!listing.incomplete && listing.next_page.is_none() && !listing.replay_pending);
        let expected = files.iter().filter(|file| file.parents.contains(&folder.id)).count() + if folder.id == root_id { folders } else { 0 };
        assert_eq!(listing.entries.iter().filter(|entry| entry.id != SHARED_FOLDER_ID && entry.id != SHARED_DRIVES_ROOT).count(),expected);
    }
    let expected_ids = files.iter().map(|entry| entry.id.as_str()).collect::<HashSet<_>>();
    let observed_ids = inventory.accounts[0].listings.iter().flat_map(|listing| &listing.entries).filter(|entry| !entry.is_folder()).map(|entry| entry.id.as_str()).collect::<HashSet<_>>();
    assert_eq!(observed_ids, expected_ids, "complete metadata must contain every fixture identity");
    let observed = inventory.accounts[0].listings.iter().flat_map(|listing| &listing.entries).map(|entry| (entry.id.as_str(), entry)).collect::<std::collections::HashMap<_, _>>();
    for expected in &files {
        let observed = observed[expected.id.as_str()];
        assert_eq!((&observed.name, &observed.parents, &observed.mime_type, &observed.size), (&expected.name, &expected.parents, &expected.mime_type, &expected.size), "fixture metadata changed; refuse mutation");
    }
    if live { assert!(recorder.totals()["http"]["drive_requests"].as_u64().unwrap_or(0) > 0, "real provider must expose actual HTTP requests"); }
    assert!(inventory.accounts[0].downloads.is_empty() && inventory.accounts[0].uploads.is_empty(),"activation must remain metadata only");
    assert!(recorder.totals()["provider_operations"]["download"].is_null());
    report(&recorder,"metadata_activation",start,None,valid);
    recorder.begin("idle_check"); let start = Instant::now(); check(&engine,&identity.id).await; report(&recorder,"idle_check",start,None,valid);
    // Prime only the edited file. Full-inventory discovery must not depend on
    // transferring every ordinary file; bulk throughput is separately opt-in.
    recorder.begin("explicit_downloads"); let start = Instant::now();
    let change_index: usize = std::env::var("SYNCJETTY_BENCH_CHANGE_FILE_INDEX").unwrap_or_else(|_| "0".into()).parse().unwrap();
    assert!(change_index < small_count);
    let change_name = format!("file-{change_index:05}.bin");
    let changed = files.iter().find(|file| file.name == change_name).unwrap().clone();
    let local_path = mount.join(&dirs[change_index % folders].name).join(&changed.name);
    recorder.event(json!({"kind":"selected_change", "index":change_index, "entry_id":changed.id, "parent_id":changed.parents[0], "name":changed.name}));
    let prime = local_path.clone();
    tokio::task::spawn_blocking(move || read_verified(&prime,1024,0x5a)).await.unwrap();
    assert_eq!(recorder.totals()["completed_download_content_bytes"],1024);
    report(&recorder,"explicit_downloads",start,None,valid);
    // Stop only transfer completion at the adapter. Discovery must already have
    // published the durable pending save; neither upload success nor Sync now
    // is the local discovery endpoint.
    recorder.event(json!({"kind":"transfer_scope", "primed_files":1, "bulk_downloads_requested":bulk, "inventory_files":files.len()}));
    // Two full sampler periods plus scheduling margin, outside target latency.
    // This bounded transfer settle is not an idle claim: host qualification still
    // rejects overlapping busy/load/pressure intervals, including concurrent builds.
    tokio::time::sleep(Duration::from_millis(2200)).await;
    drive.block_uploads.store(true,Ordering::SeqCst);
    recorder.begin("local_discovery"); let start = Instant::now();
    let save_path = local_path.clone();
    tokio::task::spawn_blocking(move || { let mut file = std::fs::OpenOptions::new().write(true).truncate(true).open(save_path).unwrap(); file.write_all(&[0x4c;1024]).unwrap(); file.sync_all().unwrap(); }).await.unwrap();
    let pending = engine.command(Command::Snapshot).await.unwrap();
    assert!(pending.accounts[0].uploads.iter().any(|upload| upload.entry_id == changed.id && upload.state != UploadState::Uploaded));
    report(&recorder,"local_discovery",start,Some(2000.),valid);
    recorder.begin("explicit_upload"); let start = Instant::now(); drive.block_uploads.store(false,Ordering::SeqCst);
    check(&engine,&identity.id).await;
    wait(&engine,1800,|snapshot| snapshot.accounts[0].uploads.iter().any(|upload| upload.entry_id == changed.id && upload.state == UploadState::Uploaded)).await;
    report(&recorder,"explicit_upload",start,None,valid);
    recorder.begin("remote_mutation"); let remote_source = run.join("remote-edit.bin");
    { let mut file = std::fs::File::create(&remote_source).unwrap(); file.write_all(&[0x52;1024]).unwrap(); file.sync_all().unwrap(); }
    let credentials = vault.load(&identity.id).unwrap();
    let credentials = recorder.call("refresh",0,0,drive.inner.refresh(&credentials)).await.unwrap();
    let remote_file = drive.inspect(&credentials,&changed.id).await.unwrap();
    // Settle the explicit upload before the independent remote commit. Never
    // delay after commit: remote discovery must include all scheduler latency.
    tokio::time::sleep(Duration::from_millis(2200)).await;
    let remote_mutation_start = Instant::now();
    let remote_edit = drive.upload(&credentials,&UploadRequest { entry:remote_file.entry,expected_revision:Some(remote_file.revision) },&remote_source).await.unwrap();
    report(&recorder,"remote_mutation",remote_mutation_start,None,valid);
    // Starts at acknowledged remote commit. No explicit Browse/Sync now: includes
    // the actual background scheduler delay and stops on public metadata only.
    recorder.begin("remote_discovery"); let start = Instant::now();
    let discovered = tokio::time::timeout(Duration::from_secs(35), async {
        loop {
            let snapshot = engine.command(Command::Snapshot).await.unwrap();
            if snapshot.accounts[0].listings.iter().flat_map(|listing| &listing.entries).any(|entry| entry.id == changed.id && entry.content_revision == remote_edit.entry.content_revision) { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.is_ok();
    report(&recorder,"remote_discovery",start,Some(30000.),valid);
    assert!(discovered,"remote discovery deadline exceeded; timing and conditions retained");
    recorder.begin("remote_read"); let start = Instant::now();
    let remote_path = local_path.clone();
    tokio::task::spawn_blocking(move || read_verified(&remote_path,1024,0x52)).await.unwrap();
    report(&recorder,"remote_read",start,None,valid);
    if bulk {
        recorder.begin("bulk_downloads"); let start = Instant::now();
        let mut reads = tokio::task::JoinSet::new();
        for file in &files {
            if file.id == changed.id { continue; }
            let parent = if file.parents[0] == root_id { mount.clone() } else { mount.join(&dirs.iter().find(|folder| folder.id == file.parents[0]).unwrap().name) };
            let path = parent.join(&file.name);
            let size = file.size.as_ref().unwrap().parse::<u64>().unwrap();
            reads.spawn_blocking(move || read_verified(&path,size,0x5a));
            if reads.len() >= 8 { reads.join_next().await.unwrap().unwrap(); }
        }
        while let Some(result) = reads.join_next().await { result.unwrap(); }
        report(&recorder,"bulk_downloads",start,None,valid);
    }
    recorder.begin("unavailable_check");
    drive.unavailable.store(true,Ordering::SeqCst);
    let unavailable = check(&engine,&identity.id).await;
    assert!(unavailable.accounts[0].check_error.is_some());
    assert!(unavailable.accounts[0].listings.iter().flat_map(|listing| &listing.entries).any(|entry| entry.id == changed.id));
    recorder.event(json!({"kind":"phase","phase":"unavailable_check","outcome":"invalid-conditions","reason":"controlled-unavailable","counters":recorder.totals()}));
    drive.unavailable.store(false,Ordering::SeqCst);
    // Work offline is an explicit invalid timing condition, not a passing check.
    engine.command(Command::SetOffline { account_id:identity.id.clone(),offline:true }).await.unwrap();
    let before = engine.command(Command::Snapshot).await.unwrap().accounts[0].last_successful_check;
    assert!(engine.command(Command::SyncNow { account_id:identity.id.clone() }).await.is_err());
    assert_eq!(engine.command(Command::Snapshot).await.unwrap().accounts[0].last_successful_check,before);
    recorder.event(json!({"kind":"phase","phase":"offline_check","outcome":"invalid-conditions","reason":"work-offline"}));
    assert!(engine.shutdown().await,"safe unmount refused; retain evidence");
    drop(engine);
    let restored = Engine::open(&database,Dependencies { drive:drive.clone(),credentials:vault }).unwrap();
    let state = restored.command(Command::Snapshot).await.unwrap();
    assert!(state.accounts[0].work_offline);
    assert!(state.accounts[0].listings.iter().flat_map(|listing| &listing.entries).any(|entry| entry.id == changed.id));
    assert!(restored.shutdown().await);
    if std::env::var("SYNCJETTY_BENCH_CLEANUP").as_deref() == Ok("ordinary-files") {
        recorder.begin("cleanup"); let start = Instant::now();
        let mut deletes = tokio::task::JoinSet::new();
        for file in files {
            let drive = drive.clone(); let credentials = credentials.clone();
            deletes.spawn(async move {
                let current = drive.inspect(&credentials,&file.id).await.unwrap();
                assert!(current.entry.parents == file.parents && !current.entry.is_folder(),"cleanup scope changed; refuse");
                assert!(drive.mutate_namespace(&credentials,&current,None).await.unwrap().is_none());
            });
            if deletes.len() >= 8 { deletes.join_next().await.unwrap().unwrap(); }
        }
        while let Some(result) = deletes.join_next().await { result.unwrap(); }
        report(&recorder,"cleanup",start,None,valid);
    }
    recorder.event(json!({"kind":"complete","folders_retained":folders+1,"verification":"scenario completed; target outcomes recorded separately"}));
}
