//! Writable sessions for immutable GVA1 games. One independently verified
//! archive contains the complete delta, including deletions, for one base index.
use super::*;
use std::collections::{BTreeSet, HashSet};
use std::os::windows::fs::OpenOptionsExt;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

#[derive(serde::Serialize, serde::Deserialize)]
struct Header {
    revision: u32,
    base: String,
    removed: BTreeSet<String>,
}
const HEADER: &str = "session.json";
const DELTA: &str = "session.gva";
const PENDING: &str = "pending.txt";

fn directory(archive: &Path) -> PathBuf {
    archive.with_extension("gva.changes")
}
fn plain(path: &Path) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Unexpected link at {}",
        path.display()
    );
    Ok(())
}
pub fn changes_bytes(archive: &Path) -> Result<u64> {
    let dir = directory(archive);
    if !dir.try_exists()? {
        return Ok(0);
    }
    plain(&dir)?;
    let path = dir.join(DELTA);
    if !path.try_exists()? {
        return Ok(0);
    }
    plain(&path)?;
    Ok(path.metadata()?.len())
}

fn key(p: &Path) -> Result<String> {
    let name = p.to_str().context("Unsupported session path")?;
    ensure!(
        clean(name)
            && p.components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
        "Unsafe session path"
    );
    Ok(name.to_lowercase())
}

fn copy_entry(reader: &reader::Reader, entry: &reader::Entry, path: &Path) -> Result<()> {
    fs::create_dir_all(path.parent().context("Missing parent")?)?;
    let mut f = File::create_new(path)?;
    let mut buf = vec![0; MAX.min(entry.size as usize)];
    let mut off = 0;
    while off < entry.size {
        let n = reader.read(&entry.name, off, &mut buf)?;
        ensure!(n > 0, "Incomplete save data");
        f.write_all(&buf[..n])?;
        off += n as u64;
    }
    f.sync_all()?;
    Ok(())
}
fn matches(path: &Path, entry: &reader::Entry) -> Result<bool> {
    let mut file = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)?;
    if file.metadata()?.len() != entry.size {
        return Ok(false);
    }
    let mut buf = vec![0; MAX];
    for (_, part) in &entry.parts {
        file.read_exact(&mut buf[..part.len])?;
        if blake3::hash(&buf[..part.len]).as_bytes() != &part.hash {
            return Ok(false);
        }
    }
    Ok(true)
}

struct Snapshot {
    reader: reader::Reader,
    meta: Header,
    // case-insensitive game path -> path within the side archive
    files: HashMap<String, String>,
}
impl Snapshot {
    fn open(path: &Path, base: &str) -> Result<Self> {
        plain(path)?;
        let reader = reader::Reader::open(path)?;
        let len = reader
            .files
            .get(HEADER)
            .context("Missing session header")?
            .size;
        ensure!(len <= INDEX_LIMIT as u64, "Oversized session header");
        let mut bytes = vec![0; len as usize];
        ensure!(
            reader.read(HEADER, 0, &mut bytes)? == bytes.len(),
            "Truncated session header"
        );
        let meta: Header = serde_json::from_slice(&bytes)?;
        ensure!(
            meta.revision == 1 && meta.base == base,
            "Изменения относятся к другому архиву"
        );
        for name in &meta.removed {
            ensure!(key(Path::new(name))? == *name, "Invalid deletion");
        }
        let mut files = HashMap::new();
        for e in reader.files.values().filter(|e| e.name != HEADER) {
            let path = e
                .name
                .strip_prefix("data\\")
                .context("Unexpected session file")?;
            let k = key(Path::new(path))?;
            ensure!(
                !meta.removed.contains(&k) && files.insert(k, e.name.clone()).is_none(),
                "Conflicting changes"
            );
        }
        Ok(Self {
            reader,
            meta,
            files,
        })
    }
    fn entry(&self, k: &str) -> Option<&reader::Entry> {
        self.reader.files.get(&self.files.get(k)?.to_lowercase())
    }
    fn hidden(&self, k: &str) -> bool {
        self.meta.removed.contains(k) || self.files.contains_key(k)
    }
    fn materialize(&self, root: &Path) -> Result<()> {
        for native in self.files.values() {
            let e = &self.reader.files[&native.to_lowercase()];
            let rel = native.strip_prefix("data\\").context("Expected data")?;
            let p = root.join(rel);
            for parent in p.ancestors().skip(1).take_while(|p| *p != root) {
                if parent.try_exists()? {
                    plain(parent)?;
                }
            }
            copy_entry(&self.reader, e, &p)?;
        }
        Ok(())
    }
    fn verify(&self, base: &reader::Reader, root: &Path) -> Result<()> {
        plain(root)?;
        let mut list = vec![];
        gather(root, Path::new(""), &mut list)?;
        let mut seen = HashSet::new();
        for p in list {
            let k = key(&p)?;
            ensure!(
                !self.meta.removed.contains(&k) && seen.insert(k.clone()),
                "Unexpected restored file"
            );
            let e = self
                .entry(&k)
                .or_else(|| base.files.get(&k))
                .context("Untracked file")?;
            ensure!(
                matches(&root.join(&p), e)?,
                "Не совпадает восстановленный файл {}",
                p.display()
            );
        }
        ensure!(
            self.files.keys().all(|k| seen.contains(k))
                && base
                    .files
                    .keys()
                    .all(|k| self.meta.removed.contains(k) || seen.contains(k)),
            "Incomplete session restore"
        );
        Ok(())
    }
}

fn existing(archive: &Path) -> Result<Option<(reader::Reader, Snapshot)>> {
    let dir = directory(archive);
    if !dir.try_exists()? {
        return Ok(None);
    }
    plain(&dir)?;
    ensure!(
        !dir.join(PENDING).try_exists()?,
        "Незавершённый сеанс. Проверьте {}",
        dir.display()
    );
    let path = dir.join(DELTA);
    if !path.try_exists()? {
        return Ok(None);
    }
    let base = reader::Reader::open(archive)?;
    let overlay = Snapshot::open(&path, &base.key())?;
    Ok(Some((base, overlay)))
}
/// Only called on a fresh unpack into a private destination. Re-check the
/// entire base before replacing anything and verify the merged view afterwards.
pub fn restore_changes(archive: &Path, target: &Path) -> Result<bool> {
    let Some((base, overlay)) = existing(archive)? else {
        return Ok(false);
    };
    vfs::matches_install(&base, target)?;
    for (name, e) in &base.files {
        if overlay.hidden(name) {
            fs::remove_file(target.join(&e.name))?;
        }
    }
    overlay.materialize(target)?;
    overlay.verify(&base, target)?;
    Ok(true)
}
pub fn verify_changes(archive: &Path, target: &Path) -> Result<()> {
    let (base, overlay) = existing(archive)?.context("Missing session archive")?;
    overlay.verify(&base, target)
}

/// Exclusive writer. A pending marker survives a provider crash, so the next
/// launch cannot silently overwrite the last working copy.
pub(super) struct Session {
    base: String,
    dir: PathBuf,
    lock: Option<File>,
    prior: Option<Snapshot>,
}
impl Session {
    pub fn open(path: &Path, base: String) -> Result<Self> {
        let dir = directory(path);
        if !dir.try_exists()? {
            fs::create_dir(&dir)?;
        }
        plain(&dir)?;
        let lock = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir.join("lock"))
            .context("Архив занят другим сеансом")?;
        let path = dir.join(DELTA);
        ensure!(
            !dir.join(PENDING).try_exists()?,
            "Проверьте незавершённый сеанс в {}",
            dir.display()
        );
        let prior = if path.try_exists()? {
            Some(Snapshot::open(&path, &base)?)
        } else {
            None
        };
        Ok(Self {
            base,
            dir,
            lock: Some(lock),
            prior,
        })
    }
    pub fn hidden(&self, name: &str) -> bool {
        self.prior
            .as_ref()
            .is_some_and(|s| s.hidden(&name.to_lowercase()))
    }
    pub fn start(&self, root: &Path) -> Result<()> {
        if let Some(s) = &self.prior {
            s.materialize(root)?;
        }
        let mut file = File::create_new(self.dir.join(PENDING))?;
        writeln!(
            file,
            "Working files: {}\nBase index: {}",
            root.display(),
            self.base
        )?;
        file.sync_all()?;
        Ok(())
    }
    pub fn commit(
        &mut self,
        root: &Path,
        entries: &[(String, u64)],
        untouched: impl Fn(&Path, &str) -> Result<bool>,
        healthy: impl Fn() -> bool,
    ) -> Result<usize> {
        ensure!(
            healthy(),
            "Не удалось прочитать данные игры. Сохранена предыдущая версия."
        );
        let mut removed = entries
            .iter()
            .map(|(n, _)| n.to_lowercase())
            .collect::<BTreeSet<_>>();
        let mut stack = vec![PathBuf::new()];
        let mut files = Vec::new();
        let mut same = self.prior.is_some();
        while let Some(dir) = stack.pop() {
            // The Windows sync root itself is a Cloud Files reparse point.
            // Only descend into ordinary subdirectories.
            if !dir.as_os_str().is_empty() {
                plain(&root.join(&dir))?;
            }
            for item in fs::read_dir(root.join(&dir))? {
                let item = item?;
                let rel = dir.join(item.file_name());
                let name = key(&rel)?;
                let p = item.path();
                let meta = p.symlink_metadata()?;
                if meta.is_dir() {
                    plain(&p)?;
                    stack.push(rel);
                    continue;
                }
                let known = removed.remove(&name);
                let clean = untouched(&p, &name)?;
                if known && clean {
                    continue;
                }
                if same {
                    same = match self.prior.as_ref().and_then(|s| s.entry(&name)) {
                        Some(e) => matches(&p, e)?,
                        None => false,
                    };
                }
                files.push((rel, meta.len()));
            }
        }
        let written = files.len();
        let count = written + removed.len();
        if same
            && self
                .prior
                .as_ref()
                .is_some_and(|s| s.files.len() == written && s.meta.removed == removed)
        {
            return Ok(0);
        }
        if count != 0 || self.prior.is_some() {
            let work = tempfile::Builder::new()
                .prefix("writing-")
                .tempdir_in(&self.dir)?;
            let tree = work.path().join("input");
            fs::create_dir(&tree)?;
            for (rel, size) in files {
                let p = root.join(&rel);
                let mut src = File::options()
                    .read(true)
                    .share_mode(FILE_SHARE_READ)
                    .open(&p)?;
                let dst = tree.join("data").join(&rel);
                fs::create_dir_all(dst.parent().unwrap())?;
                let mut out = File::create_new(dst)?;
                ensure!(
                    std::io::copy(&mut src, &mut out)? == size,
                    "Session file changed"
                );
            }
            let header = Header {
                revision: 1,
                base: self.base.clone(),
                removed,
            };
            fs::write(tree.join(HEADER), serde_json::to_vec(&header)?)?;
            let candidate = work.path().join(DELTA);
            pack_inner(&tree, &candidate, true)?;
            {
                let checked = Snapshot::open(&candidate, &self.base)?;
                vfs::matches_install(&checked.reader, &tree)?;
                ensure!(checked.files.len() == written, "Missing saved files");
            }
            ensure!(
                healthy(),
                "Не удалось прочитать данные игры. Сохранена предыдущая версия."
            );
            self.prior.take();
            fs::rename(&candidate, self.dir.join(DELTA))?;
            self.prior = Some(Snapshot::open(&self.dir.join(DELTA), &self.base)?);
        }
        Ok(count)
    }
    pub fn complete(&self) -> Result<()> {
        fs::remove_file(self.dir.join(PENDING))?;
        Ok(())
    }
    pub fn verified(&self, p: &Path, name: &str) -> bool {
        self.prior
            .as_ref()
            .and_then(|s| s.entry(&name.to_lowercase()))
            .is_some_and(|entry| matches(p, entry).unwrap_or(false))
    }
    pub fn recorded(&self) -> impl Iterator<Item = &str> {
        self.prior
            .iter()
            .flat_map(|s| s.files.values())
            .filter_map(|s| s.strip_prefix("data\\"))
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        drop(self.lock.take());
        let _ = fs::remove_file(self.dir.join("lock"));
        let _ = fs::remove_dir(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn error_or_interruption_keeps_last_verified_save() -> Result<()> {
        let t = tempfile::tempdir()?;
        let base = t.path().join("game.gva");
        let root = t.path().join("view");
        fs::create_dir(&root)?;
        let key = "index".to_owned();
        let mut s = Session::open(&base, key.clone())?;
        assert!(Session::open(&base, key.clone()).is_err());
        s.start(&root)?;
        let slot = root.join("slot.sav");
        fs::write(&slot, b"original progress")?;
        s.commit(&root, &[], |_, _| Ok(false), || true)?;
        s.complete()?;
        drop(s);
        assert!(Session::open(&base, "wrong index".into()).is_err());
        let last = directory(&base).join(DELTA);
        let verified = fs::read(&last)?;
        fs::remove_file(&slot)?;
        let mut s = Session::open(&base, key.clone())?;
        s.start(&root)?;
        assert_eq!(fs::read(&slot)?, b"original progress");
        fs::write(&slot, b"new progress")?;
        let healthy = std::cell::Cell::new(true);
        assert!(
            s.commit(&root, &[], |_, _| Ok(false), || healthy.replace(false))
                .is_err()
        );
        drop(s);
        assert!(Session::open(&base, key).is_err());
        assert_eq!(verified, fs::read(&last)?);
        assert_eq!(fs::read(&slot)?, b"new progress");
        assert!(directory(&base).join(PENDING).is_file());
        Ok(())
    }
}
