//! Writable Dokan volume. Only modified objects enter the private NTFS working
//! tree. Unchanged paths, directory children and all base data are borrowed
//! from the immutable volume. File IDs are never recycled within a session.
use super::*;
use std::collections::HashSet;
use std::sync::{
    RwLock,
    atomic::{AtomicU64, Ordering},
};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, GetDiskFreeSpaceExW};
const EXISTS: i32 = 0xc0000035u32 as i32;
const DENIED: i32 = 0xc0000022u32 as i32;
const NO_PATH: i32 = 0xc000003au32 as i32;
const NOT_EMPTY: i32 = 0xc0000101u32 as i32;
const NO_SPACE: i32 = 0xc000007fu32 as i32;
type Response<T> = std::result::Result<T, i32>;

pub(super) struct Overlay {
    tree: RwLock<Tree>,
    errors: AtomicU64,
    writes: AtomicU64,
    bytes: AtomicU64,
}
struct Tree {
    root: PathBuf,
    next: usize,
    // Only changed files and new directories, never a second full index.
    extra: HashMap<usize, stream::Node>,
    lookup: HashMap<String, usize>,
    added: HashMap<usize, Vec<usize>>,
    hidden: HashSet<usize>,
}
impl Tree {
    fn new(root: PathBuf, v: &Volume, session: &changes::Session) -> Result<Self> {
        let mut t = Self {
            root,
            next: v.nodes.len(),
            extra: HashMap::new(),
            lookup: HashMap::new(),
            added: HashMap::new(),
            hidden: HashSet::new(),
        };
        for (i, n) in v.nodes.iter().enumerate() {
            if !n.dir && session.hidden(&n.path) {
                t.hidden.insert(i);
            }
        }
        let mut stack = vec![(0, t.root.clone())];
        while let Some((parent, p)) = stack.pop() {
            for e in fs::read_dir(p)? {
                let p = e?.path();
                let m = p.symlink_metadata()?;
                ensure!(
                    m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                    "Unexpected link in working files"
                );
                let path = p
                    .strip_prefix(&t.root)?
                    .to_str()
                    .context("Unsupported save path")?
                    .to_owned();
                ensure!(clean(&path), "Invalid save path");
                let id = if let Some(id) = t.find(v, &path) {
                    ensure!(
                        v.nodes.get(id).is_some_and(|n| n.dir) && m.is_dir(),
                        "Conflicting save"
                    );
                    id
                } else {
                    t.add(path, parent, m.is_dir(), m.len(), None)
                };
                if m.is_dir() {
                    stack.push((id, p));
                }
            }
        }
        Ok(t)
    }
    fn node<'a>(&'a self, v: &'a Volume, id: usize) -> Response<&'a stream::Node> {
        self.extra
            .get(&id)
            .or_else(|| {
                if self.hidden.contains(&id) {
                    None
                } else {
                    v.nodes.get(id)
                }
            })
            .ok_or(MISSING)
    }
    fn find(&self, v: &Volume, path: &str) -> Option<usize> {
        if !self.lookup.is_empty() {
            if let Some(id) = self.lookup.get(&path.to_lowercase()) {
                return Some(*id);
            }
        }
        v.lookup(path).filter(|i| !self.hidden.contains(i))
    }
    unsafe fn id(&self, v: &Volume, path: Name, info: Info) -> Response<usize> {
        if let Some(id) = (*info).context.checked_sub(1) {
            self.node(v, id as usize)?;
            return Ok(id as usize);
        }
        self.find(v, &relative(path)?).ok_or(MISSING)
    }
    fn children<'a>(&'a self, v: &'a Volume, id: usize) -> impl Iterator<Item = usize> + 'a {
        v.nodes
            .get(id)
            .into_iter()
            .flat_map(|n| n.children.iter())
            .filter(|i| !self.hidden.contains(i))
            .chain(self.added.get(&id).into_iter().flatten())
            .copied()
    }
    fn add(
        &mut self,
        path: String,
        parent: usize,
        dir: bool,
        size: u64,
        reuse: Option<usize>,
    ) -> usize {
        let id = reuse.unwrap_or_else(|| {
            let i = self.next;
            self.next += 1;
            i
        });
        self.lookup.insert(path.to_lowercase(), id);
        self.added.entry(parent).or_default().push(id);
        self.extra.insert(
            id,
            stream::Node {
                path,
                parent,
                dir,
                size,
                children: vec![],
            },
        );
        id
    }
    fn forget(&mut self, v: &Volume, id: usize) {
        if let Some(n) = self.extra.remove(&id) {
            self.lookup.remove(&n.path.to_lowercase());
            if let Some(ids) = self.added.get_mut(&n.parent) {
                ids.retain(|i| *i != id);
            }
        }
        if id < v.nodes.len() {
            self.hidden.insert(id);
        }
    }
    fn parent(&self, v: &Volume, path: &str) -> Response<(usize, String)> {
        let (prefix, leaf) = path.rsplit_once('\\').unwrap_or(("", path));
        if leaf.is_empty() {
            return Err(DENIED);
        }
        let id = self.find(v, prefix).ok_or(NO_PATH)?;
        let p = self.node(v, id)?;
        if !p.dir {
            return Err(NOT_DIR);
        }
        Ok((
            id,
            if p.path.is_empty() {
                leaf.to_owned()
            } else {
                format!("{}\\{}", p.path, leaf)
            },
        ))
    }
    // Never use a raw request path as a native path. Only known tree nodes
    // and a validated single child name may be joined to the working root.
    fn native(&self, path: &str, create_parent: bool) -> Response<PathBuf> {
        let mut base = self.root.clone();
        let mut parts = path.split('\\').peekable();
        while parts.peek().is_some() {
            plain(&base).map_err(|_| DENIED)?;
            base.push(parts.next().unwrap());
            if create_parent && parts.peek().is_some() {
                match fs::create_dir(&base) {
                    Ok(()) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                    Err(e) => return Err(io(e)),
                }
            }
        }
        if let Ok(m) = base.symlink_metadata() {
            if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(DENIED);
            }
        }
        Ok(base)
    }
    fn promote(&mut self, v: &Volume, id: usize, truncate: bool) -> Response<PathBuf> {
        let n = self.node(v, id)?;
        if n.dir {
            return Err(IS_DIR);
        }
        let path = n.path.clone();
        let size = n.size;
        let parent = n.parent;
        let p = self.native(&path, true)?;
        if self.extra.contains_key(&id) {
            if truncate {
                writable(&p)?.set_len(0).map_err(io)?;
                self.extra.get_mut(&id).unwrap().size = 0;
            }
        } else {
            // Publish only after a complete copy. CREATE_ALWAYS skips decoding.
            let mut out =
                tempfile::NamedTempFile::new_in(p.parent().ok_or(NO_PATH)?).map_err(io)?;
            if !truncate {
                let mut buf = vec![0; MAX.min(size as usize)];
                let mut off = 0;
                while off < size {
                    let n = v.stage_read(id, off, &mut buf).map_err(|_| IO_ERROR)?;
                    if n == 0 {
                        return Err(IO_ERROR);
                    }
                    out.write_all(&buf[..n]).map_err(io)?;
                    off += n as u64;
                }
            }
            out.persist_noclobber(&p).map_err(|e| io(e.error))?;
            self.hidden.insert(id);
            self.add(
                path,
                parent,
                false,
                if truncate { 0 } else { size },
                Some(id),
            );
        }
        Ok(p)
    }
    fn can_delete(&self, v: &Volume, id: usize) -> Response<()> {
        if id == 0 {
            return Err(DENIED);
        }
        if self.node(v, id)?.dir && self.children(v, id).next().is_some() {
            return Err(NOT_EMPTY);
        }
        Ok(())
    }
    fn remove(&mut self, v: &Volume, id: usize) -> Response<()> {
        self.can_delete(v, id)?;
        let n = self.node(v, id)?;
        if self.extra.contains_key(&id) || n.dir {
            let p = self.native(&n.path, false)?;
            if n.dir {
                match fs::remove_dir(&p) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                    r => r.map_err(io)?,
                }
            } else {
                fs::remove_file(p).map_err(io)?;
            }
        }
        self.forget(v, id);
        Ok(())
    }
    fn descriptor(&self, d: &Disk, id: usize) -> Response<BY_HANDLE_FILE_INFORMATION> {
        let n = self.node(&d.volume, id)?;
        let mut m = d.metadata(0);
        if let Some(&time) = d.original_times.get(id) {
            m.ftLastWriteTime = time;
        }
        let index = id as u64 + 1;
        m.nFileIndexLow = index as u32;
        m.nFileIndexHigh = (index >> 32) as u32;
        m.dwFileAttributes = if n.dir {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        m.nFileSizeLow = n.size as u32;
        m.nFileSizeHigh = (n.size >> 32) as u32;
        if self.extra.contains_key(&id) {
            let native = self
                .native(&n.path, false)?
                .symlink_metadata()
                .map_err(io)?;
            let stamp = |t: u64| FILETIME {
                dwLowDateTime: t as u32,
                dwHighDateTime: (t >> 32) as u32,
            };
            m.ftCreationTime = stamp(native.creation_time());
            m.ftLastWriteTime = stamp(native.last_write_time());
            m.ftLastAccessTime = stamp(native.last_access_time());
        }
        Ok(m)
    }
}
fn writable(p: &Path) -> Response<File> {
    File::options()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(p)
        .map_err(io)
}
fn io(e: std::io::Error) -> i32 {
    match e.raw_os_error() {
        Some(112 | 39) => NO_SPACE,
        Some(32) => 0xc0000043u32 as i32,
        Some(80 | 183) => EXISTS,
        _ => IO_ERROR,
    }
}
unsafe fn relative(name: Name) -> Response<String> {
    if name.is_null() {
        return Err(INVALID);
    }
    let n = (0..32768).find(|i| *name.add(*i) == 0).ok_or(INVALID)?;
    let raw = String::from_utf16(std::slice::from_raw_parts(name, n)).map_err(|_| INVALID)?;
    let s = raw.trim_matches('\\');
    if !s.is_empty()
        && (!clean(s)
            || s.contains(['<', '>', '"', '|', '?', '*'])
            || s.split('\\')
                .any(|p| p.encode_utf16().count() > 255 || p.chars().any(|c| c.is_control())))
    {
        return Err(INVALID);
    }
    Ok(s.to_owned())
}
unsafe fn run(info: Info, f: impl FnOnce(&Disk, &Overlay) -> Response<()>) -> i32 {
    dispatch(info, |d| {
        let Some(o) = d.overlay.as_ref() else {
            return READ_ONLY;
        };
        let result = catch_unwind(AssertUnwindSafe(|| f(d, o))).unwrap_or(Err(IO_ERROR));
        if let Err(e) = result {
            if matches!(e, IO_ERROR | NO_SPACE) {
                o.errors.fetch_add(1, Ordering::Relaxed);
            }
            e
        } else {
            0
        }
    })
}

unsafe extern "system" fn create(
    name: Name,
    _: Ptr,
    _access: u32,
    _attr: u32,
    _share: u32,
    disposition: u32,
    options: u32,
    info: Info,
) -> i32 {
    run(info, |d, o| {
        let v = &d.volume;
        let path = relative(name)?;
        if disposition > 5 {
            return Err(INVALID);
        }
        let directory = (*info).directory != 0 || options & 1 != 0;
        let overwrite = matches!(disposition, 0 | 4 | 5);
        // Frequent FILE_OPEN calls only need a shared read lock.
        if disposition == 1 {
            let t = o.tree.read().map_err(|_| IO_ERROR)?;
            let id = t.find(v, &path).ok_or(MISSING)?;
            let dir = t.node(v, id)?.dir;
            if dir && options & 0x40 != 0 {
                return Err(IS_DIR);
            }
            if !dir && directory {
                return Err(NOT_DIR);
            }
            (*info).directory = dir as u8;
            (*info).context = id as u64 + 1;
            return Ok(());
        }
        let mut t = o.tree.write().map_err(|_| IO_ERROR)?;
        let existing = t.find(v, &path);
        let id = if let Some(id) = existing {
            if disposition == 2 {
                return Err(EXISTS);
            }
            let dir = t.node(v, id)?.dir;
            if dir && (options & 0x40 != 0 || overwrite) {
                return Err(IS_DIR);
            }
            if !dir && directory {
                return Err(NOT_DIR);
            }
            if overwrite {
                t.promote(v, id, true)?;
            }
            id
        } else {
            if disposition == 4 {
                return Err(MISSING);
            }
            let (parent, path) = t.parent(v, &path)?;
            let p = t.native(&path, true)?;
            if directory {
                fs::create_dir(&p).map_err(io)?;
            } else {
                File::create_new(&p).map_err(io)?;
            }
            t.add(path, parent, directory, 0, None)
        };
        (*info).directory = t.node(v, id)?.dir as u8;
        (*info).context = id as u64 + 1;
        // Dokan uses COLLISION to distinguish opening from creating in
        // FILE_OPEN_IF / FILE_OVERWRITE_IF / FILE_SUPERSEDE.
        if existing.is_some() && matches!(disposition, 0 | 3 | 5) {
            Err(EXISTS)
        } else {
            Ok(())
        }
    })
}
unsafe extern "system" fn read_file(
    name: Name,
    data: Ptr,
    len: u32,
    got: *mut u32,
    offset: i64,
    info: Info,
) -> i32 {
    if got.is_null() {
        return INVALID;
    }
    *got = 0;
    if offset < 0 || (len != 0 && data.is_null()) {
        return INVALID;
    }
    run(info, |d, o| {
        let t = o.tree.read().map_err(|_| IO_ERROR)?;
        let v = &d.volume;
        let id = t.id(v, name, info)?;
        let n = t.node(v, id)?;
        if n.dir {
            return Err(IS_DIR);
        }
        let off = offset as u64;
        let count = n.size.saturating_sub(off).min(len as u64) as usize;
        if count == 0 {
            return Ok(());
        }
        ptr::write_bytes(data.cast::<u8>(), 0, count);
        let buf = std::slice::from_raw_parts_mut(data.cast::<u8>(), count);
        if t.extra.contains_key(&id) {
            let mut f = File::options()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(t.native(&n.path, false)?)
                .map_err(io)?;
            f.seek(SeekFrom::Start(off)).map_err(io)?;
            f.read_exact(buf).map_err(io)?;
        } else {
            // The archive is immutable. No lock is needed during decompression.
            drop(t);
            if v.read(id, off, buf).map_err(|_| IO_ERROR)? != count {
                return Err(IO_ERROR);
            }
        }
        *got = count as u32;
        Ok(())
    })
}
unsafe extern "system" fn write_file(
    name: Name,
    data: *const c_void,
    len: u32,
    written: *mut u32,
    offset: i64,
    info: Info,
) -> i32 {
    if written.is_null() {
        return INVALID;
    }
    *written = 0;
    if len != 0 && data.is_null() {
        return INVALID;
    }
    run(info, |d, o| {
        let v = &d.volume;
        let mut t = o.tree.write().map_err(|_| IO_ERROR)?;
        let id = t.id(v, name, info)?;
        let size = t.node(v, id)?.size;
        let off = if (*info).append != 0 {
            size
        } else {
            u64::try_from(offset).map_err(|_| INVALID)?
        };
        let count = if (*info).paging != 0 {
            (len as u64).min(size.saturating_sub(off))
        } else {
            len as u64
        };
        if count == 0 {
            return Ok(());
        }
        let end = off
            .checked_add(count)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or(INVALID)?;
        let path = t.promote(v, id, false)?;
        let mut f = writable(&path)?;
        f.seek(SeekFrom::Start(off)).map_err(io)?;
        f.write_all(std::slice::from_raw_parts(
            data.cast::<u8>(),
            count as usize,
        ))
        .map_err(io)?;
        t.extra.get_mut(&id).unwrap().size = size.max(end);
        *written = count as u32;
        o.writes.fetch_add(1, Ordering::Relaxed);
        o.bytes.fetch_add(count, Ordering::Relaxed);
        Ok(())
    })
}
unsafe extern "system" fn flush_file(name: Name, info: Info) -> i32 {
    run(info, |d, o| {
        let t = o.tree.read().map_err(|_| IO_ERROR)?;
        let id = t.id(&d.volume, name, info)?;
        if let Some(n) = t.extra.get(&id).filter(|n| !n.dir) {
            writable(&t.native(&n.path, false)?)?
                .sync_all()
                .map_err(io)?;
        }
        Ok(())
    })
}
unsafe fn resize(name: Name, len: i64, info: Info, allocate: bool) -> i32 {
    run(info, |d, o| {
        let len = u64::try_from(len).map_err(|_| INVALID)?;
        let mut t = o.tree.write().map_err(|_| IO_ERROR)?;
        let id = t.id(&d.volume, name, info)?;
        let n = t.node(&d.volume, id)?;
        if n.dir {
            return Err(IS_DIR);
        }
        if n.size == len || (allocate && len > n.size) {
            return Ok(());
        }
        writable(&t.promote(&d.volume, id, len == 0)?)?
            .set_len(len)
            .map_err(io)?;
        t.extra.get_mut(&id).unwrap().size = len;
        Ok(())
    })
}
unsafe extern "system" fn eof(n: Name, l: i64, i: Info) -> i32 {
    resize(n, l, i, false)
}
unsafe extern "system" fn allocation(n: Name, l: i64, i: Info) -> i32 {
    resize(n, l, i, true)
}
unsafe extern "system" fn describe(
    name: Name,
    out: *mut BY_HANDLE_FILE_INFORMATION,
    info: Info,
) -> i32 {
    if out.is_null() {
        return INVALID;
    }
    run(info, |d, o| {
        let t = o.tree.read().map_err(|_| IO_ERROR)?;
        let id = t.id(&d.volume, name, info)?;
        out.write(t.descriptor(d, id)?);
        Ok(())
    })
}
unsafe extern "system" fn enumerate(name: Name, fill: Option<Fill>, info: Info) -> i32 {
    run(info, |d, o| {
        let fill = fill.ok_or(INVALID)?;
        let t = o.tree.read().map_err(|_| IO_ERROR)?;
        let v = &d.volume;
        let id = t.id(v, name, info)?;
        let dir = t.node(v, id)?;
        if !dir.dir {
            return Err(NOT_DIR);
        }
        let emit = |id, leaf: &str| -> Response<bool> {
            let m = t.descriptor(d, id)?;
            let mut item = WIN32_FIND_DATAW {
                dwFileAttributes: m.dwFileAttributes,
                ftCreationTime: m.ftCreationTime,
                ftLastAccessTime: m.ftLastAccessTime,
                ftLastWriteTime: m.ftLastWriteTime,
                nFileSizeLow: m.nFileSizeLow,
                nFileSizeHigh: m.nFileSizeHigh,
                ..Default::default()
            };
            for (dst, c) in item.cFileName.iter_mut().zip(leaf.encode_utf16()) {
                *dst = c;
            }
            Ok(fill(&mut item, info) == 0)
        };
        if id != 0 && (!emit(id, ".")? || !emit(dir.parent, "..")?) {
            return Ok(());
        }
        for child in t.children(v, id) {
            let n = t.node(v, child)?;
            if !emit(child, n.path.rsplit('\\').next().unwrap())? {
                break;
            }
        }
        Ok(())
    })
}
unsafe extern "system" fn check_delete(name: Name, info: Info) -> i32 {
    run(info, |d, o| {
        if (*info).delete_pending == 0 {
            return Ok(());
        }
        let t = o.tree.read().map_err(|_| IO_ERROR)?;
        t.can_delete(&d.volume, t.id(&d.volume, name, info)?)
    })
}
unsafe extern "system" fn clean_handle(name: Name, info: Info) {
    run(info, |d, o| {
        if (*info).delete_pending == 0 {
            return Ok(());
        }
        let mut t = o.tree.write().map_err(|_| IO_ERROR)?;
        let id = match t.id(&d.volume, name, info) {
            Ok(id) => id,
            Err(MISSING) => return Ok(()),
            Err(e) => return Err(e),
        };
        // Do not delete the replacement if this handle was superseded.
        t.remove(&d.volume, id).map_err(|_| IO_ERROR)
    });
}
unsafe extern "system" fn rename(name: Name, new: Name, replace: i32, info: Info) -> i32 {
    run(info, |d, o| {
        let v = &d.volume;
        let mut t = o.tree.write().map_err(|_| IO_ERROR)?;
        let id = t.id(v, name, info)?;
        let (parent, path) = t.parent(v, &relative(new)?)?;
        let n = t.node(v, id)?;
        if n.dir {
            return Err(DENIED);
        }
        let size = n.size;
        let dest = t.find(v, &path);
        if let Some(other) = dest {
            if other == id && n.path == path {
                return Ok(());
            }
            if other != id && replace == 0 {
                return Err(EXISTS);
            }
            if t.node(v, other)?.dir {
                return Err(IS_DIR);
            }
        }
        let src = t.promote(v, id, false)?;
        let dst = t.native(&path, true)?;
        fs::rename(src, dst).map_err(io)?;
        if let Some(other) = dest.filter(|i| *i != id) {
            t.forget(v, other);
        }
        t.forget(v, id);
        t.add(path, parent, false, size, Some(id));
        Ok(())
    })
}
unsafe extern "system" fn space_rw(
    avail: *mut u64,
    total: *mut u64,
    free: *mut u64,
    info: Info,
) -> i32 {
    run(info, |_, o| {
        let t = o.tree.read().map_err(|_| IO_ERROR)?;
        let path: Vec<_> = t.root.as_os_str().encode_wide().chain([0]).collect();
        if GetDiskFreeSpaceExW(path.as_ptr(), avail, total, free) == 0 {
            return Err(IO_ERROR);
        }
        Ok(())
    })
}
pub(super) fn callbacks() -> Operations {
    let mut ops = operations();
    ops[0] = create as *const ();
    ops[1] = clean_handle as *const ();
    ops[3] = read_file as *const ();
    ops[4] = write_file as *const ();
    ops[5] = flush_file as *const ();
    ops[6] = describe as *const ();
    ops[7] = enumerate as *const ();
    ops[11] = check_delete as *const ();
    ops[12] = check_delete as *const ();
    ops[13] = rename as *const ();
    ops[14] = eof as *const ();
    ops[15] = allocation as *const ();
    ops[18] = space_rw as *const ();
    ops
}

/// A single, externally signalled mount. Stop the dispatcher before committing
/// any files. On failure retain the working directory and pending.txt.
pub(crate) fn game(archive: &Path, signal: &Path, original: Option<&Path>) -> Result<()> {
    let signal = std::path::absolute(signal)?;
    ensure!(
        matches!(signal.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound),
        "Control file already exists"
    );
    let api = Api::load().context("Установите драйвер Dokan в настройках GameCompress")?;
    let reader = reader::Reader::open(archive)?;
    if let Some(dir) = original {
        vfs::matches_install(&reader, dir)?;
    }
    let mut disk = Box::new(Disk::from_reader(archive, reader)?);
    if let Some(root) = original {
        disk.original_times = disk
            .volume
            .nodes
            .iter()
            .map(|n| -> Result<_> {
                let stamp = root.join(&n.path).symlink_metadata()?.last_write_time();
                Ok(FILETIME {
                    dwLowDateTime: stamp as u32,
                    dwHighDateTime: (stamp >> 32) as u32,
                })
            })
            .collect::<Result<Vec<_>>>()?;
    }
    let mut session = changes::Session::open(archive, disk.volume.key.clone())?;
    let scratch = Scratch::new()?;
    let history = scratch
        .path
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("History");

    let dir = archive.with_extension("gva.changes");
    let work = tempfile::Builder::new()
        .prefix("active-")
        .tempdir_in(&dir)?;
    session.start(work.path())?;
    let work = work.keep();
    let tree = Tree::new(work.clone(), &disk.volume, &session)?;
    let preheat = Instant::now();
    if disk
        .volume
        .begin_dokan(&history, |id| tree.hidden.contains(&id))
        .is_err()
    {
        println!("warmup_skipped=1");
    }
    println!("warmup_us={}", preheat.elapsed().as_micros());
    let heat_path = env::var_os("GAMEVAULT_RECORD_HEAT")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    if heat_path.is_some() {
        disk.volume.enable_session_heat();
    }
    disk.overlay = Some(Overlay {
        tree: RwLock::new(tree),
        errors: AtomicU64::new(0),
        writes: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
    });
    let started = Instant::now();
    let mut m = match Mount::start(api, disk, &scratch) {
        Ok(m) => m,
        Err(e) => {
            // The mount was never published. Keep an unexpected file for inspection.
            if discard_verified(&work, &session).is_ok() {
                session.complete()?;
            }
            return Err(e);
        }
    };
    println!("transport=dokan mount_ms={}", started.elapsed().as_millis());
    let mut ready = tempfile::NamedTempFile::new_in(signal.parent().context("Signal parent")?)?;
    ready.write_all(
        scratch
            .path
            .to_str()
            .context("Invalid mount name")?
            .as_bytes(),
    )?;
    ready.as_file().sync_all()?;
    drop(ready.persist_noclobber(&signal)?);
    let mut last = (0, 0, 0, 0);
    let mut tick = Instant::now();
    while signal.is_file() {
        ensure!(
            unsafe { (m.api.wait)(m.handle, 400) } == WAIT_TIMEOUT,
            "Dokan stopped early. Check {}",
            work.display()
        );
        if tick.elapsed().as_secs() >= 3 {
            tick = Instant::now();
            let state = m.disk.volume.ranges();
            if state != last {
                let _ = fs::write(signal.with_extension("stats"), m.disk.volume.stats());
                last = state;
            }
        }
    }
    m.stop();
    let v = &m.disk.volume;
    let overlay = m.disk.overlay.as_ref().unwrap();
    let errors = v.ranges().3 + overlay.errors.load(Ordering::Relaxed);
    println!(
        "{} writes={} written={} archive_bytes={}",
        v.stats(),
        overlay.writes.load(Ordering::Relaxed),
        overlay.bytes.load(Ordering::Relaxed),
        v.ranges().2
    );
    ensure!(
        errors == 0,
        "Ошибки при работе с GVA. Файлы оставлены в {}",
        work.display()
    );
    let _ = v.save(&history);
    // Session::commit subtracts all files it finds on disk. Include only
    // shadowed base paths, so pristine game assets never look deleted.
    let tree = overlay
        .tree
        .read()
        .map_err(|_| anyhow::anyhow!("Damaged save index"))?;
    let entries = tree
        .hidden
        .iter()
        .filter_map(|&id| v.nodes.get(id))
        .filter(|n| !n.dir)
        .map(|n| (n.path.clone(), n.size))
        .collect::<Vec<_>>();
    let mut staged = vec![];
    gather(&work, Path::new(""), &mut staged)?;
    ensure!(
        staged.len() == tree.extra.values().filter(|n| !n.dir).count(),
        "Untracked session files"
    );
    for path in staged {
        let id = tree
            .find(v, path.to_str().context("Invalid save name")?)
            .context("Unknown save")?;
        let n = tree.extra.get(&id).context("Untracked save")?;
        ensure!(
            !n.dir && n.size == work.join(&path).metadata()?.len(),
            "Check retained save"
        );
    }
    drop(tree);
    let changes = session
        .commit(&work, &entries, |_, _| Ok(false), || true)
        .with_context(|| format!("Проверьте изменения в {}", work.display()))?;
    discard_verified(&work, &session)?;
    session.complete()?;
    let heat = heat_path.and_then(|path| v.take_session_heat().map(|heat| (path, heat)));
    drop(m);
    let root = scratch.path.clone();
    drop(scratch);
    ensure!(
        matches!(root.symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound),
        "Проверьте отключение Dokan"
    );
    // Telemetry is optional. A full disk or existing file must not turn a
    // successful save and unmount into a failed game session.
    if let Some((path, heat)) = heat {
        println!(
            "heat_saved={} heat_limited={}",
            u8::from(heat.publish(&path).is_ok()),
            u8::from(heat.limited),
        );
    }
    println!("errors=0 cleaned=1 changes={changes}");
    Ok(())
}
fn discard_verified(root: &Path, session: &changes::Session) -> Result<()> {
    fn clean_dir(root: &Path, dir: &Path, s: &changes::Session) -> Result<()> {
        plain(dir)?;
        for e in fs::read_dir(dir)? {
            let path = e?.path();
            let metadata = path.symlink_metadata()?;
            ensure!(
                metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                "Unexpected link in working files"
            );
            if metadata.is_dir() {
                clean_dir(root, &path, s)?;
            } else {
                let name = path
                    .strip_prefix(root)?
                    .to_str()
                    .context("Invalid file path")?;
                ensure!(
                    s.verified(&path, name),
                    "Проверьте несохранённый файл {}",
                    path.display()
                );
                fs::remove_file(&path)?;
            }
        }
        fs::remove_dir(dir)?;
        Ok(())
    }
    clean_dir(root, root, session)
}
