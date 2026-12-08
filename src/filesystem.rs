//! Thin FUSE adapter; account, discovery and content decisions stay in Engine.
use crate::{engine::EngineRef, Entry};
use fuser::{FileAttr, FileType, Filesystem, ReplyAttr, ReplyCreate, ReplyData, ReplyDirectory, ReplyEmpty, ReplyEntry, ReplyOpen, ReplyWrite, Request, TimeOrNow};
use std::{collections::HashMap, ffi::OsStr, fs::File, os::unix::fs::FileExt, sync::{Arc, Mutex}, time::{Duration, UNIX_EPOCH}};

#[derive(Default)]
pub(crate) struct Namespace {
    epoch: u64,
    entries: HashMap<(u64, String), (String, String)>,
}

pub(crate) struct Invalidation {
    pub(crate) parent: u64,
    pub(crate) name: String,
    parent_id: String,
    entry_id: String,
}

impl Namespace {
    pub(crate) fn take_invalidations<'a>(&mut self, entries: impl Iterator<Item = (&'a str, &'a Entry)>) -> Vec<Invalidation> {
        self.epoch += 1;
        let current = entries.map(|(parent, entry)| ((parent, entry.id.as_str()), entry.mount_name())).collect::<HashMap<_, _>>();
        let mut invalidations = Vec::new();
        self.entries.retain(|(parent, name), (parent_id, entry_id)| {
            if current.get(&(parent_id.as_str(), entry_id.as_str())).is_some_and(|current| current.as_ref() == name.as_str()) { return true; }
            invalidations.push(Invalidation { parent: *parent, name: name.clone(), parent_id: parent_id.clone(), entry_id: entry_id.clone() });
            false
        });
        invalidations
    }

    pub(crate) fn restore(&mut self, invalidations: Vec<Invalidation>) {
        for entry in invalidations { self.entries.entry((entry.parent, entry.name)).or_insert((entry.parent_id, entry.entry_id)); }
    }
}

struct OpenFile {
    ino: u64,
    file: File,
}

struct Node {
    entry: Entry,
    parent: u64,
}

pub(crate) struct StreamedFs {
    engine: EngineRef,
    runtime: tokio::runtime::Handle,
    account: String,
    nodes: HashMap<u64, Node>,
    identities: HashMap<String, u64>,
    namespace: Arc<Mutex<Namespace>>,
    handles: Arc<Mutex<HashMap<u64, OpenFile>>>,
    links: HashMap<u64, Arc<Vec<u8>>>,
    link_handles: HashMap<u64, (u64, Arc<Vec<u8>>)>,
    next_handle: u64,
}
impl StreamedFs {
    pub(crate) fn new(engine: EngineRef, runtime: tokio::runtime::Handle, account: String, root: String, namespace: Arc<Mutex<Namespace>>) -> Self {
        let entry = Entry { shortcut: None, id: root.clone(), name: String::new(), mime_type: "application/vnd.google-apps.folder".into(), parents: vec![], modified_time: None, size: None, version: None, content_revision: None, access: None };
        Self { engine, runtime, account, nodes: HashMap::from([(1, Node { entry, parent: 1 })]), identities: HashMap::from([(root, 1)]), namespace, handles: Arc::new(Mutex::new(HashMap::new())), next_handle: 1, links: HashMap::new(), link_handles: HashMap::new() }
    }
    fn children(&mut self, ino: u64) -> Result<Vec<(u64, Entry)>, i32> {
        let parent = self.entry(ino)?;
        if !parent.is_folder() { return Err(libc::ENOTDIR); }
        if parent.id == "syncjetty:shortcut-targets" { return Ok(Vec::new()); }
        let engine = self.engine.upgrade().ok_or(libc::EIO)?;
        let namespace = self.namespace.clone();
        loop {
            let epoch = namespace.lock().unwrap().epoch;
            let entries = self.runtime.block_on(engine.filesystem_listing(&self.account, &parent.id)).map_err(|error| error.downcast_ref::<std::io::Error>().and_then(|error| error.raw_os_error()).unwrap_or(libc::EIO))?;
            let mut registry = namespace.lock().unwrap();
            // A listing already in flight must not reintroduce a name just invalidated.
            if registry.epoch != epoch { continue; }
            let mut children = Vec::with_capacity(entries.len());
            for entry in entries {
                registry.entries.insert((ino, entry.mount_name().into_owned()), (parent.id.clone(), entry.id.clone()));
                let child = self.add(ino, entry.clone());
                children.push((child, entry));
            }
            return Ok(children);
        }
    }
    fn entry(&self, ino: u64) -> Result<Entry, i32> {
        let node = self.nodes.get(&ino).ok_or(libc::ENOENT)?;
        if ino == 1 { return Ok(node.entry.clone()); }
        let engine = self.engine.upgrade().ok_or(libc::EIO)?;
        self.runtime.block_on(engine.filesystem_entry(&self.account, &node.entry.id))
    }

    fn attr(&self, ino: u64, fh: Option<u64>) -> Result<FileAttr, i32> {
        // Open files outlive their names, including remote moves and deletions.
        let current = self.entry(ino);
        let deleted = matches!(&current, Err(error) if *error == libc::ENOENT);
        let handles = self.handles.lock().unwrap();
        let opened = if let Some(fh) = fh { handles.get(&fh) } else if deleted { handles.values().find(|handle| handle.ino == ino) } else { None };
        let link = if let Some(fh) = fh { self.link_handles.get(&fh) } else if deleted { self.link_handles.values().find(|(node, _)| *node == ino) } else { None };
        let entry = match current {
            Err(libc::ENOENT) if opened.is_some() || link.is_some() => self.nodes.get(&ino).ok_or(libc::ENOENT)?.entry.clone(),
            result => result?,
        };
        let size: u64 = if entry.is_folder() { 0 } else if fh.is_some() || deleted {
            if let Some((_, bytes)) = link { bytes.len() as u64 }
            else { opened.ok_or(libc::EBADF)?.file.metadata().map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?.len() }
        } else if let Some(bytes) = self.links.get(&ino) { bytes.len() as u64 } else if entry.mime_type.starts_with("application/vnd.google-apps.") { 0 } else { entry.size.as_ref().and_then(|s| s.parse().ok()).ok_or(libc::EOPNOTSUPP)? };
        Ok(FileAttr { ino, size, blocks: size.div_ceil(512), atime: UNIX_EPOCH, mtime: UNIX_EPOCH, ctime: UNIX_EPOCH, crtime: UNIX_EPOCH,
            kind: if entry.is_shortcut() { FileType::Symlink } else if entry.is_folder() { FileType::Directory } else { FileType::RegularFile }, perm: if entry.is_shortcut() { 0o777 } else if entry.is_folder() { if entry.id == crate::SHARED_FOLDER_ID || entry.access.as_ref().is_some_and(|access| !access.can_add_children) { 0o555 } else { 0o755 } } else if entry.native_kind().is_some() || entry.access.as_ref().is_some_and(|access| !access.can_edit) { 0o444 } else { 0o644 },
            nlink: if entry.is_folder() { 2 } else { 1 }, uid: unsafe { libc::geteuid() }, gid: unsafe { libc::getegid() }, rdev: 0, blksize: 4096, flags: 0 })
    }
    fn add(&mut self, parent: u64, entry: Entry) -> u64 {
        let next = self.identities.len() as u64 + 1;
        let ino = *self.identities.entry(entry.id.clone()).or_insert(next);
        if self.nodes.get(&ino).map(|node| &node.entry) != Some(&entry) {
            if let Some(bytes) = entry.browser_link(&self.account) { self.links.insert(ino, Arc::new(bytes)); }
            else { self.links.remove(&ino); }
        }
        self.nodes.insert(ino, Node { entry, parent });
        ino
    }
    fn create_entry(&mut self, parent: u64, name: &OsStr, folder: bool) -> Result<u64, i32> {
        let parent_id = self.entry(parent)?.id;
        let name = name.to_str().ok_or(libc::EINVAL)?;
        let engine = self.engine.upgrade().ok_or(libc::EIO)?;
        let entry = self.runtime.block_on(engine.filesystem_create(&self.account, &parent_id, name, folder))?;
        self.namespace.lock().unwrap().entries.insert((parent, entry.mount_name().into_owned()), (parent_id, entry.id.clone()));
        Ok(self.add(parent, entry))
    }
    fn remove_entry(&mut self, parent: u64, name: &OsStr, folder: bool) -> Result<(), i32> {
        let (_, entry) = self.children(parent)?.into_iter().find(|(_, entry)| OsStr::new(entry.mount_name().as_ref()) == name).ok_or(libc::ENOENT)?;
        if entry.is_folder() != folder { return Err(if folder { libc::ENOTDIR } else { libc::EISDIR }); }
        let engine = self.engine.upgrade().ok_or(libc::EIO)?;
        self.runtime.block_on(engine.filesystem_delete(&self.account, &entry.id))?;
        // Keep nodes and handles: an unlinked open file retains its inode.
        let mut namespace = self.namespace.lock().unwrap();
        namespace.epoch += 1;
        namespace.entries.remove(&(parent, name.to_string_lossy().into_owned()));
        Ok(())
    }
}
impl Filesystem for StreamedFs {
    fn readlink(&mut self, _: &Request<'_>, ino: u64, reply: ReplyData) {
        use std::os::unix::ffi::OsStrExt;
        let result = self.entry(ino).and_then(|entry| {
            if !entry.is_shortcut() { return Err(libc::EINVAL); }
            let engine = self.engine.upgrade().ok_or(libc::EIO)?;
            self.runtime.block_on(engine.shortcut_link(&self.account, &entry.id)).map_err(|error| crate::engine::filesystem_error(error))
        });
        match result { Ok(path) => reply.data(path.as_os_str().as_bytes()), Err(error) => reply.error(error) }
    }
    fn lookup(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEntry) {
        let special = (|| {
            let entry = self.entry(parent)?;
            let engine = self.engine.upgrade().ok_or(libc::EIO)?;
            if parent == 1 && name == OsStr::new(".syncjetty-targets") {
                let entry = self.runtime.block_on(engine.filesystem_entry(&self.account, "syncjetty:shortcut-targets"))?;
                return Ok(Some(self.add(parent, entry)));
            }
            if entry.id == "syncjetty:shortcut-targets" {
                let source = name.to_str().ok_or(libc::EINVAL)?;
                let target = self.runtime.block_on(engine.shortcut_portal_target(&self.account, source)).map_err(crate::engine::filesystem_error)?;
                return Ok(Some(self.add(parent, target)));
            }
            Ok(None)
        })();
        match special {
            Ok(Some(ino)) => { match self.attr(ino, None) { Ok(attr) => reply.entry(&Duration::ZERO, &attr, 0), Err(error) => reply.error(error) }; return; },
            Err(error) => { reply.error(error); return; },
            Ok(None) => {},
        }
        match self.children(parent).and_then(|entries| entries.into_iter().find(|(_, entry)| OsStr::new(entry.mount_name().as_ref()) == name).map(|(ino, _)| ino).ok_or(libc::ENOENT)).and_then(|ino| self.attr(ino, None)) {
            Ok(attr) => reply.entry(&Duration::ZERO, &attr, 0), Err(error) => reply.error(error),
        }
    }
    fn getattr(&mut self, _: &Request<'_>, ino: u64, fh: Option<u64>, reply: ReplyAttr) {
        match self.attr(ino, fh) { Ok(attr) => reply.attr(&Duration::ZERO, &attr), Err(error) => reply.error(error) }
    }
    fn readdir(&mut self, _: &Request<'_>, ino: u64, _: u64, offset: i64, mut reply: ReplyDirectory) {
        let entries = match self.children(ino) { Ok(entries) => entries, Err(error) => { reply.error(error); return; } };
        let mut rows = vec![(ino, FileType::Directory, ".".to_owned()), (self.nodes[&ino].parent, FileType::Directory, "..".to_owned())];
        rows.extend(entries.into_iter().map(|(ino, entry)| (ino, if entry.is_shortcut() { FileType::Symlink } else if entry.is_folder() { FileType::Directory } else { FileType::RegularFile }, entry.mount_name().into_owned())));
        for (index, (ino, kind, name)) in rows.into_iter().enumerate().skip(offset.max(0) as usize) {
            if reply.add(ino, (index + 1) as i64, kind, name) { break; }
        }
        reply.ok();
    }
    fn open(&mut self, _: &Request<'_>, ino: u64, flags: i32, reply: ReplyOpen) {
        let writable = flags & libc::O_ACCMODE != libc::O_RDONLY || flags & libc::O_TRUNC != 0;
        let entry = match self.entry(ino) { Ok(entry) => entry, Err(error) => { reply.error(error); return; } };
        if entry.is_folder() { reply.error(libc::EISDIR); return; }
        if entry.is_shortcut() { reply.error(libc::ELOOP); return; }
        if entry.native_kind().is_some() {
            if writable { reply.error(libc::EACCES); return; }
            let Some(engine) = self.engine.upgrade() else { reply.error(libc::EIO); return; };
            let valid = self.runtime.block_on(engine.native_link_available(&self.account, &entry.id));
            if !valid { reply.error(libc::ENOENT); return; }
            let Some(bytes) = self.links.get(&ino).cloned() else { reply.error(libc::EIO); return; };
            let fh = self.next_handle; self.next_handle += 1;
            self.link_handles.insert(fh, (ino, bytes)); reply.opened(fh, fuser::consts::FOPEN_DIRECT_IO); return;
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
                    handles.lock().unwrap().insert(fh, OpenFile { ino, file }); reply.opened(fh, fuser::consts::FOPEN_DIRECT_IO);
                }
                Err(error) => reply.error(error),
            }
        });
    }
    fn read(&mut self, _: &Request<'_>, _: u64, fh: u64, offset: i64, size: u32, _: i32, _: Option<u64>, reply: ReplyData) {
        if offset < 0 { reply.error(libc::EINVAL); return; }
        if let Some((_, bytes)) = self.link_handles.get(&fh) {
            let start = (offset as usize).min(bytes.len());
            reply.data(&bytes[start..start.saturating_add(size as usize).min(bytes.len())]); return;
        }
        let handles = self.handles.lock().unwrap();
        let Some(handle) = handles.get(&fh) else { reply.error(libc::EBADF); return; };
        let mut buffer = vec![0; size as usize];
        match handle.file.read_at(&mut buffer, offset as u64) { Ok(count) => reply.data(&buffer[..count]), Err(error) => reply.error(error.raw_os_error().unwrap_or(libc::EIO)) }
    }
    fn release(&mut self, _: &Request<'_>, _: u64, fh: u64, _: i32, _: Option<u64>, _: bool, reply: ReplyEmpty) {
        self.link_handles.remove(&fh);
        self.handles.lock().unwrap().remove(&fh); reply.ok();
        if let Some(engine) = self.engine.upgrade() {
            let account = self.account.clone();
            self.runtime.spawn(async move { engine.enqueue_cache_trim(account); });
        }
    }
    fn create(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, _: u32, _: u32, _: i32, reply: ReplyCreate) {
        let result = self.create_entry(parent, name, false).and_then(|ino| {
            let engine = self.engine.upgrade().ok_or(libc::EIO)?;
            let entry = &self.nodes[&ino].entry;
            let file = self.runtime.block_on(engine.filesystem_writable(&self.account, &entry.id))?;
            let fh = self.next_handle; self.next_handle += 1;
            self.handles.lock().unwrap().insert(fh, OpenFile { ino, file });
            Ok((self.attr(ino, Some(fh))?, fh))
        });
        match result { Ok((attr, fh)) => reply.created(&Duration::ZERO, &attr, 0, fh, fuser::consts::FOPEN_DIRECT_IO), Err(error) => reply.error(error) }
    }
    fn mkdir(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, _: u32, _: u32, reply: ReplyEntry) {
        match self.create_entry(parent, name, true).and_then(|ino| self.attr(ino, None)) { Ok(attr) => reply.entry(&Duration::ZERO, &attr, 0), Err(error) => reply.error(error) }
    }
    fn rename(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, newparent: u64, newname: &OsStr, flags: u32, reply: ReplyEmpty) {
        let result = (|| {
            if flags & !(libc::RENAME_NOREPLACE as u32) != 0 { return Err(libc::EINVAL); }
            let destination = self.entry(newparent)?;
            if !destination.is_folder() { return Err(libc::ENOTDIR); }
            let (_, entry) = self.children(parent)?.into_iter().find(|(_, entry)| OsStr::new(entry.mount_name().as_ref()) == name).ok_or(libc::ENOENT)?;
            let newname = newname.to_str().ok_or(libc::EINVAL)?;
            let engine = self.engine.upgrade().ok_or(libc::EIO)?;
            let entry = self.runtime.block_on(engine.filesystem_rename(&self.account, &entry.id, &destination.id, newname, flags == 0))?;
            {
                let mut namespace = self.namespace.lock().unwrap();
                namespace.epoch += 1;
                namespace.entries.remove(&(parent, name.to_string_lossy().into_owned()));
                namespace.entries.insert((newparent, entry.mount_name().into_owned()), (destination.id, entry.id.clone()));
            }
            self.add(newparent, entry);
            Ok(())
        })();
        match result { Ok(()) => reply.ok(), Err(error) => reply.error(error) }
    }
    fn unlink(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        match self.remove_entry(parent, name, false) { Ok(()) => reply.ok(), Err(error) => reply.error(error) }
    }
    fn rmdir(&mut self, _: &Request<'_>, parent: u64, name: &OsStr, reply: ReplyEmpty) {
        match self.remove_entry(parent, name, true) { Ok(()) => reply.ok(), Err(error) => reply.error(error) }
    }
    fn write(&mut self, _: &Request<'_>, ino: u64, fh: u64, offset: i64, data: &[u8], _: u32, _: i32, _: Option<u64>, reply: ReplyWrite) {
        if offset < 0 { reply.error(libc::EINVAL); return; }
        let result = (|| {
            let entry = &self.nodes.get(&ino).ok_or(libc::ENOENT)?.entry;
            let file = self.handles.lock().unwrap().get(&fh).ok_or(libc::EBADF)?.file.try_clone().map_err(|_| libc::EIO)?;
            let engine = self.engine.upgrade().ok_or(libc::EIO)?;
            self.runtime.block_on(engine.filesystem_write(&self.account, &entry.id, &file, offset as u64, data, None))
        })();
        match result { Ok(bytes) => reply.written(bytes), Err(error) => reply.error(error) }
    }
    fn setattr(&mut self, _: &Request<'_>, ino: u64, _: Option<u32>, _: Option<u32>, _: Option<u32>, size: Option<u64>, _: Option<TimeOrNow>, _: Option<TimeOrNow>, _: Option<std::time::SystemTime>, fh: Option<u64>, _: Option<std::time::SystemTime>, _: Option<std::time::SystemTime>, _: Option<std::time::SystemTime>, _: Option<u32>, reply: ReplyAttr) {
        let result = (|| {
            if let Some(size) = size {
                let entry = if fh.is_some() { self.nodes.get(&ino).ok_or(libc::ENOENT)?.entry.clone() } else { self.entry(ino)? };
                let engine = self.engine.upgrade().ok_or(libc::EIO)?;
                let file = if let Some(fh) = fh {
                    self.handles.lock().unwrap().get(&fh).ok_or(libc::EBADF)?.file.try_clone().map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?
                } else { self.runtime.block_on(engine.filesystem_writable(&self.account, &entry.id))? };
                self.runtime.block_on(engine.filesystem_write(&self.account, &entry.id, &file, 0, &[], Some(size)))?;
            }
            self.attr(ino, fh)
        })();
        match result { Ok(attr) => reply.attr(&Duration::ZERO, &attr), Err(error) => reply.error(error) }
    }
    fn flush(&mut self, _: &Request<'_>, _: u64, fh: u64, _: u64, reply: ReplyEmpty) {
        if self.link_handles.contains_key(&fh) { reply.ok(); return; }
        match self.handles.lock().unwrap().get(&fh).ok_or(libc::EBADF).and_then(|handle| handle.file.sync_all().map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))) { Ok(()) => reply.ok(), Err(error) => reply.error(error) }
    }
    fn fsync(&mut self, _: &Request<'_>, _: u64, fh: u64, _: bool, reply: ReplyEmpty) {
        if self.link_handles.contains_key(&fh) { reply.ok(); return; }
        match self.handles.lock().unwrap().get(&fh).ok_or(libc::EBADF).and_then(|handle| handle.file.sync_all().map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))) { Ok(()) => reply.ok(), Err(error) => reply.error(error) }
    }
    fn symlink(&mut self, _: &Request<'_>, _: u64, _: &OsStr, _: &std::path::Path, reply: ReplyEntry) { reply.error(libc::EOPNOTSUPP); }
}
