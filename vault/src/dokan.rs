//! GameVault sparse game volume and standalone read-only probe via Dokan 2.
//! ABI reference: https://github.com/dokan-dev/dokany/blob/v2.3.1.1000/dokan/dokan.h
//! One instance per worker. DokanCloseHandle waits for dispatch to finish.
#![allow(unsafe_op_in_unsafe_fn)]
mod writable;
use super::*;
use std::{
    ffi::c_void,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{self, null, null_mut},
};
use stream::Volume;
use windows_sys::Win32::{
    Foundation::{FILETIME, FreeLibrary, HMODULE, WAIT_TIMEOUT},
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, GetFileInformationByHandle, WIN32_FIND_DATAW,
    },
    System::{
        LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        SystemInformation::GetSystemDirectoryW,
    },
};
pub(super) use writable::game;

const VERSION: u16 = 231;
const WRITE_PROTECT: u32 = 1 << 3;
const CURRENT_SESSION: u32 = 1 << 7;
const INVALID: i32 = 0xc000000du32 as i32;
const MISSING: i32 = 0xc0000034u32 as i32;
const READ_ONLY: i32 = 0xc00000a2u32 as i32;
const IS_DIR: i32 = 0xc00000bau32 as i32;
const NOT_DIR: i32 = 0xc0000103u32 as i32;
const IO_ERROR: i32 = 0xc0000185u32 as i32;
const SHORT_BUFFER: i32 = 0x80000005u32 as i32;
type Ptr = *mut c_void;
type Name = *const u16;
type Info = *mut FileInfo;
type Fill = unsafe extern "system" fn(*mut WIN32_FIND_DATAW, Info) -> i32;
type Operations = [*const (); 25];

#[repr(C)]
struct Options {
    version: u16,
    single_thread: u8,
    flags: u32,
    global: u64,
    mount: Name,
    unc: Name,
    timeout: u32,
    allocation_unit: u32,
    sector: u32,
    descriptor_len: u32,
    descriptor: [u8; 16384],
}

#[derive(Default)]
#[repr(C)]
struct FileInfo {
    context: u64,
    reserved: u64,
    options: *const Options,
    processing: Ptr,
    pid: u32,
    directory: u8,
    delete_pending: u8,
    paging: u8,
    synchronous: u8,
    no_cache: u8,
    append: u8,
}

#[cfg(target_arch = "x86_64")]
const _: () = {
    use std::mem::offset_of;
    assert!(size_of::<Options>() == 16432 && offset_of!(Options, descriptor) == 48);
    assert!(offset_of!(Options, global) == 8 && offset_of!(Options, mount) == 16);
    assert!(size_of::<FileInfo>() == 48 && offset_of!(FileInfo, directory) == 36);
    assert!(offset_of!(FileInfo, options) == 16 && size_of::<Operations>() == 200);
};

struct Disk {
    overlay: Option<writable::Overlay>,
    volume: Volume,
    stamp: FILETIME,
    original_times: Vec<FILETIME>,
    serial: u32,
}

impl Disk {
    fn open(archive: &Path) -> Result<Self> {
        Self::from_reader(archive, reader::Reader::open(archive)?)
    }
    fn from_reader(archive: &Path, reader: reader::Reader) -> Result<Self> {
        let volume = Volume::open(reader)?;
        let serial = u32::from_str_radix(&volume.key[..8], 16)?;
        let time = archive.metadata()?.last_write_time();
        Ok(Self {
            overlay: None,
            original_times: vec![],
            volume,
            serial,
            stamp: FILETIME {
                dwLowDateTime: time as u32,
                dwHighDateTime: (time >> 32) as u32,
            },
        })
    }

    fn options(&self, mount: Name) -> Options {
        Options {
            version: VERSION,
            single_thread: 0,
            flags: CURRENT_SESSION
                | if self.overlay.is_none() {
                    WRITE_PROTECT
                } else {
                    0
                },
            global: ptr::from_ref(self) as u64,
            mount,
            unc: null(),
            timeout: 60000,
            allocation_unit: 4096,
            sector: 512,
            descriptor_len: 0,
            descriptor: [0; 16384],
        }
    }

    unsafe fn lookup(&self, name: Name) -> Option<usize> {
        if name.is_null() {
            return None;
        }
        let len = (0..32768).find(|&n| *name.add(n) == 0)?;
        let path = String::from_utf16(std::slice::from_raw_parts(name, len)).ok()?;
        self.volume.lookup(&path)
    }

    fn metadata(&self, id: usize) -> BY_HANDLE_FILE_INFORMATION {
        let n = &self.volume.nodes[id];
        let index = id as u64 + 1;
        BY_HANDLE_FILE_INFORMATION {
            dwFileAttributes: if n.dir {
                FILE_ATTRIBUTE_DIRECTORY
            } else {
                FILE_ATTRIBUTE_READONLY
            },
            ftCreationTime: self.stamp,
            ftLastAccessTime: self.stamp,
            ftLastWriteTime: self.stamp,
            dwVolumeSerialNumber: self.serial,
            nFileSizeHigh: (n.size >> 32) as u32,
            nFileSizeLow: n.size as u32,
            nNumberOfLinks: 1,
            nFileIndexHigh: (index >> 32) as u32,
            nFileIndexLow: index as u32,
        }
    }
}

// The worker owns Disk until after DokanCloseHandle and DokanShutdown.
// Only the opaque numeric node index survives a callback, never a borrow.
unsafe fn dispatch(info: Info, f: impl FnOnce(&Disk) -> i32) -> i32 {
    if info.is_null() || (*info).options.is_null() {
        return INVALID;
    }
    let disk = (*(*info).options).global as *const Disk;
    if disk.is_null() {
        return INVALID;
    }
    catch_unwind(AssertUnwindSafe(|| f(&*disk))).unwrap_or(IO_ERROR)
}

unsafe extern "system" fn open(
    name: Name,
    _: Ptr,
    access: u32,
    _: u32,
    _: u32,
    disposition: u32,
    options: u32,
    info: Info,
) -> i32 {
    // Generic write/all, delete, change ownership/DACL, modify data, EA or attributes.
    const MUTATING: u32 = 0x5000_0000 | 0x000d_0000 | 0x0156;
    const FILE_OPEN: u32 = 1;
    const DELETE_ON_CLOSE: u32 = 0x1000;
    if access & MUTATING != 0 || disposition != FILE_OPEN || options & DELETE_ON_CLOSE != 0 {
        return READ_ONLY;
    }
    dispatch(info, |d| {
        let Some(id) = d.lookup(name) else {
            return MISSING;
        };
        let dir = d.volume.nodes[id].dir;
        if !dir && ((*info).directory != 0 || options & 1 != 0) {
            return NOT_DIR;
        }
        if dir && options & 0x40 != 0 {
            return IS_DIR;
        }
        (*info).directory = u8::from(dir);
        (*info).context = id as u64 + 1;
        0
    })
}

// Paging reads may arrive after Cleanup. The index remains valid until CloseFile.
unsafe extern "system" fn cleanup(_: Name, _: Info) {}
unsafe extern "system" fn close(_: Name, info: Info) {
    if !info.is_null() {
        (*info).context = 0;
    }
}

unsafe extern "system" fn read(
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
    dispatch(info, |d| {
        let Some(id) = (*info)
            .context
            .checked_sub(1)
            .map(|id| id as usize)
            .or_else(|| d.lookup(name))
        else {
            return MISSING;
        };
        let Some(node) = d.volume.nodes.get(id) else {
            return MISSING;
        };
        if node.dir {
            return IS_DIR;
        }
        let off = offset as u64;
        let count = node.size.saturating_sub(off).min(len as u64) as usize;
        if count == 0 {
            // Dokan translates a successful zero-length result to EOF.
            return 0;
        }
        // Dokan can supply an uninitialized output buffer.
        ptr::write_bytes(data.cast::<u8>(), 0, count);
        let buf = std::slice::from_raw_parts_mut(data.cast::<u8>(), count);
        match d.volume.read(id, off, buf) {
            Ok(n) if n == count => {
                *got = n as u32;
                0
            }
            _ => IO_ERROR,
        }
    })
}

unsafe extern "system" fn metadata(
    name: Name,
    out: *mut BY_HANDLE_FILE_INFORMATION,
    info: Info,
) -> i32 {
    if out.is_null() {
        return INVALID;
    }
    dispatch(info, |d| {
        let Some(id) = d.lookup(name) else {
            return MISSING;
        };
        out.write(d.metadata(id));
        0
    })
}

unsafe extern "system" fn list(name: Name, fill: Option<Fill>, info: Info) -> i32 {
    let Some(fill) = fill else { return INVALID };
    dispatch(info, |d| {
        let Some(id) = d.lookup(name) else {
            return MISSING;
        };
        let dir = &d.volume.nodes[id];
        if !dir.dir {
            return NOT_DIR;
        }
        let emit = |child, leaf: &str| {
            let m = d.metadata(child);
            let mut item = WIN32_FIND_DATAW {
                dwFileAttributes: m.dwFileAttributes,
                ftCreationTime: m.ftCreationTime,
                ftLastAccessTime: m.ftLastAccessTime,
                ftLastWriteTime: m.ftLastWriteTime,
                nFileSizeHigh: m.nFileSizeHigh,
                nFileSizeLow: m.nFileSizeLow,
                ..Default::default()
            };
            // Volume::open limits every component to 255 UTF-16 code units.
            for (dst, c) in item.cFileName.iter_mut().zip(leaf.encode_utf16()) {
                *dst = c;
            }
            fill(&mut item, info) == 0
        };
        if id != 0 && (!emit(id, ".") || !emit(dir.parent, "..")) {
            return 0;
        }
        for &child in &dir.children {
            let path = &d.volume.nodes[child].path;
            if !emit(child, path.rsplit('\\').next().unwrap_or(path)) {
                break;
            }
        }
        0
    })
}

unsafe extern "system" fn space(
    available: *mut u64,
    total: *mut u64,
    free: *mut u64,
    info: Info,
) -> i32 {
    dispatch(info, |d| {
        if !available.is_null() {
            *available = 0;
        }
        if !free.is_null() {
            *free = 0;
        }
        if !total.is_null() {
            *total = d.volume.total.max(4096);
        }
        0
    })
}

unsafe extern "system" fn volume_info(
    label: *mut u16,
    label_len: u32,
    serial: *mut u32,
    max: *mut u32,
    flags: *mut u32,
    name: *mut u16,
    name_len: u32,
    info: Info,
) -> i32 {
    dispatch(info, |d| {
        let put = |dst: *mut u16, cap: u32, text: &str| {
            if dst.is_null() || text.len() >= cap as usize {
                return false;
            }
            for (i, c) in text.encode_utf16().chain([0]).enumerate() {
                dst.add(i).write(c);
            }
            true
        };
        if !put(label, label_len, "GameVault") || !put(name, name_len, "GVA1") {
            return SHORT_BUFFER;
        }
        if !serial.is_null() {
            *serial = d.serial;
        }
        if !max.is_null() {
            *max = 255;
        }
        // Preserved names, Unicode, read-only volume.
        if !flags.is_null() {
            *flags = 2 | 4 | if d.overlay.is_none() { 0x80000 } else { 0 };
        }
        0
    })
}

unsafe extern "system" fn write(
    _: Name,
    _: *const c_void,
    _: u32,
    written: *mut u32,
    _: i64,
    _: Info,
) -> i32 {
    if !written.is_null() {
        *written = 0;
    }
    READ_ONLY
}
unsafe extern "system" fn flush(_: Name, _: Info) -> i32 {
    0
}
unsafe extern "system" fn deny_delete(_: Name, _: Info) -> i32 {
    READ_ONLY
}
unsafe extern "system" fn deny_size(_: Name, _: i64, _: Info) -> i32 {
    READ_ONLY
}
unsafe extern "system" fn deny_move(_: Name, _: Name, _: i32, _: Info) -> i32 {
    READ_ONLY
}
unsafe extern "system" fn deny_attrs(_: Name, _: u32, _: Info) -> i32 {
    READ_ONLY
}
unsafe extern "system" fn deny_time(
    _: Name,
    _: *const FILETIME,
    _: *const FILETIME,
    _: *const FILETIME,
    _: Info,
) -> i32 {
    READ_ONLY
}
unsafe extern "system" fn deny_security(_: Name, _: *mut u32, _: Ptr, _: u32, _: Info) -> i32 {
    READ_ONLY
}

// DOKAN_OPERATIONS, dokan.h lines 257–779. NULL lets Dokan supply pattern
// filtering, lock handling and its default security response.
fn operations() -> Operations {
    [
        open as *const (),
        cleanup as *const (),
        close as *const (),
        read as *const (),
        write as *const (),
        flush as *const (),
        metadata as *const (),
        list as *const (),
        null(), // FindFilesWithPattern
        deny_attrs as *const (),
        deny_time as *const (),
        deny_delete as *const (),
        deny_delete as *const (),
        deny_move as *const (),
        deny_size as *const (),
        deny_size as *const (),
        null(), // LockFile
        null(), // UnlockFile
        space as *const (),
        volume_info as *const (),
        null(), // Mounted
        null(), // Unmounted
        null(), // GetFileSecurity
        deny_security as *const (),
        null(), // FindStreams
    ]
}

struct Module(HMODULE);
impl Drop for Module {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

type Version = unsafe extern "system" fn() -> u32;
type Lifecycle = unsafe extern "system" fn();
type Create = unsafe extern "system" fn(*mut Options, *mut Operations, *mut Ptr) -> i32;
type Wait = unsafe extern "system" fn(Ptr, u32) -> u32;
type Close = unsafe extern "system" fn(Ptr);

struct Api {
    _module: Module,
    create: Create,
    wait: Wait,
    close: Close,
    shutdown: Lifecycle,
}

impl Drop for Api {
    fn drop(&mut self) {
        unsafe { (self.shutdown)() }
    }
}

impl Api {
    fn load() -> Result<Self> {
        ensure!(cfg!(target_arch = "x86_64"), "Dokan trials require x64");
        unsafe {
            let mut path = vec![0u16; 32768];
            let n = GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) as usize;
            ensure!(n > 0 && n < path.len(), "System directory unavailable");
            path.truncate(n);
            path.extend(r"\dokan2.dll".encode_utf16().chain([0]));
            let dll = LoadLibraryExW(path.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            ensure!(!dll.is_null(), "Dokan 2.3.1 is not installed in System32");
            let module = Module(dll);
            macro_rules! symbol {
                ($name:literal, $ty:ty) => {{
                    let raw = GetProcAddress(dll, concat!($name, "\0").as_ptr()).context($name)?;
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(raw)
                }};
            }
            let version = symbol!("DokanVersion", Version);
            ensure!(
                (u32::from(VERSION)..300).contains(&version()),
                "Expected compatible Dokan 2.3.1 or later in 2.x"
            );
            let driver = symbol!("DokanDriverVersion", Version);
            let init = symbol!("DokanInit", Lifecycle);
            let create = symbol!("DokanCreateFileSystem", Create);
            let wait = symbol!("DokanWaitForFileSystemClosed", Wait);
            let close = symbol!("DokanCloseHandle", Close);
            let shutdown = symbol!("DokanShutdown", Lifecycle);
            init();
            let api = Self {
                _module: module,
                create,
                wait,
                close,
                shutdown,
            };
            ensure!(driver() != 0, "Dokan 2 driver unavailable");
            Ok(api)
        }
    }
}

fn plain(path: &Path) -> Result<()> {
    let m = path.symlink_metadata()?;
    ensure!(
        m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Expected an ordinary directory"
    );
    Ok(())
}

// Identify the newly created NTFS directory independently of its path. Never
// recursively remove a mount directory, including on an error path.
type DirectoryId = (u32, u32, u32);
fn directory_id(path: &Path, allow_attached: bool) -> Result<DirectoryId> {
    let handle = File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut m = BY_HANDLE_FILE_INFORMATION::default();
    ensure!(
        unsafe { GetFileInformationByHandle(handle.as_raw_handle(), &mut m) } != 0,
        "Cannot identify mount folder"
    );
    ensure!(
        m.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0
            && (allow_attached || m.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT == 0),
        "Mount is not an ordinary directory"
    );
    Ok((m.dwVolumeSerialNumber, m.nFileIndexHigh, m.nFileIndexLow))
}

struct Scratch {
    path: PathBuf,
    id: DirectoryId,
}

impl Scratch {
    fn new() -> Result<Self> {
        use std::path::{Component, Prefix};
        let mut base = PathBuf::from(env::var_os("LOCALAPPDATA").context("LocalAppData")?);
        ensure!(
            base.is_absolute()
                && matches!(base.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
                && !base.components().any(|c| matches!(c, Component::ParentDir)),
            "Expected a local application data path"
        );
        for parent in base.ancestors() {
            plain(parent)?;
        }
        for part in ["GameVault", "Mounts"] {
            base.push(part);
            match fs::create_dir(&base) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.into()),
                _ => {}
            }
            plain(&base)?;
        }
        let path = tempfile::Builder::new()
            .prefix("gva-")
            .tempdir_in(&base)?
            .keep();
        let id = directory_id(&path, false)?;
        let scratch = Self { path, id };
        ensure!(
            scratch.path.parent() == Some(base.as_path())
                && scratch.path.as_os_str().encode_wide().count() + 1 < 260,
            "Unsupported Dokan mount path"
        );
        scratch.check().context("Dokan new empty mount folder")?;
        Ok(scratch)
    }

    fn check(&self) -> Result<()> {
        ensure!(
            directory_id(&self.path, false)? == self.id
                && fs::read_dir(&self.path)?.next().is_none(),
            "Mount folder was replaced or is not empty"
        );
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Dokan may leave its disconnected junction after CloseHandle. Check
        // the NTFS directory itself with OPEN_REPARSE_POINT, then remove only
        // that directory entry. No traversal of the target or its children.
        if directory_id(&self.path, true).ok() == Some(self.id) {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

// All FFI targets have stable storage while the dispatcher is running.
struct Mount {
    api: Api,
    handle: Ptr,
    disk: Box<Disk>,
    _name: Vec<u16>,
    options: Box<Options>,
    ops: Box<Operations>,
}

impl Mount {
    fn start(api: Api, disk: Box<Disk>, scratch: &Scratch) -> Result<Self> {
        let name: Vec<_> = scratch.path.as_os_str().encode_wide().chain([0]).collect();
        let options = Box::new(disk.options(name.as_ptr()));
        let ops = if disk.overlay.is_some() {
            writable::callbacks()
        } else {
            operations()
        };
        let mut m = Self {
            api,
            handle: null_mut(),
            disk,
            _name: name,
            options,
            ops: Box::new(ops),
        };
        scratch.check().context("Dokan recheck before mount")?;
        let status = unsafe { (m.api.create)(&mut *m.options, &mut *m.ops, &mut m.handle) };
        ensure!(
            status == 0 && !m.handle.is_null(),
            "Dokan mount failed ({status})"
        );
        ensure!(
            scratch
                .path
                .symlink_metadata()
                .context("Dokan attached folder metadata")?
                .file_attributes()
                & FILE_ATTRIBUTE_REPARSE_POINT
                != 0,
            "Dokan did not attach to the requested folder"
        );
        Ok(m)
    }

    fn stop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                (self.api.close)(self.handle);
            }
            self.handle = null_mut();
        }
    }
}

impl Drop for Mount {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Use an isolated worker, compare against independent decoded bytes, then
/// close the volume before reporting success. No games or launchers start.
pub fn probe(archive: &Path) -> Result<()> {
    let api = Api::load().context("Dokan runtime")?;
    let disk = Box::new(Disk::open(archive).context("Dokan archive")?);
    let node = &disk.volume.nodes[disk.volume.largest()];
    let name = node.path.clone();
    let size = node.size;
    ensure!(size != 0, "Empty file");
    let source = reader::Reader::open(archive).context("Dokan reference reader")?;
    let scratch = Scratch::new().context("Dokan temporary directory")?;
    let start = Instant::now();
    let mut m = Mount::start(api, disk, &scratch).context("Dokan mount")?;
    let mounted = start.elapsed().as_millis();
    let mut file = File::options()
        .read(true)
        .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_RANDOM_ACCESS)
        .open(scratch.path.join(&name))
        .context("Dokan open")?;
    let opened = m.disk.volume.ranges().1;
    let n = 65541.min(size as usize);
    let mut actual = vec![0; n];
    let mut wanted = vec![0; n];
    for off in [0, (size - n as u64) / 2, size - n as u64] {
        file.seek(SeekFrom::Start(off))
            .with_context(|| format!("Dokan seek to {off}"))?;
        file.read_exact(&mut actual)
            .with_context(|| format!("Dokan read at {off}"))?;
        ensure!(
            source
                .read(&name, off, &mut wanted)
                .context("Dokan reference read")?
                == n
                && actual == wanted,
            "Dokan read mismatch"
        );
    }
    drop(file);
    m.stop();
    let stats = m.disk.volume.ranges();
    drop(m);
    let root = scratch.path.clone();
    drop(scratch);
    ensure!(
        !root.try_exists().context("Dokan unmount verification")? && stats.3 == 0,
        "Проверьте отключение Dokan и журнал чтения"
    );
    println!(
        "verified=3 size={size} mount_ms={mounted} on_open={opened} requested={} transferred={} archive_bytes={} errors=0 cleaned=1",
        3 * n,
        stats.1,
        stats.2
    );
    Ok(())
}
pub fn serve(archive: &Path, signal: &Path) -> Result<()> {
    let signal = std::path::absolute(signal)?;
    ensure!(
        matches!(signal.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
        "Signal path already exists or is inaccessible"
    );
    let api = Api::load()?;
    let disk = Box::new(Disk::open(archive)?);
    let scratch = Scratch::new()?;
    let mut mount = Mount::start(api, disk, &scratch)?;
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
    println!("ready readonly=1 {}", mount.disk.volume.stats());
    while signal.is_file() {
        ensure!(
            unsafe { (mount.api.wait)(mount.handle, 600) } == WAIT_TIMEOUT,
            "Dokan stopped before the test ended"
        );
    }
    mount.stop();
    let stats = mount.disk.volume.ranges();
    println!("{}", mount.disk.volume.stats());
    drop(mount);
    let root = scratch.path.clone();
    drop(scratch);
    let clean =
        matches!(root.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound);
    println!(
        "errors={} cleaned={} archive_bytes={} transferred={}",
        stats.3,
        u8::from(clean),
        stats.2,
        stats.1
    );
    ensure!(clean, "Mount folder retained for inspection");
    ensure!(stats.3 == 0, "Read errors during Dokan trial");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    unsafe extern "system" fn collect(item: *mut WIN32_FIND_DATAW, info: Info) -> i32 {
        let out = &mut *(*info).processing.cast::<Vec<String>>();
        let name = &(*item).cFileName;
        let n = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        out.push(String::from_utf16_lossy(&name[..n]));
        0
    }

    #[test]
    fn read_only_callbacks_without_driver() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("input");
        fs::create_dir_all(root.join("Data"))?;
        let bytes: Vec<_> = (0..180_003).map(|n| (n % 251) as u8).collect();
        fs::write(root.join(r"Data\ИгРА.bin"), &bytes)?;
        let archive = t.path().join("a.gva");
        pack(&root, &archive)?;
        let disk = Disk::open(&archive)?;
        let options = disk.options(null());
        assert_ne!(options.flags & WRITE_PROTECT, 0);
        let mut found = Vec::<String>::new();
        let mut info = FileInfo {
            options: &options,
            processing: ptr::from_mut(&mut found).cast(),
            ..Default::default()
        };
        let root = wide(r"\");
        let dir = wide(r"\data");
        let file = wide(r"\DATA\игра.bin");
        let mut meta = BY_HANDLE_FILE_INFORMATION::default();
        unsafe {
            assert_eq!(list(root.as_ptr(), Some(collect), &mut info), 0);
            assert_eq!(list(dir.as_ptr(), Some(collect), &mut info), 0);
            assert_eq!(found, ["Data", ".", "..", "ИгРА.bin"]);
            assert_eq!(metadata(file.as_ptr(), &mut meta, &mut info), 0);
            assert_eq!(meta.nFileSizeLow, bytes.len() as u32);
            assert_eq!(meta.dwFileAttributes, FILE_ATTRIBUTE_READONLY);
            assert_eq!(disk.volume.ranges().0, 0);
            assert_eq!(
                open(file.as_ptr(), null_mut(), 1, 0, 0, 1, 0x40, &mut info),
                0
            );
            cleanup(file.as_ptr(), &mut info);
            let mut out = [0u8; 4096];
            let mut got = 0;
            for off in [65535, bytes.len() - 3, bytes.len()] {
                assert_eq!(
                    read(
                        file.as_ptr(),
                        out.as_mut_ptr().cast(),
                        out.len() as u32,
                        &mut got,
                        off as i64,
                        &mut info
                    ),
                    0
                );
                let expected = &bytes[off..(off + out.len()).min(bytes.len())];
                assert_eq!(&out[..got as usize], expected);
            }
            assert_eq!(disk.volume.ranges().1, 4099);
            assert_eq!(
                write(file.as_ptr(), null(), 1, &mut got, 0, &mut info),
                READ_ONLY
            );
            assert_eq!(got, 0);
            close(file.as_ptr(), &mut info);
            assert_eq!(info.context, 0);
            for (access, disposition, flags) in [
                (2, 1, 0),
                (0x40000000, 1, 0),
                (1, 2, 0),
                (1, 5, 0),
                (1, 1, 0x1000),
            ] {
                assert_eq!(
                    open(
                        file.as_ptr(),
                        null_mut(),
                        access,
                        0,
                        0,
                        disposition,
                        flags,
                        &mut info
                    ),
                    READ_ONLY
                );
            }
            assert_eq!(open(dir.as_ptr(), null_mut(), 1, 0, 0, 1, 1, &mut info), 0);
            assert_eq!(info.directory, 1);
        }
        Ok(())
    }

    #[test]
    fn cleanup_preserves_nonempty_directory_without_driver() -> Result<()> {
        let t = tempfile::tempdir()?;
        let path = t.path().join("gva-test");
        fs::create_dir(&path)?;
        let scratch = Scratch {
            id: directory_id(&path, false)?,
            path: path.clone(),
        };
        scratch.check()?;
        fs::write(path.join("keep"), b"keep")?;
        drop(scratch);
        assert_eq!(fs::read(path.join("keep"))?, b"keep");
        Ok(())
    }
}
