mod support;
use async_trait::async_trait;
use std::{sync::{Arc, Mutex}, collections::HashMap};
use syncjetty::*;
use tokio_util::sync::CancellationToken;
#[derive(Default)]
struct Vault(Mutex<HashMap<String, Credentials>>,std::sync::atomic::AtomicBool,std::sync::atomic::AtomicBool);
impl CredentialStore for Vault {
 fn remove(&self,id:&str)->anyhow::Result<()>{self.0.lock().unwrap().remove(id);Ok(())}
 fn load(&self, id:&str)->anyhow::Result<Credentials>{Ok(self.0.lock().unwrap()[id].clone())}
 fn save(&self,id:&str,c:&Credentials)->anyhow::Result<()>{if self.1.swap(false,std::sync::atomic::Ordering::SeqCst){self.2.store(true,std::sync::atomic::Ordering::SeqCst);std::thread::sleep(std::time::Duration::from_millis(250));}self.0.lock().unwrap().insert(id.into(),c.clone());Ok(())}
}
#[derive(Default)]
struct Provider { denied: std::sync::atomic::AtomicBool, renamed: std::sync::atomic::AtomicBool, authorizations: std::sync::atomic::AtomicUsize }
fn entry(id:&str,name:&str,mime:&str)->Entry {Entry { shortcut: None, id:id.into(),name:name.into(),mime_type:mime.into(),parents:vec!["root".into()],modified_time:None,size:None,version:Some("1".into()),content_revision:None,access:None }}
#[async_trait]
impl Drive for Provider {
 async fn verify_scope(&self,_:&Credentials,folder:&str)->Result<(),ProviderError>{if folder=="root"{Ok(())}else{Err(ProviderError::NotFound)}}
 async fn authorize(&self,_:CancellationToken)->Result<(Identity,Credentials),ProviderError>{let generation=self.authorizations.fetch_add(1,std::sync::atomic::Ordering::SeqCst)+1;Ok((Identity{id:"account".into(),email:"native@example.test".into(),name:"Native".into(),root_id:"root".into()},Credentials{access_token:"account".into(),refresh_token:generation.to_string()}))}
 async fn refresh(&self,c:&Credentials)->Result<Credentials,ProviderError>{Ok(c.clone())}
 async fn start_changes(&self,_:&Credentials)->Result<String,ProviderError>{Ok("baseline".into())}
 async fn changes(&self,c:&Credentials,_:&str)->Result<ChangesPage,ProviderError>{let entries=self.list(c,"root",None).await?.entries;Ok(ChangesPage{changes:entries.into_iter().map(|entry|MetadataChange{id:entry.id.clone(),entry:Some(entry),removed:false}).collect(),next_page:None,new_start:Some("complete".into())})}
 async fn list(&self,_:&Credentials,_:&str,_:Option<&str>)->Result<Page,ProviderError>{let mut entries=vec![entry("doc",if self.renamed.load(std::sync::atomic::Ordering::SeqCst){"renamed"}else{"notes.txt"},"application/vnd.google-apps.document"),entry("sheet","budget.pdf","application/vnd.google-apps.spreadsheet"),entry("slides","talk","application/vnd.google-apps.presentation"),entry("collision-native","collision","application/vnd.google-apps.document"),entry("collision-file","collision.gdoc","text/plain"),entry("bad","../bad","application/vnd.google-apps.document")];if std::env::var_os("SYNCJETTY_NATIVE_ROOT").is_some(){entries[1].name="予算計画と共同編集の長いドキュメント名 budget.pdf".into();}Ok(Page{entries,next_page:None,incomplete:false})}
 async fn native_document(&self,c:&Credentials,id:&str)->Result<Entry,ProviderError>{assert_eq!(c.access_token,"account");if self.denied.load(std::sync::atomic::Ordering::SeqCst) || std::env::var_os("SYNCJETTY_NATIVE_ROOT").is_some_and(|p|std::path::PathBuf::from(p).join("deny").exists()){return Err(ProviderError::Unavailable)};Ok(match id{"doc"=>entry("doc","notes.txt","application/vnd.google-apps.document"),"sheet"=>entry("sheet",if std::env::var_os("SYNCJETTY_NATIVE_ROOT").is_some(){"予算計画と共同編集の長いドキュメント名 budget.pdf"}else{"budget.pdf"},"application/vnd.google-apps.spreadsheet"),"slides"=>entry("slides","talk","application/vnd.google-apps.presentation"),_=>return Err(ProviderError::InvalidResponse)})}
 async fn download(&self,_:&Credentials,_:&Entry,_:&std::path::Path)->Result<(),ProviderError>{panic!("native browser links must never export or download document contents")}
}
#[tokio::test(flavor="multi_thread",worker_threads=2)]
async fn native_mount_links_preserve_identity_and_hold_emitted_collisions(){
 let temp=tempfile::tempdir().unwrap();let mount=temp.path().join("drive");let provider=Arc::new(Provider::default());let vault=Arc::new(Vault::default());let state=temp.path().join("state.sqlite");let engine=Engine::open(&state,Dependencies{drive:provider.clone(),credentials:vault.clone()}).unwrap();
 engine.command(Command::Connect{reconnect:None}).await.unwrap();support::settled(&engine).await;
 engine.command(Command::Activate{account_id:"account".into(),mount_path:mount.clone(),cache_bytes:DEFAULT_CACHE_BYTES,accept_deletion:true}).await.unwrap();
 for _ in 0..200 {let s=engine.command(Command::Snapshot).await.unwrap();if matches!(s.accounts[0].mount,MountState::Mounted){break}if let MountState::Failed(e)=&s.accounts[0].mount{panic!("{e}")}tokio::time::sleep(std::time::Duration::from_millis(10)).await;}
 let m=mount.clone();let names=tokio::task::spawn_blocking(move||std::fs::read_dir(m).unwrap().map(|e|e.unwrap().file_name().into_string().unwrap()).collect::<Vec<_>>()).await.unwrap();
 assert_eq!(names.len(),5);for name in ["notes.txt.gdoc","budget.pdf.gsheet","talk.gslides","Shared Drives","Shared with you"]{assert!(names.contains(&name.into()));}
 let m=mount.clone();let bytes=tokio::task::spawn_blocking(move||std::fs::read(m.join("notes.txt.gdoc")).unwrap()).await.unwrap();
 let link:serde_json::Value=serde_json::from_slice(&bytes).unwrap();assert_eq!(link["kind"],"Google Docs browser link");assert_eq!(link["account_id"],"account");assert_eq!(link["entry_id"],"doc");assert_eq!(link["url"],"https://docs.google.com/document/d/doc/edit");assert_eq!(link["offline_editing"],false);
 let m=mount.clone();let expected=bytes.clone();tokio::task::spawn_blocking(move||{use std::io::Read;let mut file=std::fs::File::open(m.join("notes.txt.gdoc")).unwrap();assert_eq!(file.metadata().unwrap().len(),expected.len() as u64);file.sync_all().unwrap();let mut actual=Vec::new();file.read_to_end(&mut actual).unwrap();assert_eq!(actual,expected);assert!(std::fs::OpenOptions::new().write(true).open(m.join("notes.txt.gdoc")).is_err());}).await.unwrap();
 assert!(engine.command(Command::OpenNativePath{path:temp.path().join("outside.gdoc")}).await.is_err());
 assert!(engine.command(Command::Open{account_id:"different-account".into(),entry_id:"doc".into()}).await.is_err());
 provider.denied.store(true,std::sync::atomic::Ordering::SeqCst);
 let error=engine.command(Command::OpenNativePath{path:mount.join("notes.txt.gdoc")}).await.unwrap_err();
 assert!(format!("{error:#}").contains("offline editing"));
 vault.1.store(true,std::sync::atomic::Ordering::SeqCst);
 let request_engine=engine.clone();let request_mount=mount.clone();let request=tokio::spawn(async move{request_engine.command(Command::OpenNativePath{path:request_mount.join("notes.txt.gdoc")}).await});
 for _ in 0..100 {if vault.2.load(std::sync::atomic::Ordering::SeqCst){break}tokio::time::sleep(std::time::Duration::from_millis(2)).await;}
 assert!(vault.2.load(std::sync::atomic::Ordering::SeqCst));request.abort();assert!(request.await.unwrap_err().is_cancelled());
 assert!(tokio::time::timeout(std::time::Duration::from_millis(50),engine.command(Command::Connect{reconnect:Some("account".into())})).await.is_err());
 tokio::time::sleep(std::time::Duration::from_millis(250)).await;
 engine.command(Command::Connect{reconnect:Some("account".into())}).await.unwrap();support::settled(&engine).await;
 assert!(vault.load("account").unwrap().refresh_token=="2");assert!(!engine.command(Command::Snapshot).await.unwrap().authorizing);
 let external=temp.path().join("copied.gdoc");std::fs::write(&external,&bytes).unwrap();
 assert!(engine.command(Command::OpenNativePath{path:external}).await.is_err());
 let alias=temp.path().join("alias");std::os::unix::fs::symlink(&mount,&alias).unwrap();
 assert!(engine.command(Command::OpenNativePath{path:alias.join("notes.txt.gdoc")}).await.is_err());
 assert!(engine.command(Command::OpenNativePath{path:mount.join("../drive/notes.txt.gdoc")}).await.is_err());
 let m=mount.clone();assert!(tokio::task::spawn_blocking(move||std::fs::write(m.join("notes.txt.gdoc"),b"binary replacement")).await.unwrap().is_err());
 provider.renamed.store(true,std::sync::atomic::Ordering::SeqCst);
 engine.command(Command::Browse{account_id:"account".into(),folder_id:"root".into(),more:false}).await.unwrap();support::settled(&engine).await;
 let m=mount.clone();let renamed=tokio::task::spawn_blocking(move||{assert!(!m.join("notes.txt.gdoc").exists());std::fs::read(m.join("renamed.gdoc")).unwrap()}).await.unwrap();
 let renamed:serde_json::Value=serde_json::from_slice(&renamed).unwrap();assert_eq!(renamed["entry_id"],"doc");assert_eq!(renamed["url"],"https://docs.google.com/document/d/doc/edit");
 assert!(engine.command(Command::Snapshot).await.unwrap().accounts[0].downloads.is_empty());
 assert!(engine.shutdown().await);
 drop(engine);
 let engine=Engine::open(&state,Dependencies{drive:provider.clone(),credentials:vault}).unwrap();
 engine.command(Command::Mount{account_id:"account".into()}).await.unwrap();
 for _ in 0..200 {if matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount,MountState::Mounted){break}tokio::time::sleep(std::time::Duration::from_millis(10)).await;}
 let m=mount.clone();let restored=tokio::task::spawn_blocking(move||std::fs::read(m.join("renamed.gdoc")).unwrap()).await.unwrap();
 let restored:serde_json::Value=serde_json::from_slice(&restored).unwrap();assert_eq!(restored["account_id"],"account");assert_eq!(restored["entry_id"],"doc");
 assert!(engine.shutdown().await);
}

#[tokio::test(flavor="multi_thread",worker_threads=2)]
async fn native_tui_and_default_application_opening() {
 if std::env::var_os("SYNCJETTY_NATIVE_CHILD").is_none() {
  let root=tempfile::tempdir().unwrap();
  let output=std::process::Command::new("python3").arg("tests/support/native_documents.py").arg(std::env::current_exe().unwrap()).arg(env!("CARGO_BIN_EXE_syncjetty")).arg(root.path()).output().unwrap();
  assert!(output.status.success(),"{}\n{}",String::from_utf8_lossy(&output.stdout),String::from_utf8_lossy(&output.stderr));
  println!("{}",String::from_utf8_lossy(&output.stdout));return;
 }
 let daemon=ipc::Daemon::acquire().unwrap();
 let engine=Engine::open(daemon.state_path(),Dependencies{drive:Arc::new(Provider::default()),credentials:Arc::new(Vault::default())}).unwrap();
 engine.command(Command::Connect{reconnect:None}).await.unwrap();support::settled(&engine).await;
 let mount=std::path::PathBuf::from(std::env::var_os("SYNCJETTY_NATIVE_ROOT").unwrap()).join("mount");
 engine.command(Command::Activate{account_id:"account".into(),mount_path:mount,cache_bytes:DEFAULT_CACHE_BYTES,accept_deletion:true}).await.unwrap();
 for _ in 0..200 {if matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount,MountState::Mounted){break}tokio::time::sleep(std::time::Duration::from_millis(10)).await;}
 engine.command(Command::Browse{account_id:"account".into(),folder_id:"root".into(),more:false}).await.unwrap();support::settled(&engine).await;
 let server=tokio::spawn(daemon.serve(engine.clone()));
 tui::run(ipc::Client::new().unwrap()).await.unwrap();
 assert!(engine.command(Command::Snapshot).await.unwrap().accounts[0].downloads.is_empty());
 assert!(engine.shutdown().await);server.abort();
}
