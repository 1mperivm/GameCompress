//! Opt-in offline storage for data containers of a launcher. Never mount a
//! virtual game directory or change an executable, profile, service or mod.
use crate::{
    chain::Link,
    engine,
    library::{self, Game},
    storage::{digest, dispose, lock_file, locked, plain, vault},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime},
};

#[derive(Serialize, Deserialize, Clone)]
struct Item {
    name: String,
    hash: String,
    bytes: u64,
    modified: SystemTime,
}
#[derive(Serialize, Deserialize, Clone)]
struct State {
    target: PathBuf,
    root: PathBuf,
    hash: String,
    stamp: String,
    size: u64,
    items: Vec<Item>,
    unpacked: bool,
}
fn folder(g: &Game) -> PathBuf {
    g.file("resources")
}
fn record(g: &Game) -> PathBuf {
    folder(g).join("active.json")
}
pub fn active(g: &Game) -> bool {
    g.link.is_some() && record(g).is_file()
}
fn valid(name: &str) -> bool {
    name.len() <= 240
        && name.len() > 9
        && name.ends_with(".resource")
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
        && !name.starts_with('.')
        && !name.contains("..")
}
fn state(g: &Game) -> Result<State> {
    let p = record(g);
    plain(&folder(g))?;
    plain(&p)?;
    let s: State = serde_json::from_slice(&fs::read(p)?)?;
    ensure!(
        g.link.as_ref().is_some_and(|l| l.target == s.target)
            && s.hash.len() == 64
            && s.hash.bytes().all(|v| v.is_ascii_hexdigit())
            && !s.items.is_empty()
            && s.items.iter().all(|i| valid(&i.name)),
        "Некорректная запись ресурсов. Сохраните GVA и проверьте профиль."
    );
    Ok(s)
}
pub fn summary(g: &Game) -> Option<String> {
    let s = state(g).ok()?;
    Some(if s.unpacked {
        "Файлы на месте · сжатие после выхода".into()
    } else {
        format!(
            "GVA · {} файлов · экономия {}",
            s.items.len(),
            engine::bytes(
                s.items
                    .iter()
                    .map(|v| v.bytes)
                    .sum::<u64>()
                    .saturating_sub(s.size)
            )
        )
    })
}
fn archive(g: &Game, s: &State) -> PathBuf {
    folder(g).join(format!("{}.gva", s.hash))
}
fn pin(g: &Game, s: &State) -> Result<File> {
    let mut f = locked(&archive(g, s))?;
    ensure!(
        f.metadata()?.len() == s.size && digest(&mut f)? == s.hash,
        "Повреждён GVA. Автоматический запуск остановлен."
    );
    Ok(f)
}
fn retire_archive(g: &Game, s: &State) -> Result<()> {
    let mut f = lock_file(&archive(g, s), &folder(g).canonicalize()?)?;
    ensure!(
        digest(&mut f)? == s.hash,
        "Старый архив изменился. Он оставлен на диске."
    );
    dispose(&f)
}
fn root_ok(root: &Path) -> Result<()> {
    ensure!(
        root.is_absolute()
            && root.parent().and_then(Path::parent).is_some()
            && root.is_dir()
            && !root
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir)),
        "Выберите папку, где непосредственно лежат .resource"
    );
    for p in root.ancestors() {
        plain(p)?;
    }
    Ok(())
}
fn scan(root: &Path) -> Result<String> {
    root_ok(root)?;
    let mut all = vec![];
    for e in fs::read_dir(root)? {
        let e = e?;
        let p = e.path();
        plain(&p)?;
        let name = e.file_name().to_string_lossy().to_string();
        ensure!(
            !e.file_type()?.is_dir()
                && !p.extension().is_some_and(|v| [
                    "exe", "dll", "sys", "sav", "save", "bat", "msi"
                ]
                .iter()
                .any(|x| v.eq_ignore_ascii_case(x))),
            "Выберите отдельный каталог .resource без программ и подпапок"
        );
        if valid(&name) {
            let m = e.metadata()?;
            all.push((name, m.len(), m.last_write_time()));
        }
    }
    ensure!(
        !all.is_empty(),
        "В выбранном каталоге нет подходящих .resource"
    );
    all.sort_unstable();
    Ok(blake3::hash(&serde_json::to_vec(&all)?)
        .to_hex()
        .to_string())
}
fn candidates(root: &Path, tmp: &Path, g: &Game) -> Result<Vec<String>> {
    let csv = tmp.join("samples.csv");
    vault("survey", root, &csv, g)?;
    let mut input = csv::ReaderBuilder::new().delimiter(b';').from_path(csv)?;
    let mut names = vec![];
    for r in input.records() {
        let r = r?;
        if r.get(5) != Some("test_full_copy") {
            continue;
        }
        let n = r[0]
            .strip_prefix(".\\")
            .context("Некорректная строка анализа")?;
        if valid(n) {
            names.push(n.to_owned());
        }
    }
    ensure!(
        !names.is_empty(),
        "По выборке нет подходящих файлов · исходники оставлены на месте"
    );
    Ok(names)
}
fn check(g: &Game, stop: &AtomicBool) -> Result<()> {
    ensure!(!stop.load(Ordering::Relaxed), "Операция отменена");
    let l = g.link.as_ref().context("Выберите ярлык")?;
    ensure!(
        !busy(l),
        "Закройте лаунчер, игру и дождитесь завершения обновлений"
    );
    Ok(())
}
fn hash_files(root: &Path, items: &[Item]) -> Result<Vec<File>> {
    let base = root.canonicalize()?;
    let mut files = vec![];
    for item in items {
        let p = root.join(&item.name);
        let mut f = lock_file(&p, &base)?;
        ensure!(
            f.metadata()?.len() == item.bytes && digest(&mut f)? == item.hash,
            "Ресурс изменился. Данные сохранены."
        );
        files.push(f);
    }
    Ok(files)
}
pub fn store(g: &Game, stop: &AtomicBool, notify: &dyn Fn(String)) -> Result<String> {
    check(g, stop)?;
    let link = g.link.as_ref().unwrap();
    let old = if active(g) { Some(state(g)?) } else { None };
    ensure!(old.as_ref().is_none_or(|o| o.unpacked), "Ресурсы уже в GVA");
    let root = old
        .as_ref()
        .map(|s| &s.root)
        .or_else(|| link.folders.first())
        .context("Выберите папку ресурсов")?
        .clone();
    let stamp = scan(&root)?;
    let dir = folder(g);
    fs::create_dir_all(&dir)?;
    plain(&dir)?;
    ensure!(
        !library::under(&dir, &root) && !library::under(&link.target, &root),
        "Нужна отдельная папка ресурсов"
    );
    let tmp = tempfile::Builder::new()
        .prefix("sample-")
        .tempdir_in(&dir)?;
    let mut reused = false;
    let mut cached = None;
    if let Some(prev) = old.as_ref().filter(|s| s.stamp == stamp) {
        notify("Проверяем совпадение файлов с предыдущим архивом…".into());
        if let Ok(files) = hash_files(&root, &prev.items) {
            cached = Some((prev.clone(), files));
            reused = true;
        }
    }
    let (mut current, files) = if let Some(c) = cached {
        c
    } else {
        notify("Выбираем ресурсы по пробам сжатия…".into());
        let names = candidates(&root, tmp.path(), g)?;
        check(g, stop)?;
        let work = tmp.path().join("assets");
        fs::create_dir(&work)?;
        let mut items = vec![];
        for name in names {
            ensure!(!stop.load(Ordering::Relaxed), "Отменено");
            let path = root.join(&name);
            let mut f = locked(&path)?;
            let modified = f.metadata()?.modified()?;
            let copy = work.join(&name);
            let bytes = io::copy(&mut f, &mut File::create_new(&copy)?)?;
            let hash = digest(&mut locked(&copy)?)?;
            items.push(Item {
                name,
                hash,
                bytes,
                modified,
            });
        }
        check(g, stop)?;
        notify(format!(
            "Проверяем сжатие {} полных файлов в GameVault…",
            items.len()
        ));
        let mut dense = g.clone();
        dense.dense = true;
        let output = tmp.path().join("checked.gva");
        vault("pack", &work, &output, &dense)?;
        let size = output.metadata()?.len();
        let original = items.iter().map(|i| i.bytes).sum::<u64>();
        ensure!(
            size < original && original - size >= (original / 100).max(4096),
            "Архив не даёт достаточной экономии. Ресурсы на месте."
        );
        let s = State {
            root: root.clone(),
            target: link.target.clone(),
            hash: digest(&mut locked(&output)?)?,
            stamp: stamp.clone(),
            size,
            items,
            unpacked: false,
        };
        let files = hash_files(&root, &s.items)?;
        let dest = archive(g, &s);
        if !dest.try_exists()? {
            fs::hard_link(&output, &dest)?;
            fs::remove_file(output)?;
        }
        (s, files)
    };
    let _hold = pin(g, &current)?;
    if !reused {
        vault("verify", &archive(g, &current), &root, g)?;
    }
    ensure!(
        scan(&root)? == stamp,
        "Состав папки изменился, исходные файлы оставлены"
    );
    check(g, stop)?;
    current.unpacked = false;
    // Publish a complete restore list before the very first deletion. Recovery
    // accepts an interrupted mix of absent and byte-identical ordinary files.
    library::save(&record(g), &current)?;
    for f in files {
        dispose(&f).context("Упаковка прервана. Нажмите «Вернуть файлы».")?;
    }
    if let Some(prev) = old.filter(|o| o.hash != current.hash) {
        retire_archive(g, &prev)?;
    }
    let n = current.items.iter().map(|i| i.bytes).sum::<u64>();
    Ok(format!(
        "{} · {} файлов · {} → {}",
        if reused {
            "GVA использован повторно"
        } else {
            "Проверено"
        },
        current.items.len(),
        engine::bytes(n),
        engine::bytes(current.size)
    ))
}
pub fn restore(g: &Game, disable: bool, stop: &AtomicBool) -> Result<String> {
    check(g, stop)?;
    let mut s = state(g)?;
    root_ok(&s.root)?;
    let hold = pin(g, &s)?;
    if !s.unpacked {
        let tmp = tempfile::tempdir_in(folder(g))?;
        let extracted = tmp.path().join("checked");
        vault("unpack", &archive(g, &s), &extracted, g)?;
        check(g, stop)?;
        for i in &s.items {
            let target = s.root.join(&i.name);
            if target.try_exists()? {
                ensure!(
                    digest(&mut locked(&target)?)? == i.hash,
                    "Обнаружена другая версия {}. Она сохранена. Запуск остановлен, GVA доступен отдельно.",
                    i.name
                );
            }
            ensure!(
                digest(&mut locked(&extracted.join(&i.name))?)? == i.hash,
                "Ошибка сверки извлечённого файла"
            );
        }
        for i in &s.items {
            ensure!(
                !stop.load(Ordering::Relaxed),
                "Восстановление прервано. Повторите запуск."
            );
            let target = s.root.join(&i.name);
            if target.try_exists()? {
                continue;
            }
            let mut temp = tempfile::NamedTempFile::new_in(&s.root)?;
            io::copy(
                &mut File::open(extracted.join(&i.name))?,
                temp.as_file_mut(),
            )?;
            temp.as_file().set_modified(i.modified)?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(&target)?;
        }
        check(g, stop)?;
        for item in &s.items {
            ensure!(
                digest(&mut locked(&s.root.join(&item.name))?)? == item.hash,
                "Сверка записанных файлов не прошла"
            );
        }
        s.unpacked = true;
        library::save(&record(g), &s)?;
    }
    drop(hold);
    if disable {
        let matches = s.items.iter().all(|i| {
            locked(&s.root.join(&i.name))
                .and_then(|mut f| digest(&mut f))
                .is_ok_and(|hash| hash == i.hash)
        });
        fs::remove_file(record(g))?;
        if matches {
            retire_archive(g, &s)?;
        } else {
            return Ok(format!(
                "Автосжатие отключено. Изменённые файлы на месте, резервный GVA оставлен в {}",
                folder(g).display()
            ));
        }
    }
    Ok(format!("Ресурсы на месте · {} файлов", s.items.len()))
}

// Launcher hints are advisory. A path is never activated by a log entry.
pub(crate) fn launcher_data(target: &Path) -> Option<PathBuf> {
    let slug = target
        .file_stem()?
        .to_str()?
        .to_ascii_lowercase()
        .replace(' ', "-");
    if slug.is_empty()
        || !slug
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return None;
    }
    Some(PathBuf::from(std::env::var_os("APPDATA")?).join(slug))
}
fn from_log(text: &str) -> Option<PathBuf> {
    for line in text.lines().rev() {
        let Some(value) = line
            .trim()
            .strip_prefix("destRoot: '")
            .and_then(|v| v.strip_suffix("',"))
        else {
            continue;
        };
        for dest in value.rsplit(", ") {
            let root = PathBuf::from(dest.replace(r"\\", r"\"));
            if !root
                .to_string_lossy()
                .as_bytes()
                .get(1)
                .is_some_and(|&c| c == b':')
                || root_ok(&root).is_err()
            {
                continue;
            }
            if fs::read_dir(&root)
                .ok()?
                .take(5000)
                .flatten()
                .any(|e| valid(&e.file_name().to_string_lossy()))
            {
                return Some(root);
            }
        }
        break;
    }
    None
}
pub fn suggest(target: &Path) -> Option<PathBuf> {
    let path = launcher_data(target)?.join(r"logs\main.log");
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(2 * 1024 * 1024)))
        .ok()?;
    let mut data = Vec::new();
    f.take(2 * 1024 * 1024).read_to_end(&mut data).ok()?;
    from_log(&String::from_utf8_lossy(&data))
}
fn updater_info(l: &Link) -> Option<PathBuf> {
    let path = l.target.parent()?.join(r"resources\app-update.yml");
    let s = fs::read_to_string(path).ok()?;
    let n = s
        .lines()
        .find_map(|s| s.strip_prefix("updaterCacheDirName:"))?
        .trim();
    if n.is_empty()
        || !n
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    {
        return None;
    }
    Some(
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
            .join(n)
            .join(r"pending\update-info.json"),
    )
}
fn is_update_exe(s: &str) -> bool {
    let name = s.to_ascii_lowercase();
    name.ends_with(".exe")
        && ["update", "patcher", "setup", "installer"]
            .iter()
            .any(|p| name.contains(p))
}
fn flags(l: &Link, family: Option<&std::collections::HashSet<u32>>) -> (bool, bool) {
    use windows_sys::Win32::{Foundation::*, System::Diagnostics::ToolHelp::*};
    let mut running = false;
    let mut updater = false;
    let target = l.target.file_name().unwrap_or_default().to_string_lossy();
    let linked = l
        .linked
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|p| p.to_string_lossy());
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return (true, false);
        }
        let mut pe = PROCESSENTRY32W::default();
        pe.dwSize = size_of_val(&pe) as u32;
        let mut ok = Process32FirstW(snap, &mut pe);
        if ok == 0 {
            running = true;
        }
        while ok != 0 {
            let end = pe
                .szExeFile
                .iter()
                .position(|v| *v == 0)
                .unwrap_or(pe.szExeFile.len());
            let n = String::from_utf16_lossy(&pe.szExeFile[..end]).to_ascii_lowercase();
            let child = family.is_some_and(|ids| {
                ids.contains(&pe.th32ProcessID) || ids.contains(&pe.th32ParentProcessID)
            });
            let updating = is_update_exe(&n) && (child || n.contains("majestic"));
            updater |= updating;
            running |= updating
                || n.eq_ignore_ascii_case(&target)
                || linked.as_ref().is_some_and(|v| n.eq_ignore_ascii_case(v))
                || matches!(
                    n.as_str(),
                    "gta5.exe"
                        | "gta5_enhanced.exe"
                        | "playgtav.exe"
                        | "gta5_be.exe"
                        | "majestic-service.exe"
                        | "majestic-client.exe"
                );
            ok = Process32NextW(snap, &mut pe);
        }
        CloseHandle(snap);
    }
    (running, updater)
}
pub(crate) fn busy(l: &Link) -> bool {
    flags(l, None).0 || crate::protection::checker()
}
fn fingerprint(paths: &[PathBuf]) -> Vec<Option<(u64, u64)>> {
    paths
        .iter()
        .map(|p| p.metadata().ok().map(|m| (m.last_write_time(), m.len())))
        .collect()
}
pub struct Watch {
    paths: Vec<PathBuf>,
    seen: Vec<Option<(u64, u64)>>,
    idle: Option<Instant>,
    pub updating: bool,
    pub ready: bool,
}
impl Watch {
    pub fn new(l: &Link) -> Self {
        let mut paths = vec![l.target.clone()];
        paths.extend(updater_info(l));
        paths.extend(launcher_data(&l.target).map(|p| p.join("hashMap_v3.json")));
        paths.extend(l.folders.first().cloned());
        Self {
            seen: fingerprint(&paths),
            paths,
            idle: None,
            updating: false,
            ready: false,
        }
    }
    pub fn waiting(&self) -> bool {
        self.idle.is_some()
    }
    // Silence during a launcher handoff does not mean that the game exited.
    fn observe(&mut self, now: Instant, exited: bool, busy: bool, updater: bool, changed: bool) {
        self.updating = updater || changed;
        if !exited || busy || self.updating {
            self.idle = None;
        } else {
            self.idle.get_or_insert(now);
        }
        self.ready = self
            .idle
            .is_some_and(|start| now.saturating_duration_since(start) >= Duration::from_secs(30));
    }
    pub fn poll(
        &mut self,
        l: &Link,
        family: &std::collections::HashSet<u32>,
        exited: bool,
        download_changed: bool,
    ) {
        let now = fingerprint(&self.paths);
        let changed = self.seen != now;
        self.seen = now;
        let (running, update) = flags(l, Some(family));
        self.observe(
            Instant::now(),
            exited,
            running || (exited && crate::protection::checker()),
            update,
            changed || download_changed,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handoff_silence_never_counts_towards_repacking() {
        let mut w = Watch::new(&Link::default());
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        // A launcher update followed by several minutes in a second client.
        w.observe(at(0), false, true, true, false);
        w.observe(at(40), false, false, false, false);
        w.observe(at(299), false, false, false, false);
        assert!(!w.waiting() && !w.ready);
        w.observe(at(300), false, true, false, false);
        w.observe(at(900), true, false, false, false);
        assert!(w.waiting() && !w.ready);
        w.observe(at(925), true, false, false, true);
        assert!(!w.waiting());
        w.observe(at(930), true, false, false, false);
        w.observe(at(959), true, false, false, false);
        assert!(!w.ready);
        w.observe(at(960), true, false, false, false);
        assert!(w.ready);
        w.observe(at(961), true, true, false, false);
        assert!(!w.ready);
    }
}
