//! Match an explicitly launched shortcut with the subsequent game, including
//! launches delegated to a client which was already running.
use crate::{
    library::{self, Game},
    wide,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Diagnostics::ToolHelp::*, Threading::*},
    UI::{Shell::*, WindowsAndMessaging::*},
};

#[derive(Default, Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Link {
    pub opened: usize,
    pub scan: Option<crate::discovery::Summary>,
    pub download: crate::discovery::Download,
    pub shortcut: PathBuf,
    pub target: PathBuf,
    pub linked: Option<PathBuf>,
    pub pending: Option<PathBuf>,
    pub folders: Vec<PathBuf>,
    pub evidence: String,
    pub trace_note: String,
}
pub fn resolve(path: &Path) -> Result<PathBuf> {
    ensure!(
        path.is_absolute() && path.is_file(),
        "Файл запуска недоступен"
    );
    let target = if path
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("lnk"))
    {
        let ps = PathBuf::from(std::env::var_os("SystemRoot").context("Windows")?)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let o=Command::new(ps).creation_flags(CREATE_NO_WINDOW)
            .env("GAMECOMPRESS_LINK",path)
            .args(["-NoProfile","-NonInteractive","-Command",r#"[Console]::OutputEncoding=[Text.Encoding]::UTF8; $s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:GAMECOMPRESS_LINK); [Console]::Write($s.TargetPath)"#]).output()?;
        ensure!(o.status.success(), "Не удалось прочитать ярлык");
        PathBuf::from(
            String::from_utf8(o.stdout)?
                .trim_start_matches('\u{feff}')
                .trim(),
        )
    } else {
        path.to_path_buf()
    };
    ensure!(
        target.is_absolute()
            && target.is_file()
            && target
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("exe")),
        "Нужен ярлык приложения Windows или EXE"
    );
    Ok(target)
}
pub fn add(path: PathBuf) -> Result<Game> {
    let target = resolve(&path)?;
    let root = target.parent().context("Нет папки")?.to_owned();
    ensure!(
        root.parent().is_some(),
        "Выберите приложение в отдельной папке"
    );
    Ok(Game {
        root,
        name: path
            .file_stem()
            .context("Имя файла")?
            .to_string_lossy()
            .to_string(),
        source: "Лаунчер".into(),
        link: Some(Link {
            shortcut: path,
            target,
            ..Default::default()
        }),
        ..Default::default()
    })
}
fn snapshot() -> Result<HashMap<u32, u32>> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        ensure!(
            snap != INVALID_HANDLE_VALUE,
            "Не удалось получить список процессов"
        );
        let mut pe = PROCESSENTRY32W::default();
        pe.dwSize = size_of_val(&pe) as u32;
        let mut ok = Process32FirstW(snap, &mut pe);
        let mut map = HashMap::new();
        while ok != 0 {
            map.insert(pe.th32ProcessID, pe.th32ParentProcessID);
            ok = Process32NextW(snap, &mut pe)
        }
        CloseHandle(snap);
        ensure!(!map.is_empty(), "Пустой список процессов");
        Ok(map)
    }
}
const WINDOW: Duration = Duration::from_secs(300);
pub struct Session {
    pub resource_watch: Option<crate::resources::Watch>,
    pub observed: crate::discovery::Observation,
    pub owner: PathBuf,
    started: Instant,
    old: HashSet<u32>,
    pub family: HashSet<u32>,
    pub candidate: Option<PathBuf>,
    pub direct: bool,
    last: Option<u32>,
    pub root_pid: u32,
    pub game: Option<(u32, PathBuf)>,
    pub exited: bool,
    cache: HashMap<u32, Option<PathBuf>>,
    probes: Vec<Probe>,
    tried: HashSet<u32>,
    lookup_done: bool,
    ignored: HashSet<PathBuf>,
}
impl Session {
    pub fn start(h: HWND, link: &Link) -> Result<Self> {
        let watch = crate::resources::Watch::new(link);
        let observed = crate::discovery::Observation::new(link);
        ensure!(
            resolve(&link.shortcut)? == link.target,
            "Цель ярлыка изменилась. Добавьте его заново."
        );
        let old = snapshot()?.into_keys().collect();
        let file = wide(&link.shortcut);
        let mut ex = SHELLEXECUTEINFOW::default();
        ex.cbSize = size_of_val(&ex) as u32;
        ex.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
        ex.hwnd = h;
        ex.lpFile = file.as_ptr();
        ex.nShow = SW_SHOWNORMAL;
        let id = unsafe {
            ensure!(
                ShellExecuteExW(&mut ex) != 0,
                "Не удалось открыть выбранное приложение"
            );
            if ex.hProcess.is_null() {
                0
            } else {
                let pid = GetProcessId(ex.hProcess);
                CloseHandle(ex.hProcess);
                pid
            }
        };
        let mut session = Self::new(link, id, old);
        session.resource_watch = Some(watch);
        session.observed = observed;
        Ok(session)
    }
    fn new(link: &Link, id: u32, old: HashSet<u32>) -> Self {
        Self {
            resource_watch: None,
            observed: Default::default(),
            owner: link.shortcut.clone(),
            started: Instant::now(),
            old,
            family: if id > 0 {
                HashSet::from([id])
            } else {
                HashSet::new()
            },
            candidate: None,
            direct: false,
            last: None,
            root_pid: id,
            game: None,
            exited: false,
            cache: HashMap::new(),
            probes: vec![],
            tried: HashSet::new(),
            lookup_done: false,
            ignored: HashSet::new(),
        }
    }
    fn renew_search(&mut self, now: Instant) {
        if self.game.is_none() && !self.exited {
            self.started = now;
        }
    }
    fn expires(&self) -> bool {
        self.started.elapsed() >= WINDOW
    }
    pub fn left(&self) -> u64 {
        WINDOW.saturating_sub(self.started.elapsed()).as_secs()
    }
}

fn same(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}
fn eligible(p: &Path, link: &Link) -> bool {
    let name = p
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    !same(p, &link.target)
        && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        && !std::env::var_os("SystemRoot").is_some_and(|r| library::under(p, Path::new(&r)))
        && ![
            "launcher",
            "helper",
            "crash",
            "reporter",
            "updater",
            "webview",
            "overlay",
            "service",
            "anticheat",
            "battleye",
            "bootstrap",
            "unins",
            "setup",
        ]
        .iter()
        .any(|d| name.contains(d))
        && !matches!(
            name.as_str(),
            "steam.exe"
                | "playgtav.exe"
                | "socialclub.exe"
                | "gamecompress.exe"
                | "gamevault.exe"
                | "presentmon.exe"
                | "explorer.exe"
        )
}
fn follow(family: &mut HashSet<u32>, tree: &HashMap<u32, u32>, old: &HashSet<u32>) {
    loop {
        let n = family.len();
        for (&id, parent) in tree {
            if !old.contains(&id) && family.contains(parent) {
                family.insert(id);
            }
        }
        if n == family.len() {
            break;
        }
    }
    family.retain(|id| tree.contains_key(id));
}
impl Session {
    pub fn disable(&mut self) {
        self.probes.clear();
        self.tried.clear();
    }
    pub fn begin(&mut self, l: &mut Link) {
        if self.observed.helper.is_some() {
            return;
        }
        self.collect(l, true)
    }
    pub fn dismiss(&mut self) {
        if let Some(p) = self.candidate.take() {
            self.ignored.insert(p);
        }
    }
    fn select(&mut self, link: &Link, games: &[Game], foreground: u32) -> Option<(u32, PathBuf)> {
        if self.expires() {
            return None;
        }
        let prev = self.last.replace(foreground);
        let mut best = None;
        let mut rank = 0;
        for (&pid, path) in &self.cache {
            let Some(p) = path else { continue };
            if self.old.contains(&pid) || self.ignored.contains(p) || !eligible(p, link) {
                continue;
            }
            let trusted = link.linked.as_ref().is_some_and(|q| same(q, p));
            let known = games.iter().any(|g| {
                g.link.is_none() && g.workshop_owner.is_none() && library::under(p, &g.root)
            });
            let focus = pid == foreground && prev == Some(pid);
            if !trusted && !known && !focus {
                continue;
            }
            let direct = self.family.contains(&pid);
            let score = 16 * trusted as u8
                + 8 * known as u8
                + 4 * focus as u8
                + 2 * direct as u8
                + (pid == foreground) as u8;
            if score > rank || (score == rank && self.candidate.as_ref() == Some(p)) {
                rank = score;
                best = Some((pid, p.clone()))
            }
        }
        best
    }
    pub fn end(&mut self, l: &mut Link) {
        self.drain(l);
        self.disable();
    }
    fn collect(&mut self, l: &mut Link, watch: bool) {
        if self.observed.helper.is_some() {
            l.trace_note = format!(
                "ETW · открыто контейнеров и файлов метаданных: {}",
                l.opened
            );
            return;
        }
        if !watch {
            self.probes.clear();
            self.tried.clear();
            return;
        }
        let game = self.game.as_ref().map(|(pid, p)| (*pid, p.clone()));
        let mut wanted = vec![];
        if self.root_pid != 0 && library::image(self.root_pid).is_some_and(|p| same(&p, &l.target))
        {
            wanted.push(self.root_pid)
        }
        if let Some((id, _)) = game {
            wanted.push(id)
        }
        self.drain(l);
        self.probes.retain(|v| wanted.contains(&v.pid));
        for pid in wanted {
            if self.tried.insert(pid) {
                if let Some(probe) = Probe::start(pid) {
                    self.probes.push(probe)
                }
            }
        }
        if !self.tried.is_empty() {
            l.trace_note = if self.probes.is_empty() {
                "Только процессы · файловые события ETW недоступны".into()
            } else {
                "Собираем папки ресурсов через ETW".into()
            }
        }
    }
    fn drain(&mut self, l: &mut Link) {
        for probe in &self.probes {
            if let Ok(mut v) = probe.folders.lock() {
                for p in v.drain() {
                    if l.folders.len() < 128 && !l.folders.contains(&p) {
                        l.folders.push(p)
                    }
                }
            }
        }
    }
    fn resume_launcher(&mut self, link: &Link, tree: &HashMap<u32, u32>) {
        if self.root_pid != 0 && tree.contains_key(&self.root_pid) {
            return;
        }
        // Check already inspected new processes on every poll. Only the initial
        // single-instance handoff needs to look through pre-existing processes.
        let mut found = self.cache.iter().find_map(|(&pid, image)| {
            image
                .as_ref()
                .filter(|p| same(p, &link.target))
                .map(|_| pid)
        });
        if found.is_none() && !self.lookup_done {
            self.lookup_done = true;
            found = self
                .old
                .iter()
                .copied()
                .find(|id| library::image(*id).is_some_and(|p| same(&p, &link.target)));
        }
        self.root_pid = found.unwrap_or(0);
        if let Some(pid) = found {
            self.family.insert(pid);
            follow(&mut self.family, tree, &self.old);
            self.renew_search(Instant::now());
        }
    }
    pub fn poll(&mut self, link: &mut Link, games: &[Game], watch: bool, fg: u32) -> Result<bool> {
        let before = (link.download.total, link.download.done);
        self.observed.update(link, &self.family);
        let changed = before != (link.download.total, link.download.done);
        if let Some(w) = &mut self.resource_watch {
            w.poll(link, &self.family, self.exited, changed);
            if w.updating {
                self.renew_search(Instant::now());
            }
        }
        if self.exited {
            return Ok(false);
        }
        if let Some((pid, p)) = &self.game {
            if !library::image(*pid).is_some_and(|img| same(&img, p)) {
                if snapshot()?.contains_key(pid) {
                    // A temporarily inaccessible game is not a confirmed exit.
                    return Ok(true);
                }
                self.end(link);
                self.game = None;
                self.exited = true;
                link.evidence = "Игра закрыта · связь сохранена".into();
                return Ok(false);
            }
            self.collect(link, watch);
            return Ok(true);
        }
        let tree = snapshot()?;
        follow(&mut self.family, &tree, &self.old);
        self.old.retain(|id| tree.contains_key(id));
        self.cache.retain(|id, _| tree.contains_key(id));
        for &pid in tree.keys() {
            if self.old.contains(&pid) || pid == std::process::id() {
                continue;
            }
            if self.cache.get(&pid).is_none_or(Option::is_none) || pid == fg {
                self.cache.insert(pid, library::image(pid));
            }
        }
        self.resume_launcher(link, &tree);
        if self.expires() {
            self.end(link);
            if link.pending.is_none() {
                link.evidence = "За 5 минут подходящая игра не найдена".into()
            }
            return Ok(false);
        }
        if let Some((pid, p)) = self.select(link, games, fg) {
            self.direct = self.family.contains(&pid);
            if link.linked.as_ref().is_some_and(|q| same(q, &p)) {
                self.game = Some((pid, p));
                link.pending = None;
                self.candidate = None;
                link.evidence = "Распознана ранее подтверждённая игра".into();
            } else if self.candidate.as_ref() != Some(&p) {
                self.candidate = Some(p.clone());
                link.pending = Some(p);
                link.evidence = if self.direct {
                    "Запуск через дочерний процесс · проверьте игру"
                } else {
                    "Совпадение по времени · проверьте игру"
                }
                .into()
            }
        }
        self.collect(link, watch);
        Ok(true)
    }
}

use ferrisetw::{
    EventRecord, GUID, SchemaLocator,
    parser::Parser,
    provider::{EventFilter, Provider},
    trace::UserTrace,
};
use std::sync::{Arc, Mutex};
struct Probe {
    pid: u32,
    folders: Arc<Mutex<HashSet<PathBuf>>>,
    trace: Option<UserTrace>,
}
impl Drop for Probe {
    fn drop(&mut self) {
        if let Some(t) = self.trace.take() {
            let _ = t.stop();
        }
    }
}
impl Probe {
    fn start(pid: u32) -> Option<Self> {
        use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
        let mut drives = vec![];
        for d in 'A'..='Z' {
            let letter = format!("{d}:");
            let mut buf = [0; 512];
            if unsafe { QueryDosDeviceW(wide(&letter).as_ptr(), buf.as_mut_ptr(), 512) } > 0 {
                let n = buf.iter().position(|v| *v == 0)?;
                drives.push((
                    String::from_utf16_lossy(&buf[..n]).to_lowercase() + r"\",
                    letter,
                ))
            }
        }
        let folders = Arc::new(Mutex::new(HashSet::new()));
        let out = folders.clone();
        let provider = Provider::by_guid(GUID::from_u128(0xedd08927_9cc4_4e65_b970_c2560fb5c289))
            .any(0xa0)
            .add_filter(EventFilter::ByProcessIds(vec![pid]))
            .add_filter(EventFilter::ByEventIds(vec![12]))
            .add_callback(move |ev: &EventRecord, schemas: &SchemaLocator| {
                if ev.process_id() != pid || ev.event_id() != 12 {
                    return;
                }
                let Ok(schema) = schemas.event_schema(ev) else {
                    return;
                };
                let Ok(file) = Parser::create(ev, &schema).try_parse::<String>("FileName") else {
                    return;
                };
                let file = file.trim_end_matches('\0');
                if !crate::assets::asset(Path::new(file)) {
                    return;
                }
                let folded = file.to_lowercase();
                let Some((prefix, drive)) = drives.iter().find(|(k, _)| folded.starts_with(k))
                else {
                    return;
                };
                let Some(rest) = file.get(prefix.len() - 1..) else {
                    return;
                };
                let path = PathBuf::from(format!("{}{}", drive, rest));
                if let Some(dir) = path.parent().filter(|d| d.parent().is_some()) {
                    if let Ok(mut ids) = out.lock() {
                        if ids.len() < 128 {
                            ids.insert(dir.to_path_buf());
                        }
                    }
                }
            })
            .build();
        let trace = UserTrace::new()
            .named(format!("GameCompress_Assets_{}_{pid}", std::process::id()))
            .stop_if_exist(false)
            .enable(provider)
            .start_and_process()
            .ok()?;
        Some(Self {
            pid,
            folders,
            trace: Some(trace),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn link() -> Link {
        Link {
            target: r"D:\Tools\Client.exe".into(),
            shortcut: r"D:\Shortcuts\Entry.lnk".into(),
            ..Default::default()
        }
    }
    #[test]
    fn delayed_handoff_via_running_client() {
        let mut l = link();
        let mut s = Session::new(&l, 25, HashSet::from([9, 10]));
        s.started = Instant::now() - Duration::from_secs(247);
        let game = Game {
            root: r"D:\Library\Sim".into(),
            ..Default::default()
        };
        let p = PathBuf::from(r"D:\Library\Sim\sim.exe");
        let tree = HashMap::from([(9, 1), (10, 9), (26, 9)]);
        follow(&mut s.family, &tree, &s.old);
        assert!(!s.family.contains(&26));
        s.cache.insert(10, Some(p.clone()));
        assert!(s.select(&l, &[], 10).is_none());
        s.cache.insert(26, Some(p.clone()));
        assert_eq!(s.select(&l, &[game], 0), Some((26, p.clone())));
        assert!(l.linked.is_none());
        l.linked = Some(p.clone());
        assert_eq!(s.select(&l, &[], 0), Some((26, p)));
        s.started = Instant::now() - Duration::from_secs(301);
        assert!(s.select(&l, &[], 26).is_none());
    }
    #[test]
    fn restart_after_update_renews_handoff_to_existing_client() {
        let mut l = link();
        let game_path = PathBuf::from(r"D:\Games\Sim\sim.exe");
        l.linked = Some(game_path.clone());
        let mut s = Session::new(&l, 10, HashSet::from([9]));
        s.lookup_done = true;
        s.started = Instant::now() - Duration::from_secs(301);
        let mut tree = HashMap::from([(9, 1)]);
        s.resume_launcher(&l, &tree);
        assert!(s.expires() && !s.exited);
        // The launcher restarted under a new PID after the initial search.
        tree.extend([(11, 1), (12, 11)]);
        s.cache.insert(11, Some(l.target.clone()));
        s.resume_launcher(&l, &tree);
        assert_eq!(s.root_pid, 11);
        assert!(s.family.contains(&12) && !s.expires());
        let started = s.started;
        s.resume_launcher(&l, &tree);
        assert_eq!(s.started, started);
        s.cache.insert(12, Some(r"D:\Client\Launcher.exe".into()));
        assert!(s.select(&l, &[], 12).is_none());
        assert!(s.select(&l, &[], 12).is_none());
        // An existing client starts the game outside of the original process tree.
        s.cache.insert(13, Some(game_path.clone()));
        assert_eq!(s.select(&l, &[], 0), Some((13, game_path)));
        assert!(!s.family.contains(&13));
    }

    #[test]
    fn update_progress_extends_search_but_does_not_reopen_closed_session() {
        let l = link();
        let mut s = Session::new(&l, 0, HashSet::new());
        let t = Instant::now();
        s.started = t - Duration::from_secs(370);
        assert!(s.expires());
        s.renew_search(t - Duration::from_secs(245));
        assert!(!s.expires());
        let last = s.started;
        s.exited = true;
        s.renew_search(t);
        assert_eq!(s.started, last);
    }

    #[test]
    fn indirect_chain_and_ambiguous_window() {
        let l = link();
        let mut s = Session::new(&l, 25, HashSet::new());
        follow(
            &mut s.family,
            &HashMap::from([(26, 25), (27, 26), (28, 27)]),
            &s.old,
        );
        assert!(s.family.contains(&28));
        s.cache.insert(27, Some(r"D:\Client\launcher.exe".into()));
        assert!(s.select(&l, &[], 27).is_none());
        assert!(s.select(&l, &[], 27).is_none());
        let p = PathBuf::from(r"D:\Other\sample.exe");
        s.cache.insert(28, Some(p.clone()));
        assert!(s.select(&l, &[], 28).is_none());
        assert_eq!(s.select(&l, &[], 28), Some((28, p.clone())));
        s.candidate = Some(p);
        s.dismiss();
        assert!(s.select(&l, &[], 28).is_none());
    }
    #[test]
    fn separate_profiles_and_assets() {
        let game = Game {
            root: r"D:\Tools".into(),
            ..Default::default()
        };
        let mut shortcut = game.clone();
        shortcut.link = Some(link());
        assert_ne!(game.key(), shortcut.key());
        assert!(crate::assets::asset(Path::new("x.PaK")));
        assert!(!crate::assets::asset(Path::new("accounts.json")));
    }
}
