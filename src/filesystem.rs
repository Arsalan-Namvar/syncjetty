//! Thin FUSE adapter; account, discovery and content decisions stay in Engine.
use crate::{engine::EngineRef, Entry};
use fuser::{FileAttr, FileType, Filesystem, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyWrite, Request, TimeOrNow};
use std::{collections::HashMap, ffi::OsStr, fs::File, os::unix::fs::FileExt, sync::{Arc, Mutex}, time::{Duration, UNIX_EPOCH}};

pub(crate) struct StreamedFs {
    engine: EngineRef,
    runtime: tokio::runtime::Handle,
    account: String,
    nodes: HashMap<u64, Entry>,
    identities: HashMap<String, u64>,
    handles: Arc<Mutex<HashMap<u64, File>>>,
    links: HashMap<u64, Arc<Vec<u8>>>,
    link_handles: HashMap<u64, Arc<Vec<u8>>>,
    next_handle: u64,
}
impl StreamedFs {
    pub(crate) fn new(engine: EngineRef, runtime: tokio::runtime::Handle, account: String, root: String) -> Self {
        let entry = Entry { id: root.clone(), name: String::new(), mime_type: "application/vnd.google-apps.folder".into(), parents: vec![], modified_time: None, size: None, version: None };
        Self { engine, runtime, account, nodes: HashMap::from([(1, entry)]), identities: HashMap::from([(root, 1)]), handles: Arc::new(Mutex::new(HashMap::new())), next_handle: 1, links: HashMap::new(), link_handles: HashMap::new() }
    }
    fn children(&mut self, ino: u64) -> Result<Vec<(u64, Entry)>, i32> {
        let parent = self.nodes.get(&ino).ok_or(libc::ENOENT)?;
        if !parent.is_folder() { return Err(libc::ENOTDIR); }
        let engine = self.engine.upgrade().ok_or(libc::EIO)?;
        let entries = self.runtime.block_on(engine.filesystem_listing(&self.account, &parent.id)).map_err(|_| libc::EIO)?;
        let mut children = Vec::with_capacity(entries.len());
        for entry in entries {
            let next = self.identities.len() as u64 + 1;
            let ino = *self.identities.entry(entry.id.clone()).or_insert(next);
            if self.nodes.get(&ino) != Some(&entry) {
                if let Some(bytes) = entry.browser_link(&self.account) { self.links.insert(ino, Arc::new(bytes)); }
                else { self.links.remove(&ino); }
            }
            self.nodes.insert(ino, entry.clone());
            children.push((ino, entry));
        }
        Ok(children)
    }
    fn attr(&self, ino: u64) -> Result<FileAttr, i32> {
        let mut entry = self.nodes.get(&ino).ok_or(libc::ENOENT)?.clone();
        if ino != 1 {
            if let Some(engine) = self.engine.upgrade() {
                if let Ok(current) = self.runtime.block_on(engine.filesystem_entry(&self.account, &entry.id)) { entry = current; }
            }
        }
        let size: u64 = if let Some(bytes) = self.links.get(&ino) { bytes.len() as u64 } else if entry.is_folder() { 0 } else if entry.mime_type.starts_with("application/vnd.google-apps.") { 0 } else { entry.size.as_ref().and_then(|s| s.parse().ok()).ok_or(libc::EOPNOTSUPP)? };
        Ok(FileAttr { ino, size, blocks: size.div_ceil(512), atime: UNIX_EPOCH, mtime: UNIX_EPOCH, ctime: UNIX_EPOCH, crtime: UNIX_EPOCH,
            kind: if entry.is_folder() { FileType::Directory } else { FileType::RegularFile }, perm: if entry.is_folder() { 0o755 } else if entry.native_kind().is_some() { 0o444 } else { 0o644 },
            nlink: if entry.is_folder() { 2 } else { 1 }, uid: unsafe { libc::geteuid() }, gid: unsafe { libc::getegid() }, rdev: 0, blksize: 4096, flags: 0 })
    }
    fn add(&mut self, entry: Entry) -> u64 {
        let next = self.identities.len() as u64 + 1;
        let ino = *self.identities.entry(entry.id.clone()).or_insert(next);
        self.nodes.insert(ino, entry);
        ino
    }
    fn create_entry(&mut self, parent: u64, name: &OsStr, folder: bool) -> Result<u64, i32> {
        let parent = self.nodes.get(&parent).ok_or(libc::ENOENT)?.id.clone();
        let name = name.to_str().ok_or(libc::EINVAL)?;
        let engine = self.engine.upgrade().ok_or(libc::EIO)?;
        let entry = self.runtime.block_on(engine.filesystem_create(&self.account, &parent, name, folder))?;
        Ok(self.add(entry))
    }
}
impl Filesystem for StreamedFs {
    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        match self.children(parent).and_then(|entries| entries.into_iter().find(|(_, entry)| OsStr::new(entry.mount_name().as_ref()) == name).map(|(ino, _)| ino).ok_or(libc::ENOENT)).and_then(|ino| self.attr(ino)) {
            Ok(attr) => reply.entry(&Duration::ZERO, &attr, 0), Err(error) => reply.error(error),
        }
    }
    fn getattr(&mut self, _: &Request<'_>, ino: u64, _: Option<u64>, reply: ReplyAttr) {
        match self.attr(ino) { Ok(attr) => reply.attr(&Duration::ZERO, &attr), Err(error) => reply.error(error) }
    }
    fn readdir(&mut self, _: &Request<'_>, ino: u64, _: u64, offset: i64, mut reply: ReplyDirectory) {
        let entries = match self.children(ino) { Ok(entries) => entries, Err(error) => { reply.error(error); return; } };
        let mut rows = vec![(ino, FileType::Directory, ".".to_owned()), (1, FileType::Directory, "..".to_owned())];
        rows.extend(entries.into_iter().map(|(ino, entry)| (ino, if entry.is_folder() { FileType::Directory } else { FileType::RegularFile }, entry.mount_name().into_owned())));
        for (index, (ino, kind, name)) in rows.into_iter().enumerate().skip(offset.max(0) as usize) {
            if reply.add(ino, (index + 1) as i64, kind, name) { break; }
        }
        reply.ok();
    }
    fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        let writable = flags & libc::O_ACCMODE != libc::O_RDONLY || flags & libc::O_TRUNC != 0;
        let Some(entry) = self.nodes.get(&ino) else { reply.error(libc::ENOENT); return; };
        if entry.is_folder() { reply.error(libc::EISDIR); return; }
        if entry.native_kind().is_some() {
            let Some(engine) = self.engine.upgrade() else { reply.error(libc::EIO); return; };
            let valid = self.runtime.block_on(engine.native_link_available(&self.account, &entry.id));
            if !valid { reply.error(libc::ENOENT); return; }
            let Some(bytes) = self.links.get(&ino).cloned() else { reply.error(libc::EIO); return; };
            let fh = self.next_handle; self.next_handle += 1;
            self.link_handles.insert(fh, bytes); reply.opened(fh, fuser::consts::FOPEN_DIRECT_IO); return;
        }
        let Some(engine) = self.engine.upgrade() else { reply.error(libc::EIO); return; };
        let entry_id = entry.id.clone();
        let account = self.account.clone();
        let handles = self.handles.clone();
        let fh = self.next_handle;
        self.next_handle += 1;
        // A remote transfer must not stall cached opens on this FUSE session.
        self.runtime.spawn(async move {
            let result = if writable { engine.filesystem_writable(&account, &entry_id).await } else { engine.filesystem_content(&account, &entry_id).await };
            match result {
                Ok(file) => {
                    if flags & libc::O_TRUNC != 0 {
                        if let Err(error) = engine.filesystem_write(&account, &entry_id, &file, 0, &[], Some(0)).await { reply.error(error); return; }
                    }
                    handles.lock().unwrap().insert(fh, file); reply.opened(fh, fuser::consts::FOPEN_DIRECT_IO);
                }
                Err(error) => reply.error(error),
            }
        });
    }
    fn read(&mut self, _: &Request<'_>, _: u64, fh: u64, offset: i64, size: u32, _: i32, _: Option<u64>, reply: ReplyData) {
        if offset < 0 { reply.error(libc::EINVAL); return; }
        if let Some(bytes) = self.link_handles.get(&fh) {
            let start = (offset as usize).min(bytes.len());
            reply.data(&bytes[start..start.saturating_add(size as usize).min(bytes.len())]); return;
        }
        let handles = self.handles.lock().unwrap();
        let Some(file) = handles.get(&fh) else { reply.error(libc::EBADF); return; };
        let mut buffer = vec![0; size as usize];
        match file.read_at(&mut buffer, offset as u64) { Ok(count) => reply.data(&buffer[..count]), Err(error) => reply.error(error.raw_os_error().unwrap_or(libc::EIO)) }
    }
    fn release(&mut self, _: &Request<'_>, _: u64, fh: u64, _: i32, _: Option<u64>, _: bool, reply: ReplyEmpty) {
        self.link_handles.remove(&fh);
        self.handles.lock().unwrap().remove(&fh); reply.ok();
    }
    fn create(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, _: u32, _: u32, _: i32, reply: ReplyCreate) {
        let result = self.create_entry(parent, name, false).and_then(|ino| {
            let engine = self.engine.upgrade().ok_or(libc::EIO)?;
            let entry = &self.nodes[&ino];
            let file = self.runtime.block_on(engine.filesystem_writable(&self.account, &entry.id))?;
            let fh = self.next_handle; self.next_handle += 1;
            self.handles.lock().unwrap().insert(fh, file);
            Ok((self.attr(ino)?, fh))
        });
        match result { Ok((attr, fh)) => reply.created(&Duration::ZERO, &attr, 0, fh, fuser::consts::FOPEN_DIRECT_IO), Err(error) => reply.error(error) }
    }
    fn mkdir(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, _: u32, _: u32, reply: ReplyEntry) {
        match self.create_entry(parent, name, true).and_then(|ino| self.attr(ino)) { Ok(attr) => reply.entry(&Duration::ZERO, &attr, 0), Err(error) => reply.error(error) }
    }
    fn write(&mut self, _: &Request<'_>, ino: u64, fh: u64, offset: i64, data: &[u8], _: u32, _: i32, _: Option<u64>, reply: ReplyWrite) {
        if offset < 0 { reply.error(libc::EINVAL); return; }
        let result = (|| {
            let entry = self.nodes.get(&ino).ok_or(libc::ENOENT)?;
            let file = self.handles.lock().unwrap().get(&fh).ok_or(libc::EBADF)?.try_clone().map_err(|_| libc::EIO)?;
            let engine = self.engine.upgrade().ok_or(libc::EIO)?;
            self.runtime.block_on(engine.filesystem_write(&self.account, &entry.id, &file, offset as u64, data, None))
        })();
        match result { Ok(bytes) => reply.written(bytes), Err(error) => reply.error(error) }
    }
    fn setattr(&mut self, _: &Request<'_>, ino: u64, _: Option<u32>, _: Option<u32>, _: Option<u32>, size: Option<u64>, _: Option<TimeOrNow>, _: Option<TimeOrNow>, _: Option<std::time::SystemTime>, _: Option<u64>, _: Option<std::time::SystemTime>, _: Option<std::time::SystemTime>, _: Option<std::time::SystemTime>, _: Option<u32>, reply: ReplyAttr) {
        let result = (|| {
            if let Some(size) = size {
                let entry = self.nodes.get(&ino).ok_or(libc::ENOENT)?;
                let engine = self.engine.upgrade().ok_or(libc::EIO)?;
                let file = self.runtime.block_on(engine.filesystem_writable(&self.account, &entry.id))?;
                self.runtime.block_on(engine.filesystem_write(&self.account, &entry.id, &file, 0, &[], Some(size)))?;
            }
            self.attr(ino)
        })();
        match result { Ok(attr) => reply.attr(&Duration::ZERO, &attr), Err(error) => reply.error(error) }
    }
    fn flush(&mut self, _: &Request<'_>, _: u64, fh: u64, _: u64, reply: ReplyEmpty) {
        match self.handles.lock().unwrap().get(&fh).ok_or(libc::EBADF).and_then(|f| f.sync_all().map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))) { Ok(()) => reply.ok(), Err(error) => reply.error(error) }
    }
    fn fsync(&mut self, _: &Request<'_>, _: u64, fh: u64, _: bool, reply: ReplyEmpty) {
        match self.handles.lock().unwrap().get(&fh).ok_or(libc::EBADF).and_then(|f| f.sync_all().map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))) { Ok(()) => reply.ok(), Err(error) => reply.error(error) }
    }
    fn symlink(&mut self, _: &Request<'_>, _: u64, _: &OsStr, _: &std::path::Path, reply: ReplyEntry) { reply.error(libc::EOPNOTSUPP); }
}
