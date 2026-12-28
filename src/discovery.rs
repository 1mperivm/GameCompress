//! Observe an explicitly launched shortcut. Never read credentials or executable contents.
#[path = "recording.rs"]
pub(crate) mod recording;
use crate::{
    chain::{self, Link},
    library, resources,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct Download {
    pub total: u64,
    pub done: u64,
    pub files: u64,
    pub skipped: u64,
    pub needed: u64,
    pub cleaned: bool,
    #[serde(skip)]
    section: u8,
}
impl Download {
    pub fn pending(&self) -> bool {
        self.total > self.done
    }
    fn line(&mut self, line: &str) {
        let line = line.trim();
        if line.starts_with('[') {
            self.section = 0;
            if line.contains("(downloads)") && line.contains("download: run plan {") {
                *self = Self {
                    section: 1,
                    ..Default::default()
                };
            } else if line.contains("(downloads)") && line.contains("download: progress {") {
                self.section = 2;
            } else if line.contains("(game)") && line.contains("removed dlccache") {
                self.cleaned = true;
            }
            return;
        }
        if line == "}" {
            self.section = 0;
            return;
        }
        let Some((key, value)) = line.split_once(':') else {
            return;
        };
        let Ok(n) = value.trim().trim_end_matches(',').parse::<u64>() else {
            return;
        };
        match (self.section, key) {
            (1, "totalFiles") => self.files = n,
            (1, "skipped") => self.skipped = n,
            (1, "toDownload") => self.needed = n,
            (1, "targetBytes") | (2, "totalBytes") => self.total = n,
            (2, "doneBytes") => self.done = n,
            _ => {}
        }
    }
}
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct Summary {
    pub count: u64,
    pub bytes: u64,
    pub roots: Vec<PathBuf>,
    pub errors: u64,
}
pub fn candidate(l: &Link) -> bool {
    !l.download.pending()
        && l.scan.as_ref().is_some_and(|s| {
            s.errors == 0 && s.count > 0 && l.folders.first().is_some_and(|p| s.roots.contains(p))
        })
}
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;

#[derive(Default)]
pub struct Observation {
    pub helper: Option<Helper>,
    opened: HashSet<PathBuf>,
    pub download: Download,
    queued: usize,
    results: Option<std::sync::mpsc::Receiver<Summary>>,
    dirty: bool,
    log: Option<PathBuf>,
    offset: u64,
    next: Option<Instant>,
    pub launched: bool,
    pub processes: BTreeMap<u32, String>,
    pub signals: HashSet<String>,
    pub roots: BTreeMap<PathBuf, String>,
}
pub(crate) fn names() -> Vec<(u32, u32, String)> {
    let mut list = vec![];
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return list;
        }
        let mut p = PROCESSENTRY32W::default();
        p.dwSize = size_of_val(&p) as u32;
        let mut ok = Process32FirstW(snap, &mut p);
        while ok != 0 {
            let end = p
                .szExeFile
                .iter()
                .position(|v| *v == 0)
                .unwrap_or(p.szExeFile.len());
            list.push((
                p.th32ProcessID,
                p.th32ParentProcessID,
                String::from_utf16_lossy(&p.szExeFile[..end]),
            ));
            ok = Process32NextW(snap, &mut p);
        }
        CloseHandle(snap);
    }
    list
}
pub(crate) fn relevant(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "majestic launcher.exe"
            | "majestic-service.exe"
            | "majestic-client.exe"
            | "majestic-webengine.exe"
            | "majestic-patcher.exe"
            | "majesticlaunchersetup.exe"
            | "gta5.exe"
            | "gta5_enhanced.exe"
            | "playgtav.exe"
            | "gta5_be.exe"
    )
}
fn allowed(path: &Path) -> bool {
    path.is_absolute()
        && path.parent().and_then(Path::parent).is_some()
        && path.to_string_lossy().as_bytes().get(1) == Some(&b':')
        && path.ancestors().all(|p| crate::storage::plain(p).is_ok())
        && path.is_dir()
}
fn signal(line: &str) -> Option<&'static str> {
    if line.contains("(updater)") {
        if line.contains("kind: 'not-available'") {
            return Some("current");
        }
        if line.contains("kind: 'checking'") {
            return Some("check");
        }
        if line.contains("kind: 'available'") || line.contains("kind: 'downloaded'") {
            return Some("launcher_update");
        }
    }
    if line.trim_start().starts_with("destRoot: '") {
        return Some("resource_check");
    }
    if line.contains("(patcher)") && line.contains("Launcher patch completed") {
        return Some("patch_complete");
    }
    None
}
impl Observation {
    pub fn new(l: &Link) -> Self {
        let log = resources::launcher_data(&l.target).map(|p| p.join(r"logs\main.log"));
        let offset = log
            .as_ref()
            .and_then(|p| p.metadata().ok())
            .map_or(0, |m| m.len());
        Self {
            log,
            offset,
            ..Default::default()
        }
    }
    fn add(&mut self, l: &mut Link, root: PathBuf, source: &str) {
        if !allowed(&root) || root.starts_with(l.target.parent().unwrap_or(&l.target)) {
            return;
        }
        if self.roots.len() >= 128 {
            return;
        }
        if source == "resource_check" || source == "open_event" {
            self.roots.insert(root.clone(), source.into());
        } else {
            self.roots.entry(root.clone()).or_insert(source.to_owned());
        }
        if !l.folders.contains(&root) && l.folders.len() < 128 {
            l.folders.push(root);
        }
    }
    fn consume(&mut self) -> Option<String> {
        let mut f = File::open(self.log.as_ref()?).ok()?;
        let n = f.metadata().ok()?.len();
        if self.offset == n {
            return None;
        }
        if n < self.offset {
            self.offset = 0;
        }
        let start = self.offset.max(n.saturating_sub(2 * 1024 * 1024));
        f.seek(SeekFrom::Start(start)).ok()?;
        let mut bytes = vec![];
        f.take(n - start).read_to_end(&mut bytes).ok()?;
        let end = bytes.iter().rposition(|b| *b == b'\n')? + 1;
        self.offset = start + end as u64;
        bytes.truncate(end);
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }
    fn accept_paths(&mut self, l: &mut Link, paths: Vec<PathBuf>) {
        let package = l.target.parent().unwrap_or(&l.target).to_owned();
        let mut dirs = BTreeMap::new();
        for path in paths {
            if self.opened.len() >= 65536 || !self.opened.insert(path.clone()) {
                continue;
            }
            let Some(dir) = path.parent() else { continue };
            if dir.starts_with(&package) {
                continue;
            }
            let ext = path.extension().unwrap_or_default();
            if ext.eq_ignore_ascii_case("resource") {
                dirs.insert(dir.to_owned(), true);
            } else if ext.eq_ignore_ascii_case("rpf") {
                dirs.entry(dir.to_owned()).or_insert(false);
            }
        }
        for (dir, cache) in dirs {
            if cache {
                if self.roots.get(&dir).is_none_or(|s| s != "open_event") {
                    self.add(l, dir.clone(), "open_event");
                }
                if let Some(i) = l.folders.iter().position(|p| p == &dir) {
                    l.folders.swap(0, i);
                }
            } else if !self.roots.keys().any(|r| dir.starts_with(r)) {
                let root = dir
                    .ancestors()
                    .find(|p| {
                        p.join("update").is_dir()
                            && p.join("x64").is_dir()
                            && p.join("GTA5.exe").is_file()
                    })
                    .unwrap_or(&dir);
                self.add(l, root.to_owned(), "open_event");
            }
        }
        l.opened = self.opened.len();
    }
    fn poll_helper(&mut self, l: &mut Link) {
        let Some(helper) = self.helper.as_mut() else {
            return;
        };
        if !self.launched {
            // A launcher may restart between two snapshots. Do not attribute
            // any paths until its identity is confirmed. An expired UI helper
            // must still let the ordinary per-process probes resume.
            if !helper.play && recording::done(&helper.dir) {
                self.helper = None;
            }
            return;
        }
        let (paths, done) = helper.read_batch();
        let release = done && !helper.play;
        self.accept_paths(l, paths);
        if release {
            self.helper = None;
        }
    }

    pub fn update(&mut self, l: &mut Link, family: &HashSet<u32>) {
        let now = Instant::now();
        if self.next.is_some_and(|t| t > now) {
            return;
        }
        self.next = Some(now + Duration::from_secs(2));
        let target = l.target.file_name().unwrap_or_default().to_string_lossy();
        let mut first = false;
        for (pid, parent, name) in names() {
            if name.eq_ignore_ascii_case(&target)
                && library::image(pid).is_some_and(|p| {
                    p.to_string_lossy()
                        .eq_ignore_ascii_case(&l.target.to_string_lossy())
                })
            {
                if !self.launched {
                    first = true;
                }
                self.launched = true;
                self.processes.insert(pid, name);
            } else if family.contains(&pid)
                || family.contains(&parent)
                || (self.launched
                    && target.eq_ignore_ascii_case("Majestic Launcher.exe")
                    && relevant(&name))
            {
                if self.launched
                    && !self.processes.contains_key(&pid)
                    && matches!(
                        name.to_ascii_lowercase().as_str(),
                        "gta5.exe" | "gta5_enhanced.exe"
                    )
                    && let Some(game) =
                        library::image(pid).and_then(|p| p.parent().map(Path::to_owned))
                    && allowed(&game)
                {
                    self.roots.insert(game, "game_process".into());
                }
                self.processes.insert(pid, name);
            }
        }
        self.poll_helper(l);
        if !self.launched {
            return;
        }
        let mut refresh = first;
        if first {
            l.scan = None;
            l.download = Default::default();
        }
        for p in l
            .folders
            .iter()
            .filter(|p| !self.roots.contains_key(*p))
            .cloned()
            .collect::<Vec<_>>()
        {
            if allowed(&p)
                && !p.starts_with(l.target.parent().unwrap_or(&l.target))
                && self.roots.len() < 128
            {
                self.roots.insert(p, "selected_or_observed".into());
            }
        }
        let mut from_session = false;
        if let Some(tail) = self.consume() {
            let was_pending = self.download.pending();
            for line in tail.lines() {
                self.download.line(line);
            }
            if was_pending && !self.download.pending()
                || self.download.cleaned && !l.download.cleaned
            {
                self.dirty = true;
            }
            l.download = self.download.clone();
            for code in tail.lines().filter_map(signal) {
                if code == "resource_check" {
                    refresh = true;
                    from_session = true;
                }
                self.signals.insert(code.into());
            }
        }
        if refresh {
            if let Some(assets) = resources::suggest(&l.target) {
                self.add(
                    l,
                    assets.clone(),
                    if from_session {
                        "resource_check"
                    } else {
                        "prior_log"
                    },
                );
                if let Some(parent) = assets.parent().filter(|p| {
                    p.file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case("cache"))
                }) {
                    self.add(l, parent.to_owned(), "cache_tree");
                }
            }
            if let Some(data) = resources::launcher_data(&l.target) {
                for name in ["asset-cache", "Multiplayer"] {
                    self.add(l, data.join(name), "launcher_data");
                }
            }
        }
        if let Some(rx) = &self.results {
            if let Ok(result) = rx.try_recv() {
                l.scan = Some(result);
                self.results = None;
            }
        }
        if self.results.is_none()
            && !self.roots.is_empty()
            && (self.queued != self.roots.len() || self.dirty)
            && !self.download.pending()
        {
            self.dirty = false;
            self.queued = self.roots.len();
            let job = Self {
                roots: self.roots.clone(),
                ..Default::default()
            };
            let (tx, rx) = std::sync::mpsc::channel();
            self.results = Some(rx);
            std::thread::spawn(move || {
                let inv = inventory(&job);
                let _ = tx.send(Summary {
                    count: inv.files,
                    bytes: inv.bytes,
                    roots: inv.roots.into_keys().collect(),
                    errors: inv.unreadable + inv.skipped,
                });
            });
        }
    }
}

#[derive(Serialize, Default)]
struct Group {
    files: u64,
    bytes: u64,
}
#[derive(Serialize, Default)]
struct Inventory {
    roots: BTreeMap<PathBuf, String>,
    processes: BTreeMap<u32, String>,
    signals: HashSet<String>,
    groups: BTreeMap<String, Group>,
    files: u64,
    bytes: u64,
    skipped: u64,
    unreadable: u64,
}
fn inventory(o: &Observation) -> Inventory {
    let mut r = Inventory {
        roots: o.roots.clone(),
        processes: o.processes.clone(),
        signals: o.signals.clone(),
        ..Default::default()
    };
    for root in o.roots.keys() {
        if !allowed(root) {
            r.skipped += 1;
            continue;
        }
        if o.roots
            .keys()
            .any(|other| other != root && root.starts_with(other))
        {
            continue;
        }
        let mut skipped = 0u64;
        let iter = walkdir::WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                let ok = crate::storage::plain(e.path()).is_ok();
                if !ok {
                    skipped += 1;
                }
                ok
            });
        for e in iter {
            let Ok(e) = e else {
                r.unreadable += 1;
                continue;
            };
            if !e.file_type().is_file() {
                continue;
            }
            let Ok(meta) = e.metadata() else {
                r.unreadable += 1;
                continue;
            };
            let ext = e
                .path()
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase();
            let category = if crate::assets::asset(e.path()) {
                ext
            } else if matches!(ext.as_str(), "exe" | "dll" | "sys" | "msi") {
                "programs_excluded".into()
            } else if ext == "metadata" {
                "metadata".into()
            } else {
                "other".into()
            };
            let key = format!(
                "{} / {}",
                root.file_name().unwrap_or_default().to_string_lossy(),
                category
            );
            let group = r.groups.entry(key).or_default();
            group.files += 1;
            group.bytes += meta.len();
            r.bytes += meta.len();
            r.files += 1;
        }
        r.skipped += skipped;
    }
    r
}
fn run(path: PathBuf, tag: &str) -> Result<()> {
    let mut g = chain::add(path)?;
    ensure!(
        !resources::active(&g),
        "Use the launcher to restore managed files first"
    );
    let l = g.link.as_mut().unwrap();
    let dir = library::home().join(format!("scan-{tag}"));
    fs::create_dir_all(&dir)?;
    let mut log = File::create_new(dir.join("session.log"))?;
    unsafe {
        windows_sys::Win32::System::Com::CoInitializeEx(std::ptr::null(), 2);
    }
    let mut c = chain::Session::start(std::ptr::null_mut(), l)?;
    writeln!(log, "launch pid={}", c.root_pid)?;
    c.begin(l);
    let start = Instant::now();
    let mut prev = String::new();
    let mut scanned = false;
    while start.elapsed().as_secs() < 300 && !dir.join("stop").is_file() {
        c.poll(l, &[], true, 0)?;
        let mut signals: Vec<_> = c.observed.signals.iter().cloned().collect();
        signals.sort();
        let state = format!(
            "running={} processes={:?} folders={} signals={signals:?} {}",
            c.observed.launched,
            c.observed.processes,
            l.folders.len(),
            l.trace_note
        );
        if state != prev {
            writeln!(log, "{:03} {state}", start.elapsed().as_secs())?;
            prev = state;
        }
        if !scanned && c.observed.launched && start.elapsed().as_secs() >= 12 {
            library::save(&dir.join("initial.json"), &inventory(&c.observed))?;
            scanned = true;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    c.end(l);
    library::save(&dir.join("inventory.json"), &inventory(&c.observed))?;
    writeln!(log, "scan complete")?;
    Ok(())
}
pub fn command() -> Option<Result<()>> {
    let a: Vec<_> = std::env::args_os().collect();
    if a.len() == 5 && (a[1] == "--cache-trial" || a[1] == "--range-trial") {
        return Some(crate::play::cache_trial(
            Path::new(&a[2]),
            Path::new(&a[3]),
            Path::new(&a[4]),
        ));
    }
    if a.len() < 3 {
        return None;
    }
    if a.len() == 3 && a[1] == "--record-majestic" {
        let r = recording::record(PathBuf::from(&a[2]));
        if let Err(e) = &r {
            crate::app::info(
                std::ptr::null_mut(),
                &format!("Запись обращений к файлам не завершена.\n\n{e:#}"),
            );
        }
        return Some(r);
    }
    let tag = a.last()?.to_str()?;
    if tag.len() < 6 || tag.len() > 24 || !tag.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match a[1].to_str()? {
        "--trace-assets" if a.len() == 3 => Some(trace_assets(tag, false)),
        "--trace-play" if a.len() == 3 => Some(trace_assets(tag, true)),
        "--observe-link" if a.len() == 4 => Some(run(PathBuf::from(&a[2]), tag)),
        _ => None,
    }
}

// Elevated mode has no launch, compression or installation functionality.
// Only keep asset paths for the named clients. No command lines or file contents.
fn trace_assets(tag: &str, play: bool) -> Result<()> {
    use ferrisetw::{
        EventRecord, GUID, SchemaLocator,
        parser::Parser,
        provider::{EventFilter, Provider},
        trace::UserTrace,
    };
    use std::sync::{Arc, Mutex, RwLock};
    use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;
    let dir = library::home().join(format!("scan-{tag}"));
    ensure!(allowed(&dir), "Unexpected trace directory");
    let mut out = std::io::BufWriter::new(File::create_new(dir.join("io.jsonl"))?);
    let mut drives = vec![];
    for d in 'A'..='Z' {
        let drive = format!("{d}:");
        let mut buf = [0u16; 512];
        if unsafe { QueryDosDeviceW(crate::wide(&drive).as_ptr(), buf.as_mut_ptr(), 512) } > 0 {
            let n = buf.iter().position(|v| *v == 0).context("Device")?;
            drives.push((
                String::from_utf16_lossy(&buf[..n]).to_ascii_lowercase() + r"\",
                drive,
            ));
        }
    }
    let pids = Arc::new(RwLock::new(HashSet::<u32>::new()));
    let ids = pids.clone();
    let hits = Arc::new(Mutex::new(BTreeMap::<(u32, String), [u64; 5]>::new()));
    let sink = hits.clone();
    let mut handles = std::collections::HashMap::<(u32, u64), String>::new();
    let provider = Provider::by_guid(GUID::from_u128(0xedd08927_9cc4_4e65_b970_c2560fb5c289))
        .any(0x3a0)
        .add_filter(EventFilter::ByEventIds(vec![12, 14, 15, 16]))
        .add_callback(move |ev: &EventRecord, schemas: &SchemaLocator| {
            let pid = ev.process_id();
            if !ids.read().is_ok_and(|set| set.contains(&pid)) {
                return;
            }
            let Ok(schema) = schemas.event_schema(ev) else {
                return;
            };
            let parser = Parser::create(ev, &schema);
            let Ok(object) = parser
                .try_parse::<u64>("FileObject")
                .or_else(|_| parser.try_parse::<u32>("FileObject").map(u64::from))
            else {
                return;
            };
            let key = (pid, object);
            match ev.event_id() {
                12 => {
                    handles.remove(&key);
                    let Ok(file) = parser.try_parse::<String>("FileName") else {
                        return;
                    };
                    let file = file.trim_end_matches('\0');
                    let p = Path::new(file);
                    if !crate::assets::asset(p)
                        && !(play && recording::cache_asset(p))
                        && !p
                            .extension()
                            .is_some_and(|s| s.eq_ignore_ascii_case("metadata"))
                    {
                        return;
                    }
                    let low = file.to_ascii_lowercase();
                    let Some((device, drive)) = drives.iter().find(|(d, _)| low.starts_with(d))
                    else {
                        return;
                    };
                    let Some(tail) = file.get(device.len() - 1..) else {
                        return;
                    };
                    let path = format!("{drive}{tail}");
                    if handles.len() < 65536 {
                        handles.insert(key, path.clone());
                    }
                    if let Ok(mut map) = sink.lock()
                        && map.len() < 65536
                    {
                        map.entry((pid, path)).or_default()[0] += 1;
                    }
                }
                14 => {
                    handles.remove(&key);
                }
                15 | 16 => {
                    if let Some(path) = handles.get(&key)
                        && let Ok(mut map) = sink.lock()
                        && map.len() < 65536
                    {
                        // Open files survive a reporting interval. Continue
                        // accounting reads even after the last batch was flushed.
                        let v = map.entry((pid, path.clone())).or_default();
                        v[if ev.event_id() == 15 { 1 } else { 2 }] +=
                            parser.try_parse::<u32>("IOSize").unwrap_or(0) as u64;
                        v[if ev.event_id() == 15 { 3 } else { 4 }] += 1;
                    }
                }
                _ => {}
            }
        })
        .build();
    let session = UserTrace::new()
        .named(format!("GameCompress_AssetsOnly_{tag}"))
        .stop_if_exist(false)
        .enable(provider)
        .start_and_process();
    let mut trace = match session {
        Ok(v) => Some(v),
        Err(e) => {
            writeln!(out, "{}", serde_json::json!({"error":format!("{e:?}")}))?;
            return Ok(());
        }
    };
    writeln!(out, "{}", serde_json::json!({"status":"ready"}))?;
    out.flush()?;
    let t = Instant::now();
    let mut sent = Instant::now();
    let mut last = HashSet::new();
    loop {
        let stopping = t.elapsed().as_secs() >= (if play { 5500 } else { 330 })
            || dir.join("stop").is_file()
            || (play && t.elapsed().as_secs() > 45 && !recording::heartbeat_recent(&dir));
        let mut current = HashSet::new();
        for (pid, _, name) in names() {
            if relevant(&name) {
                if !last.contains(&pid) {
                    writeln!(
                        out,
                        "{}",
                        serde_json::json!({"pid":pid,"process":name,"ms":t.elapsed().as_millis()})
                    )?;
                }
                current.insert(pid);
            }
        }
        if current != last {
            if let Ok(mut set) = pids.write() {
                *set = current.clone();
            }
            last = current;
        }
        // Stop delivery before taking the final batch so events arriving
        // during shutdown are not stranded behind the completion marker.
        if stopping && let Some(trace) = trace.take() {
            let _ = trace.stop();
        }
        if stopping || sent.elapsed().as_secs() >= 2 {
            let map = std::mem::take(&mut *hits.lock().unwrap());
            let ms = t.elapsed().as_millis();
            for ((pid, file), [opens, read, written, reads, writes]) in map {
                writeln!(
                    out,
                    "{}",
                    serde_json::json!({"ms":ms,"pid":pid,"path":file,"opens":opens,"read":read,"written":written,"reads":reads,"writes":writes})
                )?;
            }
            out.flush()?;
            sent = Instant::now();
        }
        if stopping {
            break;
        }
        std::thread::sleep(Duration::from_millis(if t.elapsed().as_secs() < 12 {
            80
        } else {
            400
        }));
    }
    writeln!(out, "{}", serde_json::json!({"status":"done"}))?;
    out.flush()?;
    Ok(())
}

/// Optional, separately elevated asset observer. Only the user's click in
/// the launcher can request this mode. The game is always started normally.
pub struct Helper {
    dir: PathBuf,
    offset: u64,
    play: bool,
}
impl Helper {
    pub fn begin(h: windows_sys::Win32::Foundation::HWND) -> Result<Self> {
        Self::start(h, false)
    }
    fn start(h: windows_sys::Win32::Foundation::HWND, play: bool) -> Result<Self> {
        use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_HIDE};
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_millis();
        let dir = library::home().join(format!("scan-{stamp}"));
        fs::create_dir_all(library::home())?;
        fs::create_dir(&dir)?;
        let helper = Self {
            dir,
            offset: 0,
            play,
        };
        let args = if play {
            format!("--trace-play {stamp}")
        } else {
            format!("--trace-assets {stamp}")
        };
        let ok = unsafe {
            ShellExecuteW(
                h,
                crate::wide("runas").as_ptr(),
                crate::wide(std::env::current_exe()?).as_ptr(),
                crate::wide(args).as_ptr(),
                std::ptr::null(),
                SW_HIDE,
            )
        };
        ensure!(ok as usize > 32, "Запуск наблюдателя отменён");
        let p = helper.dir.join("io.jsonl");
        for _ in 0..150 {
            if let Ok(s) = fs::read_to_string(&p)
                && !s.is_empty()
            {
                ensure!(s.contains("\"ready\""), "Windows не разрешила запись ETW");
                return Ok(helper);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        anyhow::bail!("Наблюдатель не подтвердил готовность")
    }
    fn read(&mut self) -> Vec<PathBuf> {
        self.read_batch().0
    }

    // Only release the helper when the cursor itself reaches a complete
    // done record. A final batch can span several bounded reads.
    fn read_batch(&mut self) -> (Vec<PathBuf>, bool) {
        let Ok(mut f) = File::open(self.dir.join("io.jsonl")) else {
            return Default::default();
        };
        if f.seek(SeekFrom::Start(self.offset)).is_err() {
            return Default::default();
        }
        let mut buf = vec![];
        if f.take(2 * 1024 * 1024).read_to_end(&mut buf).is_err() {
            return Default::default();
        }
        let Some(n) = buf.iter().rposition(|b| *b == b'\n') else {
            return Default::default();
        };
        self.offset += n as u64 + 1;
        let mut paths = Vec::new();
        for line in buf[..n].split(|b| *b == b'\n') {
            let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
                continue;
            };
            if v.get("status").and_then(|s| s.as_str()) == Some("done") {
                return (paths, true);
            }
            if let Some(path) = v.get("path").and_then(|p| p.as_str()) {
                paths.push(PathBuf::from(path));
            }
        }
        (paths, false)
    }
}
impl Drop for Helper {
    fn drop(&mut self) {
        let _ = File::create_new(self.dir.join("stop"));
    }
}

#[test]
fn completed_ui_helper_keeps_tail_and_releases_probe_slot() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("io.jsonl");
    let mut link = Link::default();
    let mut observation = Observation {
        launched: true,
        helper: Some(Helper {
            dir: dir.path().to_owned(),
            offset: 0,
            play: false,
        }),
        ..Default::default()
    };
    fs::write(&path, b"{\"status\":\"ready\"}\n{\"path\":\"last.meta")?;
    observation.poll_helper(&mut link);
    assert!(observation.helper.is_some());
    assert_eq!(link.opened, 0);
    let mut out = File::options().append(true).open(path)?;
    out.write_all(b"data\"}\n{\"status\":\"done\"}")?;
    observation.poll_helper(&mut link);
    assert!(observation.helper.is_some());
    assert_eq!(link.opened, 1);
    out.write_all(b"\n")?;
    observation.poll_helper(&mut link);
    assert!(observation.helper.is_none());
    assert!(observation.opened.contains(Path::new("last.metadata")));
    Ok(())
}
