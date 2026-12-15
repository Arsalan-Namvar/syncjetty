mod support;
use async_trait::async_trait;
use std::{sync::{Arc,Mutex},collections::HashMap};
use syncjetty::*;
use tokio_util::sync::CancellationToken;
#[derive(Default)]struct Vault(Mutex<HashMap<String,Credentials>>);
impl CredentialStore for Vault {fn load(&self,id:&str)->anyhow::Result<Credentials>{Ok(self.0.lock().unwrap()[id].clone())}fn save(&self,id:&str,c:&Credentials)->anyhow::Result<()>{self.0.lock().unwrap().insert(id.into(),c.clone());Ok(())}fn remove(&self,id:&str)->anyhow::Result<()>{self.0.lock().unwrap().remove(id);Ok(())}}
struct Provider(Mutex<Vec<Entry>>);
fn entry(id:&str,name:&str,mime:&str)->Entry{Entry { shortcut: None, id:id.into(),name:name.into(),mime_type:mime.into(),parents:vec!["root".into()],size:Some("7".into()),version:Some("1".into()),modified_time:None,content_revision:None,access:None }}
#[async_trait]impl Drive for Provider{
async fn verify_scope(&self,_:&Credentials,folder:&str)->Result<(),ProviderError>{if folder=="root" || self.0.lock().unwrap().iter().any(|entry|entry.id==folder && entry.is_folder()){Ok(())}else{Err(ProviderError::NotFound)}}
async fn authorize(&self,_:CancellationToken)->Result<(Identity,Credentials),ProviderError>{let mut entries=self.0.lock().unwrap();let generation=entries[0].modified_time.as_deref().unwrap_or("0").parse::<u64>().unwrap()+1;entries[0].modified_time=Some(generation.to_string());Ok((Identity{id:"account".into(),email:"names@example.test".into(),name:"Names".into(),root_id:"root".into()},Credentials{access_token:"account".into(),refresh_token:generation.to_string()}))}
async fn refresh(&self,c:&Credentials)->Result<Credentials,ProviderError>{Ok(c.clone())}
async fn list(&self,c:&Credentials,folder:&str,_:Option<&str>)->Result<Page,ProviderError>{assert_eq!(c.access_token,"account");Ok(Page{entries:self.0.lock().unwrap().iter().filter(|entry|entry.parents.iter().any(|parent|parent==folder)).cloned().collect(),next_page:None,incomplete:false})}
async fn start_changes(&self,_:&Credentials)->Result<String,ProviderError>{Ok("start".into())}
async fn changes(&self,_:&Credentials,_:&str)->Result<ChangesPage,ProviderError>{let entries=self.0.lock().unwrap();if entries.iter().any(|entry|entry.id=="fail-replay"){return Err(ProviderError::Unavailable)}Ok(ChangesPage{changes:entries.iter().map(|entry|MetadataChange{id:entry.id.clone(),entry:Some(entry.clone()),removed:false}).collect(),next_page:None,new_start:Some("end".into())})}
async fn inspect(&self,_:&Credentials,id:&str)->Result<RemoteFile,ProviderError>{
let entry=if id=="root"{let mut root=entry("root","Root","application/vnd.google-apps.folder");root.parents.clear();root}else{self.0.lock().unwrap().iter().find(|e|e.id==id).cloned().ok_or(ProviderError::NotFound)?};
Ok(RemoteFile{revision:format!("\"{}\"",entry.version.as_deref().unwrap()),can_edit:id!="readonly",can_add_children:entry.is_folder(),entry})
}
async fn name_metadata(&self,_:&Credentials,id:&str)->Result<NameMetadata,ProviderError>{let entry=self.0.lock().unwrap().iter().find(|e|e.id==id).unwrap().clone();Ok(NameMetadata{can_rename:id!="readonly",can_download:!entry.is_folder(),revision:Some(format!("\"{}\"",entry.version.as_deref().unwrap())),entry})}
async fn rename(&self,_:&Credentials,expected:&NameMetadata,name:&str)->Result<Entry,ProviderError>{let mut entries=self.0.lock().unwrap();let entry=entries.iter_mut().find(|e|e.id==expected.entry.id).unwrap();if *entry!=expected.entry || expected.revision.as_deref()!=Some(format!("\"{}\"",entry.version.as_deref().unwrap()).as_str()) || !expected.can_rename{return Err(ProviderError::InvalidResponse)}entry.name=name.into();entry.version=Some((entry.version.as_deref().unwrap().parse::<u64>().unwrap()+1).to_string());Ok(entry.clone())}
async fn download(&self,_:&Credentials,_:&Entry,path:&std::path::Path)->Result<(),ProviderError>{std::fs::write(path,b"inspect").unwrap();Ok(())}
async fn reserve_id(&self,_:&Credentials)->Result<String,ProviderError>{Ok("created-folder".into())}
async fn upload(&self,_:&Credentials,request:&UploadRequest,_:&std::path::Path)->Result<RemoteFile,ProviderError>{let mut created=request.entry.clone();created.version=Some("1".into());self.0.lock().unwrap().push(created.clone());Ok(RemoteFile{entry:created,revision:"\"1\"".into(),can_edit:true,can_add_children:true})}
}
#[tokio::test(flavor="multi_thread",worker_threads=2)]async fn held_remote_id_can_be_inspected_and_explicitly_renamed_without_overwriting_sibling(){
let temp=tempfile::tempdir().unwrap();let mount=temp.path().join("drive");let provider=Arc::new(Provider(Mutex::new(vec![entry("a","same","text/plain"),entry("folder","same","application/vnd.google-apps.folder"),entry("bad","bad/name","text/plain"),entry("readonly",".","text/plain"),entry("ok","usable","text/plain")])));let engine=Engine::open(&temp.path().join("state"),Dependencies{drive:provider.clone(),credentials:Arc::new(Vault::default())}).unwrap();engine.command(Command::Connect{reconnect:None}).await.unwrap();support::settled(&engine).await;engine.command(Command::Activate{account_id:"account".into(),mount_path:mount.clone(),cache_bytes:DEFAULT_CACHE_BYTES,accept_deletion:true}).await.unwrap();for _ in 0..200{if matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount,MountState::Mounted){break}tokio::time::sleep(std::time::Duration::from_millis(10)).await;}
let m=mount.clone();let mut names=tokio::task::spawn_blocking(move||std::fs::read_dir(m).unwrap().map(|e|e.unwrap().file_name()).collect::<Vec<_>>()).await.unwrap();names.sort();assert_eq!(names,vec![std::ffi::OsString::from("usable")]);
let reviewed=engine.command(Command::Snapshot).await.unwrap().accounts[0].listings[0].entries.iter().find(|entry|entry.id=="a").unwrap().clone();
let readonly=engine.command(Command::Snapshot).await.unwrap().accounts[0].listings[0].entries.iter().find(|entry|entry.id=="readonly").unwrap().clone();
let copy=temp.path().join("inspection");engine.command(Command::InspectName{account_id:"account".into(),entry_id:"a".into(),reviewed:reviewed.clone(),destination:copy.clone()}).await.unwrap();assert_eq!(std::fs::read(&copy).unwrap(),b"inspect");
assert!(engine.command(Command::InspectName{account_id:"other".into(),entry_id:"a".into(),reviewed:reviewed.clone(),destination:temp.path().join("wrong")}).await.is_err());
assert!(engine.command(Command::InspectName{account_id:"account".into(),entry_id:"a".into(),reviewed:reviewed.clone(),destination:copy.clone()}).await.is_err());assert_eq!(std::fs::read(&copy).unwrap(),b"inspect");
let target=temp.path().join("symlink");std::os::unix::fs::symlink(&copy,&target).unwrap();assert!(engine.command(Command::InspectName{account_id:"account".into(),entry_id:"a".into(),reviewed:reviewed.clone(),destination:target}).await.is_err());
provider.0.lock().unwrap().iter_mut().find(|e|e.id=="a").unwrap().name="concurrent".into();
assert!(engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:"a".into(),reviewed:reviewed.clone(),name:"resolved".into()}).await.is_err());
provider.0.lock().unwrap().iter_mut().find(|e|e.id=="a").unwrap().name="same".into();
assert!(engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:"a".into(),reviewed:reviewed.clone(),name:"usable".into()}).await.is_err());assert!(engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:"readonly".into(),reviewed:readonly,name:"permitted".into()}).await.is_err());assert!(engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:"a".into(),reviewed:reviewed.clone(),name:"../bad".into()}).await.is_err());
provider.0.lock().unwrap().push(entry("fail-replay","replay-marker","text/plain"));
assert!(engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:"a".into(),reviewed:reviewed.clone(),name:"resolved".into()}).await.is_err());
let snapshot=engine.command(Command::Snapshot).await.unwrap();assert!(matches!(snapshot.accounts[0].listings[0].state,Discovery::Failed(_)));assert!(!snapshot.accounts[0].listings[0].namespace_verified);
provider.0.lock().unwrap().retain(|entry|entry.id!="fail-replay");engine.command(Command::Browse{account_id:"account".into(),folder_id:"root".into(),more:false}).await.unwrap();support::settled(&engine).await;
assert_eq!(provider.0.lock().unwrap().iter().find(|e|e.id=="a").unwrap().name,"resolved");let m=mount.clone();let content=tokio::task::spawn_blocking(move||std::fs::read(m.join("resolved")).unwrap()).await.unwrap();assert_eq!(content,b"inspect");assert!(engine.shutdown().await);
drop(engine);let restored=Engine::open(&temp.path().join("state"),Dependencies{drive:provider,credentials:Arc::new(Vault::default())}).unwrap();let snapshot=restored.command(Command::Snapshot).await.unwrap();let listing=&snapshot.accounts[0].listings[0];assert!(listing.hold_reason(listing.entries.iter().find(|e|e.id=="readonly").unwrap()).is_some());assert_eq!(listing.entries.iter().find(|e|e.id=="a").unwrap().name,"resolved");assert!(restored.shutdown().await);
}

#[tokio::test(flavor="multi_thread",worker_threads=2)]
async fn held_names_in_uploaded_folder_can_be_inspected_and_renamed() {
let temp=tempfile::tempdir().unwrap();let mount=temp.path().join("drive");let provider=Arc::new(Provider(Mutex::new(vec![entry("safe","safe","text/plain")])));
let engine=Engine::open(&temp.path().join("state"),Dependencies{drive:provider.clone(),credentials:Arc::new(Vault::default())}).unwrap();
engine.command(Command::Connect{reconnect:None}).await.unwrap();support::settled(&engine).await;
engine.command(Command::Activate{account_id:"account".into(),mount_path:mount.clone(),cache_bytes:DEFAULT_CACHE_BYTES,accept_deletion:true}).await.unwrap();support::settled(&engine).await;
tokio::time::timeout(std::time::Duration::from_secs(3),async { loop { if matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount,MountState::Mounted){break} tokio::time::sleep(std::time::Duration::from_millis(5)).await; } }).await.unwrap();
let folder_path=mount.join("created");tokio::task::spawn_blocking(move||std::fs::create_dir(folder_path).unwrap()).await.unwrap();
engine.command(Command::SyncNow{account_id:"account".into()}).await.unwrap();support::settled(&engine).await;
let snapshot=engine.command(Command::Snapshot).await.unwrap();let folder=snapshot.accounts[0].uploads.iter().find(|upload|upload.entry.name=="created").unwrap().entry_id.clone();
assert_eq!(snapshot.accounts[0].uploads.iter().find(|upload|upload.entry_id==folder).unwrap().remote_id.as_deref(),Some("created-folder"));
for id in ["a","b"] { let mut child=entry(id,"same","text/plain");child.parents=vec!["created-folder".into()];provider.0.lock().unwrap().push(child); }
engine.command(Command::Browse{account_id:"account".into(),folder_id:folder.clone(),more:false}).await.unwrap();support::settled(&engine).await;
let snapshot=engine.command(Command::Snapshot).await.unwrap();let reviewed=snapshot.accounts[0].listings.iter().find(|listing|listing.folder_id==folder).unwrap().entries.iter().find(|entry|entry.id=="a").unwrap().clone();
assert_eq!(reviewed.parents,vec![folder.clone()]);
let copy=temp.path().join("inspection");engine.command(Command::InspectName{account_id:"account".into(),entry_id:"a".into(),reviewed:reviewed.clone(),destination:copy.clone()}).await.unwrap();assert_eq!(std::fs::read(copy).unwrap(),b"inspect");
engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:"a".into(),reviewed,name:"resolved".into()}).await.unwrap();
let snapshot=engine.command(Command::Snapshot).await.unwrap();let listing=snapshot.accounts[0].listings.iter().find(|listing|listing.folder_id==folder).unwrap();
assert_eq!(listing.entries.iter().find(|entry|entry.id=="a").unwrap().name,"resolved");assert_eq!(listing.entries.iter().find(|entry|entry.id=="b").unwrap().name,"same");
let file=mount.join("created/resolved");assert_eq!(tokio::task::spawn_blocking(move||std::fs::read(file).unwrap()).await.unwrap(),b"inspect");
engine.command(Command::Browse{account_id:"account".into(),folder_id:"root".into(),more:false}).await.unwrap();support::settled(&engine).await;
let snapshot=engine.command(Command::Snapshot).await.unwrap();let reviewed=snapshot.accounts[0].listings.iter().find(|listing|listing.folder_id=="root").unwrap().entries.iter().find(|entry|entry.id==folder).unwrap().clone();
engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:folder,reviewed,name:"renamed-folder".into()}).await.unwrap();
let file=mount.join("renamed-folder/resolved");assert_eq!(tokio::task::spawn_blocking(move||std::fs::read(file).unwrap()).await.unwrap(),b"inspect");
assert!(engine.shutdown().await);
}

#[tokio::test(flavor="multi_thread",worker_threads=2)]async fn naming_decisions_reject_reviewed_metadata_even_after_discovery_refresh(){
let temp=tempfile::tempdir().unwrap();let provider=Arc::new(Provider(Mutex::new(vec![entry("a","same","text/plain"),entry("b","same","text/plain")])));let engine=Engine::open(&temp.path().join("state"),Dependencies{drive:provider.clone(),credentials:Arc::new(Vault::default())}).unwrap();
engine.command(Command::Connect{reconnect:None}).await.unwrap();support::settled(&engine).await;engine.command(Command::Activate{account_id:"account".into(),mount_path:temp.path().join("mount"),cache_bytes:DEFAULT_CACHE_BYTES,accept_deletion:true}).await.unwrap();support::settled(&engine).await;
for _ in 0..200{if matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount,MountState::Mounted){break}tokio::time::sleep(std::time::Duration::from_millis(10)).await;}support::settled(&engine).await;
engine.command(Command::Browse{account_id:"account".into(),folder_id:"root".into(),more:false}).await.unwrap();support::settled(&engine).await;
let reviewed=engine.command(Command::Snapshot).await.unwrap().accounts[0].listings[0].entries.iter().find(|entry|entry.id=="a").unwrap().clone();
provider.0.lock().unwrap().iter_mut().find(|entry|entry.id=="a").unwrap().version=Some("2".into());
engine.command(Command::Browse{account_id:"account".into(),folder_id:"root".into(),more:false}).await.unwrap();support::settled(&engine).await;
assert!(engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:"a".into(),reviewed:reviewed.clone(),name:"renamed".into()}).await.unwrap_err().to_string().contains("changed"));
let copy=temp.path().join("stale-inspection");assert!(engine.command(Command::InspectName{account_id:"account".into(),entry_id:"a".into(),reviewed,destination:copy.clone()}).await.unwrap_err().to_string().contains("changed"));assert!(!copy.exists());assert_eq!(provider.0.lock().unwrap().iter().find(|entry|entry.id=="a").unwrap().name,"same");assert!(engine.shutdown().await);
}

#[tokio::test(flavor="multi_thread",worker_threads=2)]async fn actual_name_resolution_panel(){
if std::env::var_os("SYNCJETTY_NAMES_CHILD").is_none(){let root=tempfile::tempdir().unwrap();let output=std::process::Command::new("python3").arg("tests/support/name_conflicts.py").arg(std::env::current_exe().unwrap()).arg(root.path()).output().unwrap();assert!(output.status.success(),"{}\n{}",String::from_utf8_lossy(&output.stdout),String::from_utf8_lossy(&output.stderr));println!("{}",String::from_utf8_lossy(&output.stdout));return;}
let root=std::path::PathBuf::from(std::env::var_os("SYNCJETTY_NAMES_CHILD").unwrap());let daemon=ipc::Daemon::acquire().unwrap();let provider=Arc::new(Provider(Mutex::new(vec![entry("a","same","text/plain"),entry("b","same","text/plain")])));let vault=Arc::new(Vault::default());let engine=Engine::open(daemon.state_path(),Dependencies{drive:provider.clone(),credentials:vault.clone()}).unwrap();
engine.command(Command::Connect{reconnect:None}).await.unwrap();support::settled(&engine).await;engine.command(Command::Activate{account_id:"account".into(),mount_path:root.join("mount"),cache_bytes:DEFAULT_CACHE_BYTES,accept_deletion:true}).await.unwrap();for _ in 0..200{if matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount,MountState::Mounted){break}tokio::time::sleep(std::time::Duration::from_millis(10)).await;}
let server=tokio::spawn(daemon.serve(engine.clone()));tui::run(ipc::Client::new().unwrap()).await.unwrap();assert!(engine.shutdown().await);server.abort();drop(engine);
}

#[tokio::test(flavor="multi_thread",worker_threads=4)]async fn cancelled_resolution_retains_credential_publication_until_reconnect(){
struct SlowVault{values:Mutex<HashMap<String,Credentials>>,delay:std::sync::atomic::AtomicBool,entered:std::sync::atomic::AtomicBool}
impl CredentialStore for SlowVault{
fn remove(&self,id:&str)->anyhow::Result<()>{self.values.lock().unwrap().remove(id);Ok(())}
fn load(&self,id:&str)->anyhow::Result<Credentials>{Ok(self.values.lock().unwrap()[id].clone())}
fn save(&self,id:&str,c:&Credentials)->anyhow::Result<()>{if self.delay.swap(false,std::sync::atomic::Ordering::SeqCst){self.entered.store(true,std::sync::atomic::Ordering::SeqCst);std::thread::sleep(std::time::Duration::from_millis(250));}self.values.lock().unwrap().insert(id.into(),c.clone());Ok(())}}
let root=tempfile::tempdir().unwrap();let vault=Arc::new(SlowVault{values:Mutex::new(HashMap::new()),delay:std::sync::atomic::AtomicBool::new(false),entered:std::sync::atomic::AtomicBool::new(false)});let provider=Arc::new(Provider(Mutex::new(vec![entry("a","same","text/plain"),entry("b","same","text/plain")])));let engine=Engine::open(&root.path().join("state"),Dependencies{drive:provider,credentials:vault.clone()}).unwrap();engine.command(Command::Connect{reconnect:None}).await.unwrap();support::settled(&engine).await;engine.command(Command::Activate{account_id:"account".into(),mount_path:root.path().join("mount"),cache_bytes:DEFAULT_CACHE_BYTES,accept_deletion:true}).await.unwrap();for _ in 0..200{if matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount,MountState::Mounted){break}tokio::time::sleep(std::time::Duration::from_millis(10)).await;}
engine.command(Command::Browse{account_id:"account".into(),folder_id:"root".into(),more:false}).await.unwrap();support::settled(&engine).await;
vault.delay.store(true,std::sync::atomic::Ordering::SeqCst);let caller_engine=engine.clone();let caller=tokio::spawn(async move{caller_engine.command(Command::ReviewName{account_id:"account".into(),entry_id:"a".into()}).await});for _ in 0..100{if vault.entered.load(std::sync::atomic::Ordering::SeqCst){break}tokio::time::sleep(std::time::Duration::from_millis(2)).await;}assert!(vault.entered.load(std::sync::atomic::Ordering::SeqCst));caller.abort();assert!(caller.await.unwrap_err().is_cancelled());
assert!(tokio::time::timeout(std::time::Duration::from_millis(50),engine.command(Command::Connect{reconnect:Some("account".into())})).await.is_err());
tokio::time::sleep(std::time::Duration::from_millis(250)).await;engine.command(Command::Connect{reconnect:Some("account".into())}).await.unwrap();support::settled(&engine).await;assert!(vault.load("account").unwrap().refresh_token=="2");let snapshot=engine.command(Command::Snapshot).await.unwrap();assert!(!snapshot.authorizing);assert!(!snapshot.accounts[0].needs_reconnect);assert!(engine.shutdown().await);
}
