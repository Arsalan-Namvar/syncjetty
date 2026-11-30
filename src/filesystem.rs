//! Thin FUSE adapter; account, discovery and content decisions stay in Engine.
use crate::{engine::EngineRef, Entry};
use fuser::{FileAttr, FileType, Filesystem, ReplyAttr, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, Request};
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
        let entry = self.nodes.get(&ino).ok_or(libc::ENOENT)?;
        let size: u64 = if let Some(bytes) = self.links.get(&ino) { bytes.len() as u64 } else if entry.is_folder() { 0 } else if entry.mime_type.starts_with("application/vnd.google-apps.") { 0 } else { entry.size.as_ref().and_then(|s| s.parse().ok()).ok_or(libc::EOPNOTSUPP)? };
        Ok(FileAttr { ino, size, blocks: size.div_ceil(512), atime: UNIX_EPOCH, mtime: UNIX_EPOCH, ctime: UNIX_EPOCH, crtime: UNIX_EPOCH,
            kind: if entry.is_folder() { FileType::Directory } else { FileType::RegularFile }, perm: if entry.is_folder() { 0o555 } else { 0o444 },
            nlink: if entry.is_folder() { 2 } else { 1 }, uid: unsafe { libc::geteuid() }, gid: unsafe { libc::getegid() }, rdev: 0, blksize: 4096, flags: 0 })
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
        if flags & libc::O_ACCMODE != libc::O_RDONLY || flags & libc::O_TRUNC != 0 { reply.error(libc::EROFS); return; }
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
            match engine.filesystem_content(&account, &entry_id).await {
                Ok(file) => { handles.lock().unwrap().insert(fh, file); reply.opened(fh, fuser::consts::FOPEN_DIRECT_IO); }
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
    fn symlink(&mut self, _: &Request<'_>, _: u64, _: &OsStr, _: &std::path::Path, reply: ReplyEntry) { reply.error(libc::EOPNOTSUPP); }
}
