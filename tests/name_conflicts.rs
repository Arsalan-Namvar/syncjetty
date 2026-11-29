mod support;
use async_trait::async_trait;
use std::{sync::{Arc,Mutex},collections::HashMap};
use syncjetty::*;
use tokio_util::sync::CancellationToken;
#[derive(Default)]struct Vault(Mutex<HashMap<String,Credentials>>);
impl CredentialStore for Vault {fn load(&self,id:&str)->anyhow::Result<Credentials>{Ok(self.0.lock().unwrap()[id].clone())}fn save(&self,id:&str,c:&Credentials)->anyhow::Result<()>{self.0.lock().unwrap().insert(id.into(),c.clone());Ok(())}}
struct Provider(Mutex<Vec<Entry>>);
fn entry(id:&str,name:&str,mime:&str)->Entry{Entry{id:id.into(),name:name.into(),mime_type:mime.into(),parents:vec!["root".into()],size:Some("7".into()),version:Some("1".into()),modified_time:None}}
#[async_trait]impl Drive for Provider{
async fn authorize(&self,_:CancellationToken)->Result<(Identity,Credentials),ProviderError>{let mut entries=self.0.lock().unwrap();let generation=entries[0].modified_time.as_deref().unwrap_or("0").parse::<u64>().unwrap()+1;entries[0].modified_time=Some(generation.to_string());Ok((Identity{id:"account".into(),email:"names@example.test".into(),name:"Names".into(),root_id:"root".into()},Credentials{access_token:"account".into(),refresh_token:generation.to_string()}))}
async fn refresh(&self,c:&Credentials)->Result<Credentials,ProviderError>{Ok(c.clone())}
async fn list(&self,c:&Credentials,_:&str,_:Option<&str>)->Result<Page,ProviderError>{assert_eq!(c.access_token,"account");Ok(Page{entries:self.0.lock().unwrap().clone(),next_page:None,incomplete:false})}
async fn start_changes(&self,_:&Credentials)->Result<String,ProviderError>{Ok("start".into())}
async fn changes(&self,_:&Credentials,_:&str)->Result<ChangesPage,ProviderError>{if self.0.lock().unwrap().iter().any(|entry|entry.id=="fail-replay"){return Err(ProviderError::Unavailable)}Ok(ChangesPage{changes:vec![],next_page:None,new_start:Some("end".into())})}
async fn name_metadata(&self,_:&Credentials,id:&str)->Result<NameMetadata,ProviderError>{let entry=self.0.lock().unwrap().iter().find(|e|e.id==id).unwrap().clone();Ok(NameMetadata{can_rename:id!="readonly",can_download:!entry.is_folder(),entry,revision:None})}
async fn rename(&self,_:&Credentials,expected:&NameMetadata,name:&str)->Result<Entry,ProviderError>{let mut entries=self.0.lock().unwrap();let entry=entries.iter_mut().find(|e|e.id==expected.entry.id).unwrap();if *entry!=expected.entry{return Err(ProviderError::InvalidResponse)}entry.name=name.into();Ok(entry.clone())}
async fn download(&self,_:&Credentials,_:&Entry,path:&std::path::Path)->Result<(),ProviderError>{std::fs::write(path,b"inspect").unwrap();Ok(())}
}
#[tokio::test(flavor="multi_thread",worker_threads=2)]async fn held_remote_id_can_be_inspected_and_explicitly_renamed_without_overwriting_sibling(){
let temp=tempfile::tempdir().unwrap();let mount=temp.path().join("drive");let provider=Arc::new(Provider(Mutex::new(vec![entry("a","same","text/plain"),entry("folder","same","application/vnd.google-apps.folder"),entry("bad","bad/name","text/plain"),entry("readonly",".","text/plain"),entry("ok","usable","text/plain")])));let engine=Engine::open(&temp.path().join("state"),Dependencies{drive:provider.clone(),credentials:Arc::new(Vault::default())}).unwrap();engine.command(Command::Connect{reconnect:None}).await.unwrap();support::settled(&engine).await;engine.command(Command::Activate{account_id:"account".into(),mount_path:mount.clone(),cache_bytes:DEFAULT_CACHE_BYTES,accept_deletion:true}).await.unwrap();for _ in 0..200{if matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount,MountState::Mounted){break}tokio::time::sleep(std::time::Duration::from_millis(10)).await;}
let m=mount.clone();let names=tokio::task::spawn_blocking(move||std::fs::read_dir(m).unwrap().map(|e|e.unwrap().file_name()).collect::<Vec<_>>()).await.unwrap();assert_eq!(names,vec![std::ffi::OsString::from("usable")]);
let copy=temp.path().join("inspection");engine.command(Command::InspectName{account_id:"account".into(),entry_id:"a".into(),destination:copy.clone()}).await.unwrap();assert_eq!(std::fs::read(&copy).unwrap(),b"inspect");
assert!(engine.command(Command::InspectName{account_id:"other".into(),entry_id:"a".into(),destination:temp.path().join("wrong")}).await.is_err());
assert!(engine.command(Command::InspectName{account_id:"account".into(),entry_id:"a".into(),destination:copy.clone()}).await.is_err());assert_eq!(std::fs::read(&copy).unwrap(),b"inspect");
let target=temp.path().join("symlink");std::os::unix::fs::symlink(&copy,&target).unwrap();assert!(engine.command(Command::InspectName{account_id:"account".into(),entry_id:"a".into(),destination:target}).await.is_err());
provider.0.lock().unwrap().iter_mut().find(|e|e.id=="a").unwrap().name="concurrent".into();
assert!(engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:"a".into(),name:"resolved".into()}).await.is_err());
provider.0.lock().unwrap().iter_mut().find(|e|e.id=="a").unwrap().name="same".into();
assert!(engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:"a".into(),name:"usable".into()}).await.is_err());assert!(engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:"readonly".into(),name:"permitted".into()}).await.is_err());assert!(engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:"a".into(),name:"../bad".into()}).await.is_err());
provider.0.lock().unwrap().push(entry("fail-replay","replay-marker","text/plain"));
assert!(engine.command(Command::RenameRemote{account_id:"account".into(),entry_id:"a".into(),name:"resolved".into()}).await.is_err());
let snapshot=engine.command(Command::Snapshot).await.unwrap();assert!(matches!(snapshot.accounts[0].listings[0].state,Discovery::Failed(_)));assert!(!snapshot.accounts[0].listings[0].namespace_verified);
provider.0.lock().unwrap().retain(|entry|entry.id!="fail-replay");engine.command(Command::Browse{account_id:"account".into(),folder_id:"root".into(),more:false}).await.unwrap();support::settled(&engine).await;
assert_eq!(provider.0.lock().unwrap().iter().find(|e|e.id=="a").unwrap().name,"resolved");let m=mount.clone();let content=tokio::task::spawn_blocking(move||std::fs::read(m.join("resolved")).unwrap()).await.unwrap();assert_eq!(content,b"inspect");assert!(engine.shutdown().await);
drop(engine);let restored=Engine::open(&temp.path().join("state"),Dependencies{drive:provider,credentials:Arc::new(Vault::default())}).unwrap();let snapshot=restored.command(Command::Snapshot).await.unwrap();let listing=&snapshot.accounts[0].listings[0];assert!(listing.hold_reason(listing.entries.iter().find(|e|e.id=="readonly").unwrap()).is_some());assert_eq!(listing.entries.iter().find(|e|e.id=="a").unwrap().name,"resolved");assert!(restored.shutdown().await);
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
fn load(&self,id:&str)->anyhow::Result<Credentials>{Ok(self.values.lock().unwrap()[id].clone())}
fn save(&self,id:&str,c:&Credentials)->anyhow::Result<()>{if self.delay.swap(false,std::sync::atomic::Ordering::SeqCst){self.entered.store(true,std::sync::atomic::Ordering::SeqCst);std::thread::sleep(std::time::Duration::from_millis(250));}self.values.lock().unwrap().insert(id.into(),c.clone());Ok(())}}
let root=tempfile::tempdir().unwrap();let vault=Arc::new(SlowVault{values:Mutex::new(HashMap::new()),delay:std::sync::atomic::AtomicBool::new(false),entered:std::sync::atomic::AtomicBool::new(false)});let provider=Arc::new(Provider(Mutex::new(vec![entry("a","same","text/plain"),entry("b","same","text/plain")])));let engine=Engine::open(&root.path().join("state"),Dependencies{drive:provider,credentials:vault.clone()}).unwrap();engine.command(Command::Connect{reconnect:None}).await.unwrap();support::settled(&engine).await;engine.command(Command::Activate{account_id:"account".into(),mount_path:root.path().join("mount"),cache_bytes:DEFAULT_CACHE_BYTES,accept_deletion:true}).await.unwrap();for _ in 0..200{if matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount,MountState::Mounted){break}tokio::time::sleep(std::time::Duration::from_millis(10)).await;}
engine.command(Command::Browse{account_id:"account".into(),folder_id:"root".into(),more:false}).await.unwrap();support::settled(&engine).await;
vault.delay.store(true,std::sync::atomic::Ordering::SeqCst);let caller_engine=engine.clone();let caller=tokio::spawn(async move{caller_engine.command(Command::ReviewName{account_id:"account".into(),entry_id:"a".into()}).await});for _ in 0..100{if vault.entered.load(std::sync::atomic::Ordering::SeqCst){break}tokio::time::sleep(std::time::Duration::from_millis(2)).await;}assert!(vault.entered.load(std::sync::atomic::Ordering::SeqCst));caller.abort();assert!(caller.await.unwrap_err().is_cancelled());
assert!(tokio::time::timeout(std::time::Duration::from_millis(50),engine.command(Command::Connect{reconnect:Some("account".into())})).await.is_err());
tokio::time::sleep(std::time::Duration::from_millis(250)).await;engine.command(Command::Connect{reconnect:Some("account".into())}).await.unwrap();support::settled(&engine).await;assert!(vault.load("account").unwrap().refresh_token=="2");let snapshot=engine.command(Command::Snapshot).await.unwrap();assert!(!snapshot.authorizing);assert!(!snapshot.accounts[0].needs_reconnect);assert!(engine.shutdown().await);
}
