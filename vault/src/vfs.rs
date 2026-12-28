//! One archive per provider process. All offsets are decoded locally, on demand.
//! The NTFS projection is private and temporary. No changes go back to the GVA.
use super::*;
use std::{
    mem::{offset_of, size_of},
    os::windows::ffi::OsStrExt,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};
use windows_sys::Win32::Storage::{CloudFilters::*, FileSystem::*};
fn wide(p: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    p.as_ref().encode_wide().chain([0]).collect()
}
fn hr(code: i32, what: &str) -> Result<()> {
    ensure!(code >= 0, "{what} failed (0x{:08X})", code as u32);
    Ok(())
}
struct Backend {
    volume: stream::Volume,
    entries: Vec<(String, u64)>,
    ids: Vec<usize>,
    bytes: AtomicU64,
    calls: AtomicU64,
    errors: AtomicU64,
}
static BACKEND: OnceLock<Backend> = OnceLock::new();
fn send(info: &CF_CALLBACK_INFO, offset: i64, length: i64, buf: Option<&[u8]>) -> Result<()> {
    let op = CF_OPERATION_INFO {
        StructSize: size_of::<CF_OPERATION_INFO>() as u32,
        Type: CF_OPERATION_TYPE_TRANSFER_DATA,
        ConnectionKey: info.ConnectionKey,
        TransferKey: info.TransferKey,
        RequestKey: info.RequestKey,
        CorrelationVector: info.CorrelationVector,
        ..Default::default()
    };
    let transfer = CF_OPERATION_PARAMETERS_0_0 {
        CompletionStatus: if buf.is_some() {
            0
        } else {
            0xC0000001u32 as i32
        },
        Buffer: buf.map_or(std::ptr::null(), |v| v.as_ptr().cast()),
        Offset: offset,
        Length: length,
        ..Default::default()
    };
    let mut params = CF_OPERATION_PARAMETERS {
        ParamSize: (offset_of!(CF_OPERATION_PARAMETERS, Anonymous) + size_of_val(&transfer)) as u32,
        Anonymous: CF_OPERATION_PARAMETERS_0 {
            TransferData: transfer,
        },
    };
    hr(unsafe { CfExecute(&op, &mut params) }, "CfExecute")
}
#[path = "requests.rs"]
mod requests;
use requests::{callback, cancel_callback};
struct Projection {
    root: PathBuf,
    key: Option<i64>,
    registered: bool,
    files: Vec<PathBuf>,
    dirs: std::collections::BTreeSet<PathBuf>,
    session: Option<changes::Session>,
    committed: bool,
}
fn disk_space(root: &Path) -> u64 {
    let mut available = 0;
    unsafe {
        GetDiskFreeSpaceExW(
            wide(root).as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
    }
    available
}
fn backend() -> &'static Backend {
    BACKEND.get().expect("Connected backend")
}
impl Projection {
    fn new(archive: &Path) -> Result<Self> {
        Self::create(reader::Reader::open(archive)?)
    }
    fn create(reader: reader::Reader) -> Result<Self> {
        Self::mount(reader, None, None, None, false)
    }
    fn mount(
        reader: reader::Reader,
        history: Option<&Path>,
        checked_cache: Option<&Path>,
        session: Option<changes::Session>,
        local: bool,
    ) -> Result<Self> {
        let mut entries: Vec<_> = reader
            .files
            .values()
            .map(|e| (e.name.clone(), e.size))
            .collect();
        entries.sort();
        let volume = stream::Volume::open(reader)?;
        let ids = entries
            .iter()
            .map(|(name, _)| volume.lookup(name).context("Unknown node"))
            .collect::<Result<Vec<_>>>()?;

        ensure!(!entries.is_empty(), "Empty archive");
        ensure!(
            BACKEND
                .set(Backend {
                    volume,
                    entries,
                    ids,
                    bytes: 0.into(),
                    calls: 0.into(),
                    errors: 0.into()
                })
                .is_ok(),
            "One mount per process"
        );
        let parent = PathBuf::from(env::var_os("LOCALAPPDATA").context("No LocalAppData")?)
            .join("GameVault")
            .join("Mounts");
        fs::create_dir_all(&parent)?;
        let root = tempfile::Builder::new()
            .prefix("gva-")
            .tempdir_in(parent)?
            .keep();
        let mut proj = Self {
            root,
            key: None,
            registered: false,
            files: vec![],
            dirs: Default::default(),
            session,
            committed: false,
        };
        let available = disk_space(&proj.root);
        let b = backend();
        let mut stage = std::collections::HashSet::new();
        if local {
            ensure!(
                available >= b.volume.total,
                "Не хватает места для полной временной копии игры"
            );
        } else if let Some(dir) = history {
            let p = machine();
            let cap = (p.free_ram / 64)
                .clamp(8 << 20, 256 << 20)
                .min(available / 16);
            stage.extend(b.volume.startup_files(dir, cap).unwrap_or_default());
        }
        let mut prepared = 0u64;
        let mut staged = 0usize;
        let timer = Instant::now();
        if !local {
            let name = wide("GameVault Local");
            let ver = wide(env!("CARGO_PKG_VERSION"));
            let base = wide(&proj.root);
            let reg = CF_SYNC_REGISTRATION {
                StructSize: size_of::<CF_SYNC_REGISTRATION>() as u32,
                ProviderName: name.as_ptr(),
                ProviderVersion: ver.as_ptr(),
                ProviderId: windows_sys::core::GUID::from_u128(
                    0xa32a7850_0df9_439b_b21d_d8f0fa7adcc7,
                ),
                ..Default::default()
            };
            let policy = CF_SYNC_POLICIES {
                StructSize: size_of::<CF_SYNC_POLICIES>() as u32,
                Hydration: CF_HYDRATION_POLICY {
                    // Satisfy the requested range without scheduling the rest
                    // of a resource as background I/O.
                    Primary: CF_HYDRATION_POLICY_PARTIAL,
                    // Allow Windows to keep completed ranges until the view is
                    // removed. Streaming-only delivery stalled cross-process
                    // random reads on a 16 MiB test resource.
                    Modifier: 0,
                },
                InSync: CF_INSYNC_POLICY_TRACK_FILE_LAST_WRITE_TIME,
                Population: CF_POPULATION_POLICY {
                    Primary: CF_POPULATION_POLICY_ALWAYS_FULL,
                    Modifier: 0,
                },
                ..Default::default()
            };
            hr(
                unsafe {
                    CfRegisterSyncRoot(
                        base.as_ptr(),
                        &reg,
                        &policy,
                        CF_REGISTER_FLAG_MARK_IN_SYNC_ON_ROOT,
                    )
                },
                "Register projection",
            )?;
            proj.registered = true;
            let callbacks = [
                CF_CALLBACK_REGISTRATION {
                    Type: CF_CALLBACK_TYPE_FETCH_DATA,
                    Callback: Some(callback),
                },
                CF_CALLBACK_REGISTRATION {
                    Type: CF_CALLBACK_TYPE_CANCEL_FETCH_DATA,
                    Callback: Some(cancel_callback),
                },
                CF_CALLBACK_REGISTRATION {
                    Type: CF_CALLBACK_TYPE_NONE,
                    Callback: None,
                },
            ];
            let mut key = 0;
            hr(
                unsafe {
                    CfConnectSyncRoot(
                        base.as_ptr(),
                        callbacks.as_ptr(),
                        std::ptr::null(),
                        CF_CONNECT_FLAG_NONE,
                        &mut key,
                    )
                },
                "Connect projection",
            )?;
            proj.key = Some(key);
        }
        let mut scratch = Vec::new();
        for (i, (path, size)) in backend().entries.iter().enumerate() {
            if proj.session.as_ref().is_some_and(|s| s.hidden(path)) {
                continue;
            }
            let dest = proj.root.join(path);
            let dir = dest.parent().context("Missing parent")?;
            let mut here = proj.root.clone();
            for component in dir.strip_prefix(&proj.root)?.components() {
                here.push(component.as_os_str());
                if !proj.dirs.contains(&here) {
                    fs::create_dir(&here)?;
                    proj.dirs.insert(here.clone());
                }
                ensure!(
                    here.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
                    "Unexpected link"
                );
            }
            ensure!(*size <= i64::MAX as u64, "File too large");
            let source = checked_cache
                .map(|root| root.join(path).metadata())
                .transpose()?;
            if let Some(meta) = &source {
                ensure!(meta.is_file() && meta.len() == *size, "Cache changed");
            }
            let node = b.ids[i];
            let sidecar = source.is_some()
                && (*size <= 4096 || !path.to_ascii_lowercase().ends_with(".resource"));
            let selected = stage.contains(&node);
            if local || sidecar || selected {
                let mut out = tempfile::NamedTempFile::new_in(dir)?;
                let mut off = 0;
                scratch.resize((*size).min(1024 * 1024) as usize, 0u8);
                while off < *size {
                    let n = b.volume.stage_read(node, off, &mut scratch)?;
                    ensure!(n != 0, "Short staged read");
                    out.write_all(&scratch[..n])?;
                    off += n as u64;
                }
                if let Some(m) = source.as_ref() {
                    out.as_file().set_modified(m.modified()?)?;
                }
                out.persist_noclobber(&dest)?;
                proj.files.push(dest);
                prepared += size;
                staged += 1;
                if selected {
                    b.volume.staged(node);
                }
                continue;
            }
            let short = wide(dest.file_name().context("Bad filename")?);
            let id = i as u64;
            let mut ph = CF_PLACEHOLDER_CREATE_INFO {
                RelativeFileName: short.as_ptr(),
                FileIdentity: (&id as *const u64).cast(),
                FileIdentityLength: 8,
                Flags: CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC,
                ..Default::default()
            };
            ph.FsMetadata.BasicInfo.FileAttributes = FILE_ATTRIBUTE_NORMAL;
            if let Some(m) = source {
                ph.FsMetadata.BasicInfo.CreationTime = m.creation_time() as i64;
                ph.FsMetadata.BasicInfo.LastWriteTime = m.last_write_time() as i64;
                ph.FsMetadata.BasicInfo.LastAccessTime = m.last_access_time() as i64;
                ph.FsMetadata.BasicInfo.ChangeTime = m.last_write_time() as i64;
            }
            ph.FsMetadata.FileSize = *size as i64;
            let mut count = 0;
            hr(
                unsafe {
                    CfCreatePlaceholders(
                        wide(dir).as_ptr(),
                        &mut ph,
                        1,
                        CF_CREATE_FLAG_NONE,
                        &mut count,
                    )
                },
                "Create placeholder",
            )
            .with_context(|| path.clone())?;
            hr(ph.Result, "File status")?;
            proj.files.push(dest);
        }
        if !local && let Some(dir) = history {
            let _ = b.volume.warm(dir);
        }
        println!(
            "local={} prepared_files={staged} prepared_bytes={prepared} preparation_ms={}",
            u8::from(local),
            timer.elapsed().as_millis()
        );
        if let Some(s) = &proj.session {
            s.start(&proj.root)?;
        }
        Ok(proj)
    }
    fn save(&mut self) -> Result<usize> {
        let Some(session) = self.session.as_mut() else {
            return Ok(0);
        };
        let registered = self.registered;
        let unchanged = |path: &Path, name: &str| {
            if path.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                let mut f = File::open(path)?;
                return backend().volume.matches_contents(name, &mut f);
            }
            ensure!(registered, "Unexpected reparse point in local session");
            untouched(path, name)
        };
        let count = session.commit(&self.root, &backend().entries, unchanged, || {
            backend().errors.load(Ordering::Relaxed) == 0
        })?;
        for name in session.recorded() {
            let p = self.root.join(name);
            for d in p.ancestors().skip(1).take_while(|d| *d != self.root) {
                self.dirs.insert(d.to_owned());
            }
            self.files.push(p);
        }
        self.committed = true;
        Ok(count)
    }
    fn stats(&self) {
        let b = backend();
        let mut allocated = 0;
        for path in &self.files {
            let mut hi = 0;
            let lo = unsafe { GetCompressedFileSizeW(wide(path).as_ptr(), &mut hi) };
            if lo != u32::MAX {
                allocated += (hi as u64) << 32 | lo as u64
            }
        }
        println!(
            "reads={} transferred={} allocated={} errors={}",
            b.calls.load(Ordering::Relaxed),
            b.bytes.load(Ordering::Relaxed),
            allocated,
            b.errors.load(Ordering::Relaxed)
        );
    }
}
// Read the identity without opening the data stream. A renamed or rewritten
// placeholder is a real edit even when the original and new sizes are equal.
fn untouched(path: &Path, name: &str) -> Result<bool> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    let meta = path.symlink_metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        return Ok(false);
    }
    let f = File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut buf = [0u64; 16];
    let mut n = 0;
    hr(
        unsafe {
            CfGetPlaceholderInfo(
                f.as_raw_handle(),
                CF_PLACEHOLDER_INFO_BASIC,
                buf.as_mut_ptr().cast(),
                size_of_val(&buf) as u32,
                &mut n,
            )
        },
        "Session file is not a local placeholder",
    )?;
    let info = unsafe { &*buf.as_ptr().cast::<CF_PLACEHOLDER_BASIC_INFO>() };
    ensure!(
        info.FileIdentityLength == 8
            && n as usize >= offset_of!(CF_PLACEHOLDER_BASIC_INFO, FileIdentity) + 8,
        "Unknown session file identity"
    );
    let id = unsafe { info.FileIdentity.as_ptr().cast::<u64>().read_unaligned() } as usize;
    Ok(info.InSyncState == CF_IN_SYNC_STATE_IN_SYNC
        && backend()
            .entries
            .get(id)
            .is_some_and(|(path, size)| *size == meta.len() && path.to_lowercase() == name))
}
fn verified_copy(path: &Path, root: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    let Ok(rel) = path.strip_prefix(root) else {
        return false;
    };
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
    {
        return false;
    }
    if path
        .ancestors()
        .skip(1)
        .take_while(|p| *p != root)
        .any(|p| {
            !p.symlink_metadata()
                .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
        })
    {
        return false;
    }
    let Ok(mut f) = fs::OpenOptions::new().read(true).share_mode(0).open(path) else {
        return false;
    };
    backend()
        .volume
        .matches_contents(&rel.to_string_lossy(), &mut f)
        .unwrap_or(false)
}
impl Drop for Projection {
    fn drop(&mut self) {
        if let Some(key) = self.key {
            unsafe {
                CfDisconnectSyncRoot(key);
            }
        }
        for path in self.files.iter().filter(|_| self.registered) {
            let mut fd = WIN32_FIND_DATAW::default();
            let h = unsafe { FindFirstFileW(wide(path).as_ptr(), &mut fd) };
            if h != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
                unsafe {
                    FindClose(h);
                }
                let state = unsafe {
                    CfGetPlaceholderStateFromAttributeTag(fd.dwFileAttributes, fd.dwReserved0)
                };
                let mask = CF_PLACEHOLDER_STATE_PLACEHOLDER | CF_PLACEHOLDER_STATE_IN_SYNC;
                if state != u32::MAX
                    && state & mask == mask
                    && (self.session.is_none()
                        || path.strip_prefix(&self.root).is_ok_and(|rel| {
                            untouched(path, &rel.to_string_lossy().to_lowercase()).unwrap_or(false)
                        }))
                {
                    let _ = fs::remove_file(path);
                }
            }
        }
        for d in self.dirs.iter().rev() {
            let _ = fs::remove_dir(d);
        }
        if self.registered {
            if let Err(e) = hr(
                unsafe { CfUnregisterSyncRoot(wide(&self.root).as_ptr()) },
                "Unregister",
            ) {
                eprintln!("{e}")
            }
        }
        // Windows can materialize a plain file when unregistering a sync root.
        // Never remove modified files or anything added by a game.
        for path in &self.files {
            let saved = self.committed
                && path.strip_prefix(&self.root).is_ok_and(|rel| {
                    self.session
                        .as_ref()
                        .is_some_and(|s| s.verified(path, &rel.to_string_lossy()))
                });
            if saved || verified_copy(path, &self.root) {
                let _ = fs::remove_file(path);
            }
        }
        for d in self.dirs.iter().rev() {
            let _ = fs::remove_dir(d);
        }
        if self.root.exists() && fs::remove_dir(&self.root).is_err() {
            eprintln!("Kept local changes in {}", self.root.display())
        } else if self.committed && matches!(self.root.try_exists(), Ok(false)) {
            if let Some(s) = &self.session {
                if let Err(e) = s.complete() {
                    eprintln!("Session cleanup failed: {e}")
                }
            }
        }
    }
}
pub fn probe(archive: &Path) -> Result<()> {
    let proj = Projection::new(archive)?;
    println!("Mounted: {}", proj.root.display());
    proj.stats();
    let (name, size) = backend().entries.iter().max_by_key(|e| e.1).unwrap();
    let mut f = File::open(proj.root.join(name))?;
    println!(
        "on_open_transferred={}",
        backend().bytes.load(Ordering::Relaxed)
    );
    for off in [0, size / 2, size.saturating_sub(65541)] {
        let n = 65541.min((size - off) as usize);
        let mut from_archive = vec![0; n];
        let mut actual = vec![0; n];
        let v = &backend().volume;
        v.read(
            v.lookup(name).context("Missing file")?,
            off,
            &mut from_archive,
        )?;
        f.seek(SeekFrom::Start(off))?;
        f.read_exact(&mut actual)?;
        ensure!(actual == from_archive, "Wrong projection data");
    }
    proj.stats();
    println!("Verified 3 ranges");
    Ok(())
}
pub(super) fn matches_install(reader: &reader::Reader, original: &Path) -> Result<()> {
    ensure!(
        original.is_dir()
            && original.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Invalid install directory"
    );
    let mut list = vec![];
    gather(original, Path::new(""), &mut list)?;
    ensure!(
        list.len() == reader.files.len(),
        "Состав игры изменился. Создайте новый архив."
    );
    let mut block = vec![0; MAX];
    let mut seen = std::collections::HashSet::new();
    for rel in list {
        let k = rel.to_str().context("Unsupported name")?.to_lowercase();
        ensure!(seen.insert(k.clone()), "Duplicate path");
        let entry = reader.files.get(&k).context("Игра и архив отличаются")?;
        let mut f = File::open(original.join(&rel))?;
        ensure!(
            f.metadata()?.len() == entry.size,
            "Размер файла отличается: {}",
            rel.display()
        );
        for (_, part) in &entry.parts {
            f.read_exact(&mut block[..part.len])?;
            ensure!(
                blake3::hash(&block[..part.len]).as_bytes() == &part.hash,
                "Отличия от архива: {}",
                rel.display()
            );
        }
    }
    Ok(())
}
pub fn serve(archive: &Path, signal: &Path, original: Option<&Path>) -> Result<()> {
    serve_mode(archive, signal, original, View::Probe)
}
pub fn serve_game(archive: &Path, signal: &Path, original: Option<&Path>) -> Result<()> {
    serve_mode(archive, signal, original, View::Game)
}
pub fn serve_cache(archive: &Path, signal: &Path, original: &Path) -> Result<()> {
    ensure!(
        original
            .file_name()
            .is_some_and(|s| s.eq_ignore_ascii_case("cache")),
        "Expected cache folder"
    );
    serve_mode(archive, signal, Some(original), View::Cache)
}
pub fn serve_local(archive: &Path, signal: &Path, original: Option<&Path>) -> Result<()> {
    serve_mode(archive, signal, original, View::Local)
}
#[derive(Clone, Copy, PartialEq)]
enum View {
    Probe,
    Game,
    Local,
    Cache,
}
fn serve_mode(archive: &Path, signal: &Path, original: Option<&Path>, mode: View) -> Result<()> {
    let cache = mode == View::Cache;
    let writable = matches!(mode, View::Game | View::Local);
    let local = mode == View::Local;
    ensure!(!signal.try_exists()?, "Control file already exists");
    let reader = reader::Reader::open(archive)?;
    if let Some(dir) = original {
        matches_install(&reader, dir)?;
    }
    let history = PathBuf::from(env::var_os("LOCALAPPDATA").context("LocalAppData")?)
        .join(r"GameVault\History");
    let session = if writable {
        Some(changes::Session::open(archive, reader.key())?)
    } else {
        None
    };
    let mut proj = Projection::mount(
        reader,
        Some(&history),
        original.filter(|_| cache),
        session,
        local,
    )?;
    let mut f = File::create_new(signal)?;
    f.write_all(proj.root.to_string_lossy().as_bytes())?;
    f.sync_all()?;
    drop(f);
    let mut last = (0, 0, 0);
    let mut tick = Instant::now();
    while signal.is_file() {
        if cache && tick.elapsed().as_secs() >= 3 {
            tick = Instant::now();
            let b = backend();
            let state = (
                b.calls.load(Ordering::Relaxed),
                b.bytes.load(Ordering::Relaxed),
                b.errors.load(Ordering::Relaxed),
            );
            if state != last {
                let _ = fs::write(
                    signal.with_extension("stats"),
                    format!(
                        "reads={} transferred={} errors={}",
                        state.0, state.1, state.2
                    ),
                );
                last = state;
            }
        }
        thread::sleep(Duration::from_millis(350))
    }
    let root = proj.root.clone();
    let changes = proj
        .save()
        .with_context(|| format!("Проверьте файлы сеанса в {}", root.display()))?;
    proj.stats();
    println!("{}", backend().volume.stats());
    drop(proj);
    let b = backend();
    if !local && b.errors.load(Ordering::Relaxed) == 0 {
        let _ = b.volume.save(&history);
    }
    if cache && root.exists() {
        println!("changes={}", root.display());
        println!("errors={} cleaned=0", b.errors.load(Ordering::Relaxed));
        return Ok(());
    }
    ensure!(
        !root.exists(),
        "Остались изменённые или занятые файлы. Проверьте {}",
        root.display()
    );
    println!(
        "errors={} cleaned=1 changes={changes}",
        b.errors.load(Ordering::Relaxed)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuse_stale_install() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("game");
        fs::create_dir(&dir)?;
        let p = dir.join("sub");
        fs::create_dir(&p)?;
        let asset = p.join("chunk.pak");
        fs::write(&asset, vec![42u8; 800000])?;
        let a = tmp.path().join("data.gva");
        pack(&dir, &a)?;
        let r = reader::Reader::open(&a)?;
        matches_install(&r, &dir)?;
        fs::write(&asset, vec![43u8; 800000])?;
        assert!(matches_install(&r, &dir).is_err());
        Ok(())
    }
}
