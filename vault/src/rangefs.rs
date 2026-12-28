//! Windows transport only. WinFsp 2.x native x64 ABI, dynamically loaded.
//! One immutable GVA per isolated provider process. All FFI pointers
//! are valid only for the lifetime of a single dispatch except the interface.
#![allow(unsafe_op_in_unsafe_fn)]
use super::*;
use std::{
    collections::BTreeMap,
    ffi::c_void,
    os::windows::ffi::OsStrExt,
    ptr::{self, null_mut},
    sync::{Mutex, OnceLock},
    time::Duration,
};
use stream::Volume;
use windows_sys::Win32::{Security::GetFileSecurityW, System::LibraryLoader::*};
type Ptr = *mut c_void;
const NOT_FOUND: i32 = 0xc0000034u32 as i32;
const IO_ERROR: i32 = 0xc0000185u32 as i32;
const EOF: i32 = 0xc0000011u32 as i32;
const OVERFLOW: i32 = 0x80000005u32 as i32;
const WRITE_PROTECTED: i32 = 0xc00000a2u32 as i32;
const DIR: u32 = 16;
const READONLY: u32 = 1;
#[repr(C)]
struct Params {
    version: u16,
    sector: u16,
    sectors: u16,
    component: u16,
    created: u64,
    serial: u32,
    transact: u32,
    irp: u32,
    capacity: u32,
    timeout: u32,
    flags: u32,
    prefix: [u16; 192],
    name: [u16; 16],
    extension: [u8; 48],
}
#[repr(C)]
struct Space {
    total: u64,
    free: u64,
    len: u16,
    label: [u16; 32],
}
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Info {
    attributes: u32,
    tag: u32,
    allocation: u64,
    size: u64,
    created: u64,
    access: u64,
    written: u64,
    change: u64,
    index: u64,
    links: u32,
    ea: u32,
}
#[repr(C)]
struct Dirent {
    size: u16,
    pad: [u8; 6],
    info: Info,
    extra: [u8; 24],
    name: [u16; 256],
}
const _: () = assert!(
    size_of::<Params>() == 504
        && size_of::<Info>() == 72
        && size_of::<Space>() == 88
        && std::mem::offset_of!(Dirent, name) == 104
);
type Add = unsafe extern "C" fn(*const Dirent, Ptr, u32, *mut u32) -> u8;
type Dispose = unsafe extern "C" fn(Ptr);
struct Api {
    create: unsafe extern "C" fn(*const u16, *const Params, *const usize, *mut Ptr) -> i32,
    mount: unsafe extern "C" fn(Ptr, *const u16) -> i32,
    start: unsafe extern "C" fn(Ptr, u32) -> i32,
    stop: Dispose,
    unmount: Dispose,
    delete: Dispose,
    add: Add,
}
fn wide(p: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    p.as_ref().encode_wide().chain([0]).collect()
}
impl Api {
    unsafe fn load() -> Result<Self> {
        use windows_sys::Win32::System::Registry::*;
        let mut buf = [0u16; 1024];
        let mut len = size_of_val(&buf) as u32;
        let rc = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(r"SOFTWARE\WOW6432Node\WinFsp").as_ptr(),
            wide("InstallDir").as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        );
        ensure!(
            rc == 0,
            "Для экспериментального чтения GVA по диапазонам требуется установленный WinFsp 2.2"
        );
        let base = PathBuf::from(String::from_utf16(
            &buf[..buf.iter().position(|v| *v == 0).context("InstallDir")?],
        )?);
        ensure!(base.is_absolute(), "WinFsp installation error");
        let dll = wide(base.join(r"bin\winfsp-x64.dll"));
        // The DLL stays loaded for the provider lifetime. No search in the game folder.
        let h = LoadLibraryExW(
            dll.as_ptr(),
            null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        );
        ensure!(
            !h.is_null(),
            "WinFsp DLL unavailable: {}",
            std::io::Error::last_os_error()
        );
        macro_rules! sym {
            ($s:literal) => {{
                let f =
                    GetProcAddress(h, concat!("FspFileSystem", $s, "\0").as_ptr()).context($s)?;
                std::mem::transmute(f)
            }};
        }
        Ok(Self {
            create: sym!("Create"),
            mount: sym!("SetMountPoint"),
            start: sym!("StartDispatcher"),
            stop: sym!("StopDispatcher"),
            unmount: sym!("RemoveMountPoint"),
            delete: sym!("Delete"),
            add: sym!("AddDirInfo"),
        })
    }
}
// A small set of provider operations and NTSTATUS values is all we retain.
// No file identifiers, paths, request buffers or per-request logs.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Operation {
    Open,
    Read,
    Create,
    Write,
    Overwrite,
    SetSize,
    SetBasic,
    Flush,
}

#[derive(Clone, Default, PartialEq)]
struct Failures(BTreeMap<(Operation, u32), u64>);

impl Failures {
    fn record(&mut self, op: Operation, status: i32) -> i32 {
        if status < 0 && status != EOF && status != OVERFLOW {
            let count = self.0.entry((op, status as u32)).or_default();
            *count = count.saturating_add(1);
        }
        status
    }
}

impl std::fmt::Display for Failures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (mut opens, mut reads, mut writes, mut creates) = (0u64, 0u64, 0u64, 0u64);
        for (&(op, _), &count) in &self.0 {
            match op {
                Operation::Open => opens += count,
                Operation::Read => reads += count,
                Operation::Create => creates += count,
                _ => writes += count,
            }
        }
        write!(
            f,
            "open_failures={opens} read_failures={reads} write_failures={writes} create_denied={creates} ntstatus="
        )?;
        if self.0.is_empty() {
            return f.write_str("none");
        }
        for (i, ((op, status), count)) in self.0.iter().enumerate() {
            if i != 0 {
                f.write_str(",")?;
            }
            write!(f, "{op:?}:0x{status:08X}:{count}")?;
        }
        Ok(())
    }
}

struct Transport {
    v: Volume,
    acl: Vec<u8>,
    api: Api,
    stamps: Vec<u64>,
    changes: PathBuf,
    edited: Mutex<HashMap<usize, File>>,
    failures: Mutex<Failures>,
    free: u64,
}
static CTX: OnceLock<Transport> = OnceLock::new();
fn ctx() -> &'static Transport {
    CTX.get().unwrap()
}
fn failures() -> std::sync::MutexGuard<'static, Failures> {
    ctx().failures.lock().unwrap_or_else(|e| e.into_inner())
}
// Successful operations and normal EOF never acquire the diagnostics lock.
fn failed(op: Operation, status: i32) -> i32 {
    failures().record(op, status)
}
fn info(id: usize) -> Info {
    let c = ctx();
    let n = &c.v.nodes[id];
    let t = c.stamps[id];
    let size = if writable(id) {
        c.edited
            .lock()
            .ok()
            .and_then(|v| v.get(&id)?.metadata().ok())
            .map_or(n.size, |m| m.len())
    } else {
        n.size
    };
    Info {
        attributes: if n.dir {
            DIR
        } else if writable(id) {
            128
        } else {
            READONLY
        },
        allocation: size.div_ceil(4096) * 4096,
        size,
        created: t,
        access: t,
        written: t,
        change: t,
        index: id as u64 + 1,
        ..Default::default()
    }
}
unsafe fn string(p: *const u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut n = 0;
    while n < 32768 && *p.add(n) != 0 {
        n += 1
    }
    if n >= 32768 {
        return None;
    }
    String::from_utf16(std::slice::from_raw_parts(p, n)).ok()
}
unsafe fn index(p: *const u16) -> Option<usize> {
    ctx().v.lookup(&string(p)?)
}
fn handle(p: Ptr) -> Option<usize> {
    (p as usize)
        .checked_sub(1)
        .filter(|i| *i < ctx().v.nodes.len())
}
unsafe extern "C" fn space(_: Ptr, out: *mut Space) -> i32 {
    let mut v = Space {
        total: ctx().v.total.div_ceil(4096) * 4096 + ctx().free,
        free: ctx().free,
        len: 18,
        label: [0; 32],
    };
    for (d, x) in v.label.iter_mut().zip("GameVault".encode_utf16()) {
        *d = x
    }
    out.write(v);
    0
}
unsafe fn security(dst: Ptr, size: *mut usize) -> i32 {
    if size.is_null() {
        return 0;
    }
    let bytes = &ctx().acl;
    let cap = *size;
    *size = bytes.len();
    if cap < bytes.len() {
        return OVERFLOW;
    }
    if !dst.is_null() {
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast(), bytes.len());
    }
    0
}
unsafe extern "C" fn sec_name(
    _: Ptr,
    name: *const u16,
    attrs: *mut u32,
    dst: Ptr,
    size: *mut usize,
) -> i32 {
    let Some(id) = index(name) else {
        return NOT_FOUND;
    };
    if !attrs.is_null() {
        *attrs = info(id).attributes
    }
    security(dst, size)
}
unsafe extern "C" fn sec(_: Ptr, _: Ptr, dst: Ptr, size: *mut usize) -> i32 {
    security(dst, size)
}
unsafe extern "C" fn open(
    _: Ptr,
    name: *const u16,
    options: u32,
    _: u32,
    context: *mut Ptr,
    out: *mut Info,
) -> i32 {
    let Some(id) = index(name) else {
        return failed(Operation::Open, NOT_FOUND);
    };
    if options & 1 != 0 && !ctx().v.nodes[id].dir {
        return failed(Operation::Open, 0xc0000103u32 as i32);
    }
    if options & 0x40 != 0 && ctx().v.nodes[id].dir {
        return failed(Operation::Open, 0xc00000bau32 as i32);
    }
    *context = (id + 1) as Ptr;
    out.write(info(id));
    0
}
// The trial exposes the exact archived tree. It never writes to the GVA.
unsafe extern "C" fn create(
    _: Ptr,
    _: *const u16,
    _: u32,
    _: u32,
    _: u32,
    _: Ptr,
    _: u64,
    _: *mut Ptr,
    _: *mut Info,
) -> i32 {
    failed(Operation::Create, WRITE_PROTECTED)
}
unsafe extern "C" fn close(_: Ptr, _: Ptr) {}
unsafe extern "C" fn metadata(_: Ptr, h: Ptr, out: *mut Info) -> i32 {
    let Some(id) = handle(h) else {
        return NOT_FOUND;
    };
    out.write(info(id));
    0
}
unsafe extern "C" fn read(_: Ptr, h: Ptr, data: Ptr, off: u64, len: u32, bytes: *mut u32) -> i32 {
    *bytes = 0;
    let Some(id) = handle(h) else {
        return failed(Operation::Read, NOT_FOUND);
    };
    if len == 0 {
        return 0;
    }
    if data.is_null() {
        return failed(Operation::Read, IO_ERROR);
    }
    let n = &ctx().v.nodes[id];
    if writable(id) {
        let Ok(mut edits) = ctx().edited.lock() else {
            return failed(Operation::Read, IO_ERROR);
        };
        if let Some(f) = edits.get_mut(&id) {
            let Ok(size) = f.metadata().map(|m| m.len()) else {
                return failed(Operation::Read, IO_ERROR);
            };
            if off >= size {
                return EOF;
            }
            let count = (len as u64).min(size - off) as usize;
            let dest = std::slice::from_raw_parts_mut(data.cast::<u8>(), count);
            if f.seek(SeekFrom::Start(off))
                .and_then(|_| f.read_exact(dest))
                .is_err()
            {
                return failed(Operation::Read, IO_ERROR);
            }
            *bytes = count as u32;
            return 0;
        }
    }
    if off >= n.size {
        return EOF;
    }
    let count = (len as u64).min(n.size - off) as usize;
    let buf = std::slice::from_raw_parts_mut(data.cast::<u8>(), count);
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx().v.read(id, off, buf))) {
        Ok(Ok(got)) => {
            *bytes = got as u32;
            0
        }
        _ => failed(Operation::Read, IO_ERROR),
    }
}
unsafe extern "C" fn directory(
    _: Ptr,
    h: Ptr,
    _: *const u16,
    marker: *const u16,
    data: Ptr,
    len: u32,
    bytes: *mut u32,
) -> i32 {
    *bytes = 0;
    let Some(id) = handle(h) else {
        return NOT_FOUND;
    };
    let c = ctx();
    let n = &c.v.nodes[id];
    let mut skipping = string(marker).filter(|s| !s.is_empty());
    let mut e: Dirent = std::mem::zeroed();
    let mut push = |i: usize, name: &[u16]| {
        if let Some(ref key) = skipping {
            if String::from_utf16_lossy(name) == *key {
                skipping = None
            }
            return true;
        }
        e.size = (104 + name.len() * 2) as u16;
        e.info = info(i);
        e.name[..name.len()].copy_from_slice(name);
        (c.api.add)(&e, data, len, bytes) != 0
    };
    if id != 0 && (!push(id, &[46]) || !push(n.parent, &[46, 46])) {
        return 0;
    }
    for &i in &n.children {
        let name: Vec<u16> = c.v.nodes[i]
            .path
            .rsplit('\\')
            .next()
            .unwrap_or("")
            .encode_utf16()
            .collect();
        if !push(i, &name) {
            return 0;
        }
    }
    (c.api.add)(ptr::null(), data, len, bytes);
    0
}
fn checked(status: i32, op: &str) -> Result<()> {
    ensure!(status >= 0, "WinFsp {op}: 0x{:08X}", status as u32);
    Ok(())
}
struct Mount {
    fs: Ptr,
    path: PathBuf,
    table: Box<[usize; 64]>,
    mounted: bool,
    started: bool,
}
impl Mount {
    fn new(archive: &Path, original: Option<&Path>, history: Option<&Path>) -> Result<Self> {
        use std::os::windows::fs::MetadataExt;
        // Check the optional transport before scanning a potentially very large installation.
        let api = unsafe { Api::load()? };
        let reader = reader::Reader::open(archive)?;
        if let Some(root) = original {
            vfs::matches_install(&reader, root)?;
        }
        let v = Volume::open(reader)?;
        if let Some(h) = history {
            if let Err(err) = v.warm(h) {
                eprintln!("History ignored: {err}")
            }
        }
        let base = PathBuf::from(env::var_os("LOCALAPPDATA").context("LocalAppData")?)
            .join(r"GameVault\Mounts");
        fs::create_dir_all(&base)?;
        ensure!(
            base.symlink_metadata()?.file_attributes() & 0x400 == 0,
            "Mount parent is a link"
        );
        let scratch = tempfile::Builder::new().prefix("gva-").tempdir_in(&base)?;
        let path = scratch.path().to_owned();
        let mut acl = vec![0u8; 65536];
        let mut len = 0;
        ensure!(
            unsafe {
                GetFileSecurityW(
                    wide(&path).as_ptr(),
                    7,
                    acl.as_mut_ptr().cast(),
                    acl.len() as u32,
                    &mut len,
                )
            } != 0,
            "Mount ACL unavailable"
        );
        acl.truncate(len as usize);
        scratch.close()?;
        let stamp = archive.metadata()?.last_write_time();
        let stamps = v
            .nodes
            .iter()
            .map(|n| {
                original
                    .and_then(|root| root.join(&n.path).metadata().ok())
                    .map_or(stamp, |m| m.last_write_time())
            })
            .collect();
        let changes = base
            .parent()
            .unwrap()
            .join("Changes")
            .join(path.file_name().unwrap());
        let mut available = 0u64;
        unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
                wide(&base).as_ptr(),
                &mut available,
                null_mut(),
                null_mut(),
            );
        }
        let free = (available.min(128 << 20) / 4096) * 4096;
        ensure!(
            CTX.set(Transport {
                v,
                acl,
                api,
                stamps,
                changes,
                edited: Mutex::new(HashMap::new()),
                failures: Mutex::default(),
                free
            })
            .is_ok(),
            "One volume per provider"
        );
        let mut m = Self {
            fs: null_mut(),
            path,
            table: Box::new([0; 64]),
            mounted: false,
            started: false,
        };
        for (i, p) in [
            (0, space as *const ()),
            (2, sec_name as *const ()),
            (3, create as *const ()),
            (4, open as *const ()),
            (5, overwrite as *const ()),
            (7, close as *const ()),
            (8, read as *const ()),
            (9, write as *const ()),
            (10, flush as *const ()),
            (11, metadata as *const ()),
            (12, set_basic as *const ()),
            (13, set_size as *const ()),
            (16, sec as *const ()),
            (18, directory as *const ()),
        ] {
            m.table[i] = p as usize
        }
        let mut p: Params = unsafe { std::mem::zeroed() };
        p.version = size_of::<Params>() as u16;
        p.sector = 512;
        p.sectors = 8;
        p.component = 510;
        p.created = stamp;
        p.serial = stamp as u32;
        p.timeout = 60000;
        // CasePreservedNames, UnicodeOnDisk, PersistentAcls, PostCleanupWhenModifiedOnly.
        p.flags = 2 | 4 | 8 | (1 << 10);
        for (d, v) in p.name.iter_mut().zip("GameVault".encode_utf16()) {
            *d = v
        }
        let api = &ctx().api;
        unsafe {
            checked(
                (api.create)(
                    wide("WinFsp.Disk").as_ptr(),
                    &p,
                    m.table.as_ptr(),
                    &mut m.fs,
                ),
                "create",
            )?;
            checked((api.mount)(m.fs, wide(&m.path).as_ptr()), "mount")?;
            m.mounted = true;
            checked((api.start)(m.fs, 2), "start")?;
            m.started = true;
        }
        Ok(m)
    }
}
impl Drop for Mount {
    fn drop(&mut self) {
        if self.fs.is_null() {
            return;
        }
        let a = &ctx().api;
        unsafe {
            if self.started {
                (a.stop)(self.fs)
            }
            if self.mounted {
                (a.unmount)(self.fs)
            }
            (a.delete)(self.fs);
        }
    }
}
pub fn probe(archive: &Path, source: &Path) -> Result<()> {
    let m = Mount::new(archive, Some(source), None)?;
    let v = &ctx().v;
    let id = v.largest();
    let node = &v.nodes[id];
    println!("Mounted: {}", m.path.display());
    let start = Instant::now();
    let mut projected = File::open(m.path.join(&node.path)).context("Opening largest asset")?;
    println!(
        "open_us={} archive_bytes={}",
        start.elapsed().as_micros(),
        v.ranges().2
    );
    let mut f = File::open(source.join(&node.path))?;
    for (off, len) in [
        (0, 24),
        (node.size / 2, 4096),
        (node.size.saturating_sub(40), 40),
    ] {
        let n = (node.size - off).min(len) as usize;
        let mut a = vec![0; n];
        let mut b = vec![0; n];
        f.seek(SeekFrom::Start(off))?;
        projected.seek(SeekFrom::Start(off))?;
        f.read_exact(&mut a)?;
        projected.read_exact(&mut b)?;
        ensure!(a == b, "Range mismatch");
        println!("point offset={off} len={len} stats={:?}", v.ranges());
    }
    std::thread::sleep(Duration::from_secs(3));
    println!(
        "range_test size={} archive_bytes={} {}",
        node.size,
        v.ranges().2,
        v.stats()
    );
    ensure!(
        node.size < 8 << 20 || v.ranges().1 < node.size / 2,
        "System requested full asset"
    );
    drop(projected);
    fn compare(base: &Path, origin: &Path, rel: &Path) -> Result<usize> {
        let mut count = 0;
        for e in fs::read_dir(base.join(rel))? {
            let e = e?;
            let path = rel.join(e.file_name());
            if e.file_type()?.is_dir() {
                count += compare(base, origin, &path)?
            } else {
                let mut a = File::open(e.path())?;
                let mut b = File::open(origin.join(&path))?;
                ensure!(a.metadata()?.len() == b.metadata()?.len(), "size mismatch");
                let mut ab = vec![0u8; 262144];
                let mut bb = vec![0u8; 262144];
                loop {
                    let n = a.read(&mut ab)?;
                    if n == 0 {
                        break;
                    }
                    b.read_exact(&mut bb[..n])?;
                    ensure!(ab[..n] == bb[..n], "bad bytes")
                }
                count += 1
            }
        }
        Ok(count)
    }
    let count = compare(&m.path, source, Path::new(""))?;
    ensure!(
        count == v.nodes.iter().filter(|n| !n.dir).count(),
        "Files missing: {count}"
    );
    println!(
        "verified_files={count} {} {}",
        v.stats(),
        failures().clone()
    );
    Ok(())
}
pub fn serve(archive: &Path, signal: &Path, original: &Path) -> Result<()> {
    ensure!(!signal.try_exists()?, "Signal already exists");
    ensure!(
        original
            .file_name()
            .is_some_and(|s| s.eq_ignore_ascii_case("cache")),
        "Expected cache"
    );
    let m = Mount::new(archive, Some(original), None)?;
    let root = m.path.clone();
    let mut f = File::create_new(signal)?;
    f.write_all(m.path.to_string_lossy().as_bytes())?;
    f.sync_all()?;
    drop(f);
    println!("ready {}", ctx().v.stats());
    // Keep archive errors separate: a failed archive read can also surface
    // as a WinFsp read failure. These counters must not be added together.
    let mut last = None;
    while signal.is_file() {
        let now = (ctx().v.ranges(), failures().clone());
        if last.as_ref() != Some(&now) {
            let ((reads, transferred, archive_bytes, errors), ref diagnostics) = now;
            if fs::write(
                signal.with_extension("stats"),
                format!(
                    "reads={reads} transferred={transferred} archive_bytes={archive_bytes} errors={errors} {diagnostics}"
                ),
            ).is_ok() {
                last = Some(now);
            }
        }
        std::thread::sleep(Duration::from_millis(600))
    }
    drop(m);
    let v = &ctx().v;
    println!("{}", v.stats());
    let stats = v.ranges();
    let diagnostics = failures().clone();
    let mut edits = ctx().edited.lock().unwrap();
    for f in edits.values() {
        f.sync_all()?;
    }
    if !edits.is_empty() {
        println!("changes={} count={}", ctx().changes.display(), edits.len());
    }
    edits.clear();
    println!(
        "errors={} cleaned={} archive_bytes={} transferred={} {diagnostics}",
        stats.3,
        u8::from(!root.exists()),
        stats.2,
        stats.1
    );
    Ok(())
}

// Keep mutable settings local to this session. Resource payloads are immutable;
// no archive expansion, write-through or changes to the user's real cache.
const DENIED: i32 = 0xc0000022u32 as i32;
const MAX_SIDE: u64 = 8 << 20;
fn writable(id: usize) -> bool {
    let n = &ctx().v.nodes[id];
    if n.dir || n.size > MAX_SIDE {
        return false;
    }
    let leaf = n
        .path
        .rsplit('\\')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    leaf == ".info"
        || leaf == ".local_storage"
        || leaf == "permissions"
        || leaf.ends_with(".metadata")
        || leaf.ends_with(".dat")
}
fn edit(id: usize, truncate: bool, action: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    use std::collections::hash_map::Entry;
    let c = ctx();
    let n = &c.v.nodes[id];
    let mut edits = c.edited.lock().map_err(|_| anyhow::anyhow!("write lock"))?;
    let file = match edits.entry(id) {
        Entry::Occupied(f) => f.into_mut(),
        Entry::Vacant(slot) => {
            ensure!(writable(id) && clean(&n.path), "Invalid sidecar");
            let p = c.changes.join(&n.path);
            let dir = p.parent().context("folder")?;
            for component in dir
                .ancestors()
                .take_while(|d| d.starts_with(c.changes.parent().unwrap()))
            {
                if let Ok(m) = component.symlink_metadata() {
                    ensure!(
                        m.is_dir() && m.file_attributes() & 0x400 == 0,
                        "Invalid session folder"
                    );
                }
            }
            fs::create_dir_all(dir)?;
            let mut f = File::options()
                .create_new(true)
                .read(true)
                .write(true)
                .open(p)?;
            if !truncate {
                let mut buf = vec![0; n.size as usize];
                ensure!(c.v.read(id, 0, &mut buf)? == buf.len(), "Sidecar read");
                f.write_all(&buf)?;
            }
            slot.insert(f)
        }
    };
    if truncate {
        file.set_len(0)?;
    }
    action(file)
}
unsafe extern "C" fn overwrite(_: Ptr, h: Ptr, _: u32, _: u8, _: u64, out: *mut Info) -> i32 {
    let Some(id) = handle(h) else {
        return failed(Operation::Overwrite, NOT_FOUND);
    };
    if !writable(id) {
        return failed(Operation::Overwrite, DENIED);
    }
    if edit(id, true, |_| Ok(())).is_err() {
        return failed(Operation::Overwrite, IO_ERROR);
    }
    out.write(info(id));
    0
}
unsafe extern "C" fn set_size(_: Ptr, h: Ptr, n: u64, alloc: u8, out: *mut Info) -> i32 {
    let Some(id) = handle(h) else {
        return failed(Operation::SetSize, NOT_FOUND);
    };
    if !writable(id) || n > MAX_SIDE {
        return failed(Operation::SetSize, DENIED);
    }
    if (alloc == 0 || n < info(id).size)
        && edit(id, n == 0, |f| {
            f.set_len(n)?;
            Ok(())
        })
        .is_err()
    {
        return failed(Operation::SetSize, IO_ERROR);
    }
    out.write(info(id));
    0
}
unsafe extern "C" fn set_basic(
    _: Ptr,
    h: Ptr,
    _: u32,
    _: u64,
    _: u64,
    _: u64,
    _: u64,
    out: *mut Info,
) -> i32 {
    let Some(id) = handle(h) else {
        return failed(Operation::SetBasic, NOT_FOUND);
    };
    if !writable(id) {
        return failed(Operation::SetBasic, DENIED);
    }
    out.write(info(id));
    0
}
unsafe extern "C" fn flush(_: Ptr, h: Ptr, out: *mut Info) -> i32 {
    if h.is_null() {
        return 0;
    }
    let Some(id) = handle(h) else {
        return failed(Operation::Flush, NOT_FOUND);
    };
    if ctx()
        .edited
        .lock()
        .is_ok_and(|files| files.get(&id).is_some_and(|f| f.sync_data().is_err()))
    {
        return failed(Operation::Flush, IO_ERROR);
    }
    if !out.is_null() {
        out.write(info(id));
    }
    0
}
unsafe extern "C" fn write(
    _: Ptr,
    h: Ptr,
    data: Ptr,
    offset: u64,
    len: u32,
    append: u8,
    constrained: u8,
    bytes: *mut u32,
    out: *mut Info,
) -> i32 {
    *bytes = 0;
    let Some(id) = handle(h) else {
        return failed(Operation::Write, NOT_FOUND);
    };
    if !writable(id) {
        return failed(Operation::Write, DENIED);
    }
    if len == 0 {
        out.write(info(id));
        return 0;
    }
    if data.is_null() {
        return failed(Operation::Write, IO_ERROR);
    }
    let result = edit(id, false, |f| {
        let size = f.metadata()?.len();
        let start = if append != 0 { size } else { offset };
        let count = if constrained != 0 {
            (len as u64).min(size.saturating_sub(start))
        } else {
            len as u64
        };
        if count == 0 {
            return Ok(());
        }
        ensure!(start.saturating_add(count) <= MAX_SIDE, "Sidecar limit");
        f.seek(SeekFrom::Start(start))?;
        f.write_all(std::slice::from_raw_parts(
            data.cast::<u8>(),
            count as usize,
        ))?;
        *bytes = count as u32;
        Ok(())
    });
    if result.is_err() {
        return failed(Operation::Write, IO_ERROR);
    }
    out.write(info(id));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_summary_counts_only_failures_and_preserves_return_values() {
        let mut stats = Failures::default();
        for status in [0, EOF, OVERFLOW] {
            assert_eq!(stats.record(Operation::Read, status), status);
        }
        assert!(stats.to_string().ends_with("ntstatus=none"));
        let before = stats.clone();
        assert_eq!(
            stats.record(Operation::Create, WRITE_PROTECTED),
            WRITE_PROTECTED
        );
        assert!(stats != before);
        stats.record(Operation::Open, NOT_FOUND);
        stats.record(Operation::Read, IO_ERROR);
        stats.record(Operation::Read, IO_ERROR);
        stats.record(Operation::Write, DENIED);
        stats.record(Operation::SetSize, DENIED);
        stats.record(Operation::Flush, IO_ERROR);
        assert_eq!(
            stats.to_string(),
            "open_failures=1 read_failures=2 write_failures=3 create_denied=1 ntstatus=Open:0xC0000034:1,Read:0xC0000185:2,Create:0xC00000A2:1,Write:0xC0000022:1,SetSize:0xC0000022:1,Flush:0xC0000185:1"
        );
    }
}
