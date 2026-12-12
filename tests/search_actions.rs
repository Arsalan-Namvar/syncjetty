mod support;
use async_trait::async_trait;
use std::{collections::HashMap, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, Ordering}}};
use syncjetty::*;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Vault(Mutex<HashMap<String, Credentials>>);
impl CredentialStore for Vault {
 fn remove(&self,id:&str)->anyhow::Result<()>{self.0.lock().unwrap().remove(id);Ok(())}
 fn load(&self,id:&str)->anyhow::Result<Credentials>{Ok(self.0.lock().unwrap()[id].clone())}
 fn save(&self,id:&str,c:&Credentials)->anyhow::Result<()>{self.0.lock().unwrap().insert(id.into(),c.clone());Ok(())}
}
#[derive(Default)]
struct Provider { downloads: AtomicUsize, denied: AtomicBool }
fn entry(id:&str)->Entry {
 let (name,mime)=match id {"root"=>("My Drive","application/vnd.google-apps.folder"),"folder"=>("folder","application/vnd.google-apps.folder"),"doc"=>("notes","application/vnd.google-apps.document"),"sheet"=>("budget","application/vnd.google-apps.spreadsheet"),"slides"=>("talk","application/vnd.google-apps.presentation"),"unsupported"=>("drawing","application/vnd.google-apps.drawing"),"cold"=>("cold.txt","text/plain"),_=>("shared.txt","text/plain")};
 Entry {id:id.into(),name:name.into(),mime_type:mime.into(),parents:if id=="root"{vec![]}else{vec!["root".into()]},modified_time:None,size:Some("5".into()),version:Some("1".into()),content_revision:None,shortcut:None,access:Some(EntryAccess{shared_with_me:true,owners:vec!["owner@example.test".into()],can_edit:false,can_add_children:false})}
}
#[async_trait]
impl Drive for Provider {
 async fn authorize(&self,_:CancellationToken)->Result<(Identity,Credentials),ProviderError>{Ok((Identity{id:"account".into(),email:"reader@example.test".into(),name:"Reader".into(),root_id:"root".into()},Credentials{access_token:"account".into(),refresh_token:"refresh".into()}))}
 async fn refresh(&self,c:&Credentials)->Result<Credentials,ProviderError>{Ok(c.clone())}
 async fn verify_scope(&self,_:&Credentials,_:&str)->Result<(),ProviderError>{Ok(())}
 async fn start_changes(&self,_:&Credentials)->Result<String,ProviderError>{Ok("baseline".into())}
 async fn changes(&self,_:&Credentials,_:&str)->Result<ChangesPage,ProviderError>{Ok(ChangesPage{changes:vec![],next_page:None,new_start:Some("baseline".into())})}
 async fn list(&self,c:&Credentials,folder:&str,_:Option<&str>)->Result<Page,ProviderError>{assert_eq!(c.access_token,"account");Ok(Page{entries:if folder=="root" { ["file","cold","folder","doc","sheet","slides","unsupported"].into_iter().map(entry).collect() }else{vec![]},next_page:None,incomplete:false})}
 async fn native_document(&self,c:&Credentials,id:&str)->Result<Entry,ProviderError>{assert_eq!(c.access_token,"account");if self.denied.load(Ordering::SeqCst){Err(ProviderError::Unavailable)}else{Ok(entry(id))}}
 async fn inspect(&self,c:&Credentials,id:&str)->Result<RemoteFile,ProviderError>{assert_eq!(c.access_token,"account");Ok(RemoteFile{entry:entry(id),revision:"etag-1".into(),can_edit:false,can_add_children:false})}
 async fn download(&self,c:&Credentials,e:&Entry,path:&std::path::Path)->Result<(),ProviderError>{assert_eq!(c.access_token,"account");assert_eq!(e.id,"file");self.downloads.fetch_add(1,Ordering::SeqCst);std::fs::write(path,b"hello").unwrap();Ok(())}
}
async fn action(engine:&Engine,reveal:bool,id:&str,success:bool){
 let command=if reveal{Command::Reveal{account_id:"account".into(),entry_id:id.into()}}else{Command::Open{account_id:"account".into(),entry_id:id.into()}};
 engine.command(command).await.unwrap();
 let prefix=format!("{} {}",if reveal{"Reveal"}else{"Open"},if success{"requested"}else{"failed"});
 for _ in 0..300 {let s=engine.command(Command::Snapshot).await.unwrap();if s.notice.as_ref().is_some_and(|n|n.starts_with(&prefix)&&n.contains(&format!("for {id} in account account"))){return}tokio::time::sleep(std::time::Duration::from_millis(10)).await;}
 panic!("No action completion: {:?}",engine.command(Command::Snapshot).await.unwrap().notice);
}
#[tokio::test(flavor="multi_thread",worker_threads=2)]
async fn mounted_search_actions_preserve_identity_and_offline_contents(){
 if std::env::var_os("SYNCJETTY_SEARCH_ACTION_CHILD").is_none(){
  use std::os::unix::fs::PermissionsExt;
  let root=tempfile::tempdir().unwrap();let opener=root.path().join("xdg-open");
  std::fs::write(&opener,"#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$SYNCJETTY_SEARCH_ACTION_ROOT/opened\"\n").unwrap();std::fs::set_permissions(&opener,std::fs::Permissions::from_mode(0o755)).unwrap();
  let output=std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact","mounted_search_actions_preserve_identity_and_offline_contents","--nocapture"]).env("SYNCJETTY_SEARCH_ACTION_CHILD","1").env("SYNCJETTY_SEARCH_ACTION_ROOT",root.path()).env("PATH",format!("{}:{}",root.path().display(),std::env::var("PATH").unwrap())).output().unwrap();
  assert!(output.status.success(),"{}\n{}",String::from_utf8_lossy(&output.stdout),String::from_utf8_lossy(&output.stderr));return;
 }
 let root=std::path::PathBuf::from(std::env::var_os("SYNCJETTY_SEARCH_ACTION_ROOT").unwrap());let mount=root.join("mount");let provider=Arc::new(Provider::default());
 let engine=Engine::open(&root.join("state.sqlite"),Dependencies{drive:provider.clone(),credentials:Arc::new(Vault::default())}).unwrap();
 engine.command(Command::Connect{reconnect:None}).await.unwrap();support::settled(&engine).await;
 engine.command(Command::Activate{account_id:"account".into(),mount_path:mount.clone(),cache_bytes:DEFAULT_CACHE_BYTES,accept_deletion:true}).await.unwrap();
 for _ in 0..300{let s=engine.command(Command::Snapshot).await.unwrap();if matches!(s.accounts[0].mount,MountState::Mounted){break}if let MountState::Failed(e)=&s.accounts[0].mount{panic!("{e}")}tokio::time::sleep(std::time::Duration::from_millis(10)).await;}
 let m=mount.clone();tokio::task::spawn_blocking(move||std::fs::read_dir(m).unwrap().collect::<Vec<_>>()).await.unwrap();
 assert!(engine.command(Command::Reveal{account_id:"other".into(),entry_id:"file".into()}).await.is_err());
 action(&engine,true,"file",true).await;assert_eq!(provider.downloads.load(Ordering::SeqCst),0);
 action(&engine,false,"folder",true).await;assert_eq!(provider.downloads.load(Ordering::SeqCst),0);
 action(&engine,false,"file",true).await;assert_eq!(provider.downloads.load(Ordering::SeqCst),1);
 let m=mount.clone();assert_eq!(tokio::task::spawn_blocking(move||std::fs::read(m.join("shared.txt"))).await.unwrap().unwrap(),b"hello");
 engine.command(Command::SetOffline{account_id:"account".into(),offline:true}).await.unwrap();
 action(&engine,false,"cold",false).await;action(&engine,true,"cold",true).await;action(&engine,false,"file",true).await;assert_eq!(provider.downloads.load(Ordering::SeqCst),1);
 engine.command(Command::SetOffline{account_id:"account".into(),offline:false}).await.unwrap();
 for id in ["doc","sheet","slides"]{action(&engine,false,id,true).await;}
 provider.denied.store(true,Ordering::SeqCst);action(&engine,false,"doc",false).await;action(&engine,false,"unsupported",false).await;
 let opened=std::fs::read_to_string(root.join("opened")).unwrap();let args=opened.lines().collect::<Vec<_>>();
 let mount_s=mount.to_str().unwrap();let folder=mount.join("folder");let file=mount.join("shared.txt");
 assert_eq!(args,vec![mount_s,folder.to_str().unwrap(),file.to_str().unwrap(),mount_s,file.to_str().unwrap(),"https://docs.google.com/document/d/doc/edit","https://docs.google.com/spreadsheets/d/sheet/edit","https://docs.google.com/presentation/d/slides/edit"]);
 assert_eq!(provider.downloads.load(Ordering::SeqCst),1);
 engine.command(Command::Unmount{account_id:"account".into()}).await.unwrap();
 for _ in 0..300 {if !matches!(engine.command(Command::Snapshot).await.unwrap().accounts[0].mount,MountState::Mounted){break}tokio::time::sleep(std::time::Duration::from_millis(10)).await;}
 assert!(engine.command(Command::Reveal{account_id:"account".into(),entry_id:"file".into()}).await.is_err());
 assert!(engine.shutdown().await);
}
