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
fn fetch(b: &Backend, info: &CF_CALLBACK_INFO, mut off: i64, len: i64) -> Result<()> {
    ensure!(
        !info.FileIdentity.is_null() && info.FileIdentityLength == 8 && off >= 0 && len > 0,
        "Invalid request"
    );
    let id = unsafe { info.FileIdentity.cast::<u64>().read_unaligned() } as usize;
    let (name, size) = b.entries.get(id).context("Unknown placeholder")?;
    ensure!(
        *size == info.FileSize as u64 && off < info.FileSize,
        "Size mismatch"
    );
    let end = off
        .checked_add(len)
        .context("Invalid range")?
        .min(info.FileSize);
    while off < end {
        let n = (end - off).min(1024 * 1024) as usize;
        let mut buf = vec![0; n];
        let node = b.volume.lookup(name).context("Unknown node")?;
        let got = b.volume.read(node, off as u64, &mut buf)?;
        ensure!(got == n, "Short read");
        send(info, off, n as i64, Some(&buf))?;
        b.calls.fetch_add(1, Ordering::Relaxed);
        b.bytes.fetch_add(n as u64, Ordering::Relaxed);
        off += n as i64;
    }
    Ok(())
}
unsafe extern "system" fn callback(i: *const CF_CALLBACK_INFO, p: *const CF_CALLBACK_PARAMETERS) {
    if i.is_null() || p.is_null() {
        return;
    }
    let info = unsafe { &*i };
    let req = unsafe { (*p).Anonymous.FetchData };
    let Some(b) = BACKEND.get() else { return };
    let result =
        std::panic::catch_unwind(|| fetch(b, info, req.RequiredFileOffset, req.RequiredLength));
    if !matches!(result, Ok(Ok(()))) {
        if b.errors.fetch_add(1, Ordering::Relaxed) < 4 {
            eprintln!("Read failure: {result:?}")
        }
        let _ = send(info, req.RequiredFileOffset, req.RequiredLength, None);
    }
}
struct Projection {
    root: PathBuf,
    key: Option<i64>,
    registered: bool,
    files: Vec<PathBuf>,
    dirs: std::collections::BTreeSet<PathBuf>,
}
fn backend() -> &'static Backend {
    BACKEND.get().expect("Connected backend")
}
impl Projection {
    fn new(archive: &Path) -> Result<Self> {
        Self::create(reader::Reader::open(archive)?)
    }
    fn create(reader: reader::Reader) -> Result<Self> {
        Self::mount(reader, None, None)
    }
    fn mount(
        reader: reader::Reader,
        history: Option<&Path>,
        checked_cache: Option<&Path>,
    ) -> Result<Self> {
        let mut entries: Vec<_> = reader
            .files
            .values()
            .map(|e| (e.name.clone(), e.size))
            .collect();
        entries.sort();
        let volume = stream::Volume::open(reader)?;
        if let Some(dir) = history {
            let _ = volume.warm(dir);
        }
        ensure!(!entries.is_empty(), "Empty archive");
        ensure!(
            BACKEND
                .set(Backend {
                    volume,
                    entries,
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
        };
        let name = wide("GameVault Local");
        let ver = wide("0.3");
        let base = wide(&proj.root);
        let reg = CF_SYNC_REGISTRATION {
            StructSize: size_of::<CF_SYNC_REGISTRATION>() as u32,
            ProviderName: name.as_ptr(),
            ProviderVersion: ver.as_ptr(),
            ProviderId: windows_sys::core::GUID::from_u128(0xa32a7850_0df9_439b_b21d_d8f0fa7adcc7),
            ..Default::default()
        };
        let policy = CF_SYNC_POLICIES {
            StructSize: size_of::<CF_SYNC_POLICIES>() as u32,
            Hydration: CF_HYDRATION_POLICY {
                Primary: CF_HYDRATION_POLICY_PROGRESSIVE,
                Modifier: CF_HYDRATION_POLICY_MODIFIER_STREAMING_ALLOWED,
            },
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
        for (i, (path, size)) in backend().entries.iter().enumerate() {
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
                // Materialize tiny records and writable sidecars from the verified
                // archive. Keep client writes as ordinary files after unmount.
                if *size <= 4096 || !path.to_ascii_lowercase().ends_with(".resource") {
                    let mut out = File::create_new(&dest)?;
                    proj.files.push(dest.clone());
                    let v = &backend().volume;
                    let id = v.lookup(path).context("Unknown sidecar")?;
                    let mut offset = 0;
                    let mut buf = vec![0; (*size).min(256 * 1024) as usize];
                    while offset < *size {
                        let count = v.read(id, offset, &mut buf)?;
                        ensure!(count > 0, "Incomplete cache entry");
                        out.write_all(&buf[..count])?;
                        offset += count as u64;
                    }
                    out.set_modified(meta.modified()?)?;
                    continue;
                }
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
        Ok(proj)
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
        for path in &self.files {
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
                if state != u32::MAX && state & mask == mask {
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
            if verified_copy(path, &self.root) {
                let _ = fs::remove_file(path);
            }
        }
        for d in self.dirs.iter().rev() {
            let _ = fs::remove_dir(d);
        }
        if self.root.exists() && fs::remove_dir(&self.root).is_err() {
            eprintln!("Kept local changes in {}", self.root.display())
        }
    }
}
pub fn probe(archive: &Path) -> Result<()> {
    let proj = Projection::new(archive)?;
    println!("Mounted: {}", proj.root.display());
    proj.stats();
    let (name, size) = backend().entries.iter().max_by_key(|e| e.1).unwrap();
    let mut f = File::open(proj.root.join(name))?;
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
    serve_mode(archive, signal, original, false)
}
pub fn serve_cache(archive: &Path, signal: &Path, original: &Path) -> Result<()> {
    ensure!(
        original
            .file_name()
            .is_some_and(|s| s.eq_ignore_ascii_case("cache")),
        "Expected cache folder"
    );
    serve_mode(archive, signal, Some(original), true)
}
fn serve_mode(archive: &Path, signal: &Path, original: Option<&Path>, cache: bool) -> Result<()> {
    ensure!(!signal.try_exists()?, "Control file already exists");
    let reader = reader::Reader::open(archive)?;
    if let Some(dir) = original {
        matches_install(&reader, dir)?;
    }
    let history = PathBuf::from(env::var_os("LOCALAPPDATA").context("LocalAppData")?)
        .join(r"GameVault\History");
    let proj = Projection::mount(reader, Some(&history), original.filter(|_| cache))?;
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
    proj.stats();
    drop(proj);
    let b = backend();
    let _ = b.volume.save(&history);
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
    println!("errors={} cleaned=1", b.errors.load(Ordering::Relaxed));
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
