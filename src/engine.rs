use crate::{
    library::{self, Game},
    monitor::Heat,
    wide,
    win::{self, Mode},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use walkdir::WalkDir;
use windows_sys::Win32::Storage::FileSystem::*;
const MIB: usize = 1048576;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Trial {
    pub name: String,
    pub code: Option<u32>,
    pub saved: f64,
    pub speed: f64,
    pub p95: f64,
    pub cpu: f64,
    pub repeat: f64,
}
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Plan {
    pub size: u64,
    pub files: usize,
    pub skipped: usize,
    pub errors: usize,
    pub candidates: u64,
    pub sample: usize,
    pub trials: Vec<Trial>,
    pub selected: Option<u32>,
    pub l3: usize,
    pub budget: f64,
    pub manual: Option<u32>,
    // Unknown, rarely read, moderate and frequent candidates, respectively.
    pub classes: [usize; 4],
    pub protected: usize,
    pub adaptive: bool,
    pub waiting: bool,
    pub cold_only: bool,
    pub tail: f64,
    pub detected: Option<String>,
    pub deep: Option<Comparison>,
}
impl Plan {
    pub fn choice(&self) -> Option<&Trial> {
        self.manual
            .or(self.selected)
            .and_then(|m| self.trials.iter().find(|t| t.code == Some(m)))
    }
}
#[derive(Clone, Copy, PartialEq)]
pub enum Job {
    Scan,
    Deep,
    Pack,
    Undo,
}
pub struct Work<'a> {
    pub cancel: &'a AtomicBool,
    pub notify: &'a dyn Fn(String),
}
impl Work<'_> {
    fn check(&self) -> Result<()> {
        ensure!(
            !self.cancel.load(Ordering::Relaxed),
            "Остановлено. Изменённые файлы доступны для распаковки."
        );
        Ok(())
    }
}
pub fn bytes(n: u64) -> String {
    if n >= 1073741824 {
        format!("{:.2} ГиБ", n as f64 / 1073741824.)
    } else if n >= MIB as u64 {
        format!("{:.1} МиБ", n as f64 / MIB as f64)
    } else {
        format!("{:.1} КиБ", n as f64 / 1024.)
    }
}
fn volume(p: &Path) -> Result<()> {
    unsafe {
        let mut v = [0; 512];
        let mut fs = [0; 32];
        ensure!(
            GetVolumePathNameW(wide(p).as_ptr(), v.as_mut_ptr(), 512) != 0
                && GetDriveTypeW(v.as_ptr()) == 3,
            "Требуется локальный диск"
        );
        ensure!(
            GetVolumeInformationW(
                v.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                fs.as_mut_ptr(),
                32
            ) != 0
                && fs[..5] == [78, 84, 70, 83, 0],
            "Для WOF нужен том NTFS"
        );
        Ok(())
    }
}
fn free(p: &Path) -> Result<u64> {
    let mut n = 0;
    if unsafe {
        GetDiskFreeSpaceExW(
            wide(p).as_ptr(),
            &mut n,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(n)
}
fn check_root(root: &Path) -> Result<PathBuf> {
    ensure!(
        root.is_absolute() && root.parent().is_some() && root.is_dir(),
        "Папка игры недоступна"
    );
    let r = fs::canonicalize(root)?;
    for key in [
        "WINDIR",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramData",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "OneDrive",
    ] {
        if let Some(p) = std::env::var_os(key).and_then(|p| fs::canonicalize(p).ok()) {
            ensure!(
                p != r
                    && !library::under(&p, &r)
                    && (!matches!(key, "WINDIR" | "OneDrive") || !library::under(&r, &p)),
                "Выберите отдельную папку игры вне системных и облачных каталогов"
            );
        }
    }
    for parent in root.ancestors() {
        ensure!(
            parent.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
            "Переход по ссылкам запрещён"
        )
    }
    volume(root)?;
    ensure!(
        !library::running(root),
        "Сначала закройте игру и её обновление"
    );
    Ok(r)
}
#[path = "exclusions.rs"]
mod exclusions;
use exclusions::{excluded, safe_attrs};
fn open_checked(p: &Path, root: &Path) -> Result<(File, u64)> {
    let f = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(p)?;
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    let mut path = vec![0u16; 32768];
    unsafe {
        ensure!(
            GetFileInformationByHandle(f.as_raw_handle(), &mut i) != 0 && i.nNumberOfLinks == 1,
            "Нельзя менять файл с несколькими ссылками"
        );
        let n =
            GetFinalPathNameByHandleW(f.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, 0)
                as usize;
        ensure!(
            n > 0
                && n < path.len()
                && library::under(Path::new(&String::from_utf16_lossy(&path[..n])), root),
            "Путь изменён"
        );
    }
    Ok((f, (i.nFileIndexHigh as u64) << 32 | i.nFileIndexLow as u64))
}
fn sample(f: &mut File, n: u64, cap: usize) -> Result<Vec<u8>> {
    let k = cap.min(n as usize) / 4096 * 4096;
    let mut data = vec![0u8; k];
    let parts = if k >= 3 * 65536 { 3 } else { 1 };
    let len = k / parts / 4096 * 4096;
    data.truncate(parts * len);
    for (i, p) in data.chunks_mut(len).enumerate() {
        let at = if parts == 1 {
            (n - len as u64) / 2
        } else {
            (n - len as u64) * i as u64 / 2
        };
        f.seek(SeekFrom::Start(at / 4096 * 4096))?;
        f.read_exact(p)?;
    }
    Ok(data)
}
fn measure(dir: &Path, data: &[u8], name: &str, mode: Mode, w: &Work) -> Result<Trial> {
    let mut temp = tempfile::Builder::new()
        .prefix("GameCompress-test-")
        .tempfile_in(dir)?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    let path = temp.into_temp_path();
    win::restore(&path)?;
    let did = win::apply(&path, mode)?;
    if did == "no_gain" {
        return Ok(Trial {
            name: name.into(),
            code: if let Mode::Wof(k) = mode {
                Some(k)
            } else {
                None
            },
            ..Default::default()
        });
    }
    ensure!(win::mode(&path)? == mode, "Проверка алгоритма не прошла");
    let stored = win::stored_bytes(&path)?;
    let mut f = File::options()
        .read(true)
        .custom_flags(FILE_FLAG_NO_BUFFERING)
        .open(&path)?;
    let mut mem = vec![0; data.len() + 4095];
    let first = mem.as_ptr().align_offset(4096);
    let buf = &mut mem[first..][..data.len()];
    f.read_exact(buf)?;
    ensure!(buf == data, "Ошибка проверки пробных данных");
    let mut rates = [0.; 3];
    let c = win::cpu_seconds()?;
    let mut total = 0.;
    for rate in &mut rates {
        let t = Instant::now();
        let mut bytes = 0;
        loop {
            w.check()?;
            f.rewind()?;
            f.read_exact(buf)?;
            bytes += data.len();
            if t.elapsed().as_millis() >= 55 {
                break;
            }
        }
        total += bytes as f64 / MIB as f64;
        *rate = bytes as f64 / MIB as f64 / t.elapsed().as_secs_f64();
    }
    let cpu = (win::cpu_seconds()? - c) * 1e6 / total;
    rates.sort_by(f64::total_cmp);
    let mut latency = [0u128; 128];
    for (i, ns) in latency.iter_mut().enumerate() {
        let offset = (i * 10007 % (data.len() / 4096)) * 4096;
        let t = Instant::now();
        f.seek(SeekFrom::Start(offset as u64))?;
        f.read_exact(&mut buf[..4096])?;
        *ns = t.elapsed().as_nanos();
    }
    latency.sort();
    let t = Instant::now();
    for _ in 0..64 {
        f.rewind()?;
        f.read_exact(&mut buf[..4096])?;
    }
    let repeat = t.elapsed().as_secs_f64() * 1e6 / 64.;
    drop(f);
    path.close()?;
    Ok(Trial {
        name: name.into(),
        code: if let Mode::Wof(k) = mode {
            Some(k)
        } else {
            None
        },
        saved: 1. - stored as f64 / data.len() as f64,
        speed: rates[1],
        cpu,
        p95: latency[121] as f64 / 1000.,
        repeat,
    })
}
fn choose(rows: &[Trial], budget: f64, tail: f64) -> Option<u32> {
    let b = rows.first()?;
    let weight = if budget > 0. {
        (8.33 / budget).clamp(0.65, 2.4) * tail
    } else {
        1.5
    };
    let mut best = 0.03;
    let mut id = None;
    for r in &rows[1..] {
        if r.saved < 0.03
            || r.speed < b.speed * 0.60
            || r.p95 > b.p95 * (1. + 0.65 / weight)
            || r.repeat > b.repeat * 2.0
        {
            continue;
        }
        let score = r.saved
            - weight
                * (0.18 * (b.speed / r.speed - 1.).max(0.)
                    + 0.28 * (r.p95 / b.p95.max(1.) - 1.).max(0.)
                    + 0.07 * (r.repeat / b.repeat.max(1.) - 1.).max(0.)
                    + 0.00010 * (r.cpu - b.cpu).max(0.));
        if score > best {
            best = score;
            id = r.code;
        }
    }
    id
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    Unknown,
    Rare,
    Regular,
    Frequent,
}
fn access(history: Option<&Heat>, traces: u32) -> Option<Access> {
    let Some(h) = history else {
        return Some(Access::Unknown);
    };
    if h.writes > 0 || h.reads >= 64 || h.bytes >= 16 * MIB as u64 {
        return None;
    }
    if h.reads >= 8 || h.bytes >= 4 * MIB as u64 {
        return Some(Access::Frequent);
    }
    // Silence alone is not evidence that a file is cold. Require a positive read
    // and at least three successful observations of this game.
    if traces >= 3 && h.windows == 1 && (1..=2).contains(&h.reads) && h.bytes <= 512 * 1024 {
        return Some(Access::Rare);
    }
    Some(Access::Regular)
}
impl Plan {
    fn mode_for(&self, class: Access) -> Option<u32> {
        let base = self.choice()?;
        if class == Access::Unknown {
            return base.code;
        }
        let plain = self.trials.first()?;
        let limit = match class {
            Access::Frequent => 1, // XPRESS4K only
            Access::Regular => 2,  // up to XPRESS8K
            _ => 4,
        };
        let base_rank = self.trials.iter().position(|t| t.code == base.code)?;
        let max_rank = if self.manual.is_some() || class != Access::Rare {
            limit.min(base_rank)
        } else {
            limit
        };
        let rows = self.trials.get(..=max_rank)?;
        // Measured on this volume. Only relax the latency penalty for rare reads.
        // A manual selection caps compression strength but never forces a hot file.
        let tail = self.tail.max(1.);
        if class == Access::Rare {
            let best = choose(rows, self.budget, tail * 0.45);
            return best
                .filter(|id| {
                    rows.iter()
                        .any(|r| r.code == Some(*id) && r.saved > base.saved + 0.005)
                })
                .or(base.code);
        }
        let code = choose(
            rows,
            self.budget,
            if class == Access::Frequent {
                tail * 1.6
            } else {
                tail
            },
        )?;
        let t = rows.iter().find(|t| t.code == Some(code))?;
        if class == Access::Frequent && (t.speed < plain.speed * 0.90 || t.p95 > plain.p95 * 1.1) {
            return None;
        }
        Some(code)
    }
    pub fn distribution(&self) -> [usize; 5] {
        if let Some(d) = &self.deep {
            return d.count;
        }
        let mut count = [0; 5];
        for (i, c) in [
            Access::Unknown,
            Access::Rare,
            Access::Regular,
            Access::Frequent,
        ]
        .into_iter()
        .enumerate()
        {
            let index = self
                .mode_for(c)
                .and_then(|code| self.trials.iter().position(|t| t.code == Some(code)))
                .filter(|n| *n < 5)
                .unwrap_or(0);
            count[index] += self.classes[i];
        }
        count
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct Rule {
    size: u64,
    stamp: u64,
    code: Option<u32>,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Comparison {
    pub uniform: [u64; 5],
    pub best: u64,
    pub target: u64,
    pub count: [usize; 5],
    rules: BTreeMap<String, Rule>,
}
impl Plan {
    pub fn applicable(&self) -> bool {
        self.adaptive && !self.waiting && self.distribution()[1..].iter().sum::<usize>() > 0
    }
}
// File size is compared on the game's own volume. A scratch file is never a
// hard link to the original. Only one full temporary copy is kept at a time.
fn compare(
    root: &Path,
    g: &Game,
    items: &[Candidate],
    plan: &Plan,
    w: &Work,
) -> Result<Comparison> {
    ensure!(plan.trials.len() == 5, "Калибровка неполна");
    let mut d = Comparison {
        uniform: [plan.size; 5],
        best: plan.size,
        target: plan.size,
        ..Default::default()
    };
    let dir = g.root.parent().unwrap();
    let mut check = Instant::now();
    for (i, c) in items.iter().enumerate() {
        w.check()?;
        let (mut source, _) = open_checked(&c.path, root)?;
        let md = source.metadata()?;
        let plain = win::stored_bytes(&c.path)?;
        ensure!(
            free(dir)? > md.len().saturating_mul(2) + 256 * MIB as u64,
            "Недостаточно места для временной копии"
        );
        let hash = digest(&mut source)?;
        let mut sizes = [plain; 5];
        for (index, t) in plan.trials.iter().enumerate().skip(1) {
            w.check()?;
            if Instant::now() >= check {
                ensure!(
                    !crate::protection::checker() && !library::running(g.play_root()),
                    "Игра запущена. Проверка остановлена"
                );
                check = Instant::now() + std::time::Duration::from_secs(2);
            }
            if index == 1 || md.len() > 32 * MIB as u64 {
                (w.notify)(format!(
                    "Полный анализ  ·  {} / {}  ·  {}",
                    i + 1,
                    items.len(),
                    t.name
                ));
            }
            let mut tmp = tempfile::Builder::new()
                .prefix("GameCompress-bench-")
                .tempfile_in(dir)?;
            source.rewind()?;
            ensure!(
                io::copy(&mut source, tmp.as_file_mut())? == md.len(),
                "Ошибка копирования"
            );
            let path = tmp.into_temp_path();
            win::restore(&path)?;
            let mode = Mode::Wof(t.code.context("Нет кода метода")?);
            if win::apply(&path, mode)? != "no_gain" {
                ensure!(
                    win::mode(&path)? == mode && digest(&mut File::open(&path)?)? == hash,
                    "Ошибка проверки временной копии"
                );
                sizes[index] = win::stored_bytes(&path)?.min(plain);
            }
            path.close()?;
            d.uniform[index] -= plain - sizes[index];
        }
        let pick = |limit: usize| (0..=limit).min_by_key(|&j| sizes[j]).unwrap_or(0);
        let fastest = |t: &Trial| {
            plan.trials
                .iter()
                .position(|v| t.code == v.code)
                .unwrap_or(0)
        };
        let limit = match c.access {
            Access::Unknown | Access::Rare => 4,
            class => plan
                .mode_for(class)
                .and_then(|code| plan.trials.iter().find(|t| t.code == Some(code)))
                .map(fastest)
                .unwrap_or(0),
        };
        let idx = if matches!(c.access, Access::Regular | Access::Frequent) && limit > 0 {
            if sizes[limit] < plain { limit } else { 0 }
        } else {
            pick(limit)
        };
        d.best -= plain - sizes[pick(4)];
        d.target -= plain - sizes[idx];
        d.count[idx] += 1;
        d.rules.insert(
            c.path
                .strip_prefix(&g.root)?
                .to_string_lossy()
                .to_lowercase(),
            Rule {
                size: md.len(),
                stamp: md.last_write_time(),
                code: plan.trials[idx].code,
            },
        );
    }
    Ok(d)
}
struct Candidate {
    path: PathBuf,
    access: Access,
}
fn candidates(
    g: &Game,
    root: &Path,
    w: &Work,
    calibrate: bool,
    deep: bool,
) -> Result<(Plan, Vec<Candidate>)> {
    let mut plan = Plan {
        l3: crate::tuning::cache(),
        adaptive: true,
        waiting: g.cold() && !g.enough(),
        cold_only: g.cold(),
        ..Default::default()
    };
    let mut all = vec![];
    let hot = history(g)?;
    for e in WalkDir::new(&g.root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            !e.file_type().is_dir()
                || e.path()
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
        })
    {
        w.check()?;
        let Ok(e) = e else {
            plan.errors += 1;
            continue;
        };
        if let Some(tag) = crate::protection::marker(&e.file_name().to_string_lossy()) {
            plan.detected = Some(tag.to_string());
            if !calibrate {
                ensure!(
                    g.guard.is_some(),
                    "Найден компонент античита. Повторите анализ."
                )
            }
        }
        if !e.file_type().is_file() {
            continue;
        }
        let path = e.path();
        let Ok(meta) = path.symlink_metadata() else {
            plan.errors += 1;
            continue;
        };
        if meta.file_attributes() & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE) != 0 {
            plan.skipped += 1;
            continue;
        }
        plan.files += 1;
        if plan.files % 2000 == 0 {
            (w.notify)(format!("Проверено файлов  ·  {}", plan.files))
        }
        plan.size += win::stored_bytes(path).unwrap_or_else(|_| {
            plan.errors += 1;
            meta.len()
        });
        let rel = path.strip_prefix(&g.root)?;
        let key = rel.to_string_lossy().to_lowercase();
        if crate::protection::marker(&e.file_name().to_string_lossy()).is_some()
            || meta.len() < (if deep { 8192 } else { 65536 })
            || !safe_attrs(meta.file_attributes())
            || excluded(rel)
        {
            plan.skipped += 1;
            continue;
        }
        if g.cold() && g.enough() && !cold_file(g, &key, &meta, &hot) {
            plan.protected += 1;
            plan.skipped += 1;
            continue;
        }
        let Some(class) = access(hot.get(&key), g.traces) else {
            plan.protected += 1;
            plan.skipped += 1;
            continue;
        };
        let class = if g.enough() && cold_file(g, &key, &meta, &hot) {
            Access::Rare
        } else {
            class
        };
        all.push((meta.len(), path.to_owned(), class));
    }
    all.sort_by(|a, b| b.0.cmp(&a.0));
    let cap = (plan.l3 + 16 * MIB).clamp(16 * MIB, 192 * MIB);
    let mut samples = vec![];
    let mut paths = vec![];
    for (i, (len, path, class)) in all.into_iter().enumerate() {
        if i % 100 == 0 {
            w.check()?;
            (w.notify)(format!("Проверка сжимаемости  ·  {}", i + 1));
        }
        let read = || -> Result<Vec<u8>> {
            let (mut f, _) = open_checked(&path, root)?;
            ensure!(win::mode(&path)? == Mode::Plain, "Уже сжат");
            sample(&mut f, len, 3 * 65536)
        };
        let Ok(s) = read() else {
            plan.errors += 1;
            continue;
        };
        if !deep && lz4_flex::block::compress(&s).len() * 100 >= s.len() * 98 {
            plan.skipped += 1;
            continue;
        }
        if calibrate && samples.len() < cap {
            let (mut f, _) = open_checked(&path, root)?;
            let n = (cap - samples.len()).min((len as usize).min(16 * MIB));
            if n >= 4096 {
                samples.extend(sample(&mut f, len, n)?);
            }
        }
        paths.push(Candidate {
            path,
            access: class,
        });
        plan.classes[class as usize] += 1;
        plan.candidates += len;
    }
    if calibrate && !samples.is_empty() {
        plan.sample = samples.len();
        ensure!(!library::running(g.play_root()), "Игра запущена");
        let dir = g.root.parent().unwrap();
        ensure!(
            free(dir)? > samples.len() as u64 * 3 + 256 * MIB as u64,
            "Недостаточно места для калибровки"
        );
        for (name, mode) in win::MODES {
            if mode == Mode::Ntfs {
                continue;
            }
            w.check()?;
            (w.notify)(format!(
                "Калибровка  ·  {name}  ·  {}",
                bytes(samples.len() as u64)
            ));
            plan.trials
                .push(measure(dir, &samples, name, mode, w).context(
                    "Не удалось создать или проверить пробный файл рядом с папкой игры",
                )?);
        }
        let (budget, tail) = crate::display::budget(g);
        plan.budget = budget;
        plan.tail = tail;
        plan.selected = if g.cold() && g.enough() {
            plan.trials
                .iter()
                .filter(|t| t.code.is_some() && t.saved > 0.02)
                .max_by(|a, b| a.saved.total_cmp(&b.saved))
                .and_then(|t| t.code)
        } else {
            choose(&plan.trials, budget, tail)
        };
    }
    Ok((plan, paths))
}
#[derive(Serialize, Deserialize)]
struct Entry {
    rel: PathBuf,
    id: u64,
    len: u64,
    mode: u32,
    hash: String,
}
fn digest(f: &mut File) -> Result<String> {
    f.rewind()?;
    let mut h = blake3::Hasher::new();
    h.update_reader(f)?;
    Ok(h.finalize().to_hex().to_string())
}
fn file_operation(
    g: &Game,
    root: &Path,
    p: &Path,
    m: u32,
    prev: Option<&Entry>,
    journal: Option<&mut File>,
) -> Result<bool> {
    let (mut f, id) = open_checked(p, root)?;
    let md = f.metadata()?;
    let mode = win::mode(p)?;
    let rel = p.strip_prefix(&g.root)?.to_path_buf();
    ensure!(
        !excluded(&rel)
            && rel
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
        "Недопустимый путь"
    );
    if let Some(e) = prev {
        if mode == Mode::Plain {
            return Ok(false);
        }
        ensure!(
            mode == Mode::Wof(e.mode)
                && id == e.id
                && md.len() == e.len
                && digest(&mut f)? == e.hash,
            "Файл изменён после сжатия"
        );
        win::change(&f, None)?;
        ensure!(
            win::mode(p)? == Mode::Plain && digest(&mut f)? == e.hash,
            "Проверка распаковки не пройдена"
        );
    } else {
        ensure!(
            mode == Mode::Plain && safe_attrs(md.file_attributes()),
            "Состояние файла изменилось"
        );
        let e = Entry {
            rel,
            id,
            len: md.len(),
            mode: m,
            hash: digest(&mut f)?,
        };
        let j = journal.unwrap();
        serde_json::to_writer(&mut *j, &e)?;
        j.write_all(b"\n")?;
        j.sync_data()?;
        if win::compress(&f, m)? == "no_gain" {
            return Ok(false);
        }
        if win::mode(p)? != Mode::Wof(m) || digest(&mut f)? != e.hash {
            let _ = win::change(&f, None);
            bail!("Проверка после сжатия не пройдена")
        }
    }
    Ok(true)
}
pub fn run(g: &mut Game, job: Job, w: &Work) -> Result<String> {
    if job != Job::Undo {
        if let Some(id) = &g.screen_id {
            ensure!(
                crate::display::all().iter().any(|d| &d.id == id),
                "Выбранный монитор отключён. Выберите другой или включите автоопределение."
            );
        }
    }
    g.refresh_guard();
    if job != Job::Undo {
        sync_owner(g)?;
    }
    ensure!(
        job != Job::Pack || !crate::protection::guarded(g),
        crate::protection::NOTICE
    );
    if matches!(job, Job::Pack | Job::Undo | Job::Deep) {
        ensure!(
            !crate::protection::checker(),
            "Закройте игры и дождитесь завершения активной проверки файлов."
        )
    }
    ensure!(!library::running(g.play_root()), "Закройте игру");
    let root = check_root(&g.root)?;
    fs::create_dir_all(library::home())?;
    if matches!(job, Job::Scan | Job::Deep) {
        let (mut plan, items) = candidates(g, &root, w, true, job == Job::Deep)?;
        if job == Job::Deep && !items.is_empty() {
            plan.deep = Some(compare(&root, g, &items, &plan, w)?);
        }
        if let Some(found) = &plan.detected {
            g.guard = Some(found.clone());
            if g.cold() && !plan.cold_only {
                plan.waiting = true;
            }
        }
        inventory(g, &items, &plan, w)?;
        let msg = format!(
            "Анализ завершён  ·  {} файлов  ·  пропущено {}  ·  ошибок {}",
            plan.files, plan.skipped, plan.errors
        );
        let mut profile = crate::tuning::Profile::default();
        profile.frame_ms = plan.budget;
        if let Some(base) = plan.trials.first() {
            profile.plain_mib_s = base.speed;
            profile.random_p95_us = base.p95;
        }
        if let Some(stats) = &g.before {
            profile.mean_fps = stats.avg;
            profile.display_hz = stats.screen.hz;
            profile.frame_p99_ms = stats.p99;
        } else if let Some(d) = crate::display::cs2(g) {
            profile.display_hz = d.hz;
        }
        if let Some(screen) = g
            .screen_id
            .as_ref()
            .and_then(|id| crate::display::all().into_iter().find(|d| &d.id == id))
        {
            profile.display_hz = screen.hz;
        }
        library::save(&g.file("tuning.json"), &profile)?;
        library::save(&library::home().join("latest-tuning.json"), &profile)?;
        g.plan = Some(plan);
        return Ok(msg);
    }
    let log = g.file("journal");
    let mut changed = 0;
    let mut skipped = 0;
    let mut failures = 0;
    if job == Job::Pack {
        ensure!(
            !g.changed(),
            "Уже есть журнал. Сначала выполните распаковку."
        );
        let policy = g.plan.as_ref().context("Сначала выполните анализ")?;
        ensure!(
            policy.applicable() && policy.cold_only == g.cold() && (!g.cold() || g.enough()),
            "Повторите анализ после успешной записи"
        );
        ensure!(policy.adaptive, "Повторите анализ для адаптивного сжатия");
        let (plan, items) = candidates(g, &root, w, false, policy.deep.is_some())?;
        let mut paths = Vec::new();
        for c in items {
            let mode = if let Some(d) = &policy.deep {
                let key = c
                    .path
                    .strip_prefix(&g.root)?
                    .to_string_lossy()
                    .to_lowercase();
                let Some(rule) = d.rules.get(&key) else {
                    continue;
                };
                let m = c.path.metadata()?;
                ensure!(
                    m.len() == rule.size && m.last_write_time() == rule.stamp,
                    "Игра обновилась. Повторите полный анализ."
                );
                rule.code
            } else {
                policy.mode_for(c.access)
            };
            if let Some(code) = mode {
                paths.push((c.path, code))
            }
        }
        skipped += plan.classes.iter().sum::<usize>() - paths.len();
        ensure!(
            plan.errors == 0 || plan.errors <= policy.errors,
            "Часть файлов недоступна. Закройте игру и повторите анализ."
        );
        ensure!(!paths.is_empty(), "Нет подходящих файлов");
        ensure!(
            !crate::protection::checker() && !library::running(g.play_root()),
            "Игра запущена"
        );
        let mut j = File::options().write(true).create_new(true).open(&log)?;
        g.size_before = Some(plan.size);
        g.after = None;
        g.size_after = None;
        let mut next = Instant::now();
        for (i, (p, m)) in paths.iter().enumerate() {
            w.check()?;
            if Instant::now() >= next {
                ensure!(
                    !crate::protection::checker() && !library::running(g.play_root()),
                    "Игра запущена, сжатие остановлено"
                );
                next = Instant::now() + std::time::Duration::from_secs(3)
            }
            if i % 10 == 0 {
                (w.notify)(format!("Сжатие и проверка  ·  {} / {}", i + 1, paths.len()));
            }
            ensure!(
                free(&g.root)? > p.metadata()?.len() * 2 + 256 * MIB as u64,
                "Недостаточно свободного места"
            );
            match file_operation(g, &root, p, *m, None, Some(&mut j)) {
                Ok(true) => changed += 1,
                Ok(false) => skipped += 1,
                Err(e) => {
                    bail!(
                        "Остановлено на {} · {e}",
                        p.file_name().unwrap().to_string_lossy()
                    )
                }
            }
        }
        drop(j);
        if changed == 0 {
            fs::remove_file(&log)?;
        }
    } else {
        let mut remaining = vec![];
        let text = fs::read_to_string(&log)?;
        for (i, line) in text.lines().enumerate() {
            if i % 50 == 0 {
                ensure!(
                    !crate::protection::checker() && !library::running(g.play_root()),
                    "Игра или проверка запущена"
                )
            }
            w.check()?;
            if i % 10 == 0 {
                (w.notify)(format!("Распаковка и проверка  ·  {}", i + 1));
            }
            let e: Entry = serde_json::from_str(line)?;
            ensure!(
                e.rel
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
                "Повреждён журнал"
            );
            let p = g.root.join(&e.rel);
            ensure!(
                free(&g.root)? > e.len + 128 * MIB as u64,
                "Недостаточно места для восстановления"
            );
            match file_operation(g, &root, &p, e.mode, Some(&e), None) {
                Ok(true) => changed += 1,
                Ok(false) => skipped += 1,
                Err(_) => {
                    remaining.push(line);
                    failures += 1
                }
            }
        }
        if remaining.is_empty() {
            fs::remove_file(log)?;
            g.plan = None;
        } else {
            let mut temp = tempfile::NamedTempFile::new_in(library::home())?;
            writeln!(temp, "{}", remaining.join("\n"))?;
            temp.persist(log)?;
        }
    }
    if job == Job::Pack {
        g.size_after = Some(total(&g.root)?);
    }
    Ok(format!(
        "Готово  ·  изменено {changed}  ·  пропущено {skipped}  ·  ошибок {failures}"
    ))
}
pub fn total(root: &Path) -> Result<u64> {
    let mut n = 0;
    for e in WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            !e.file_type().is_dir()
                || e.path()
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
        })
    {
        let e = e?;
        if e.file_type().is_file()
            && e.path().symlink_metadata()?.file_attributes()
                & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE)
                == 0
        {
            n += win::stored_bytes(e.path())?;
        }
    }
    Ok(n)
}
fn sync_owner(g: &mut Game) -> Result<()> {
    if let Some(owner) = &g.workshop_owner {
        let parent = library::load()?
            .into_iter()
            .find(|x| &x.root == owner)
            .context("Добавьте основную игру")?;
        ensure!(
            parent.maps().as_ref() == Some(&g.root),
            "Папка мастерской изменилась"
        );
        ensure!(
            parent.protection().is_none(),
            "Сначала проверьте предупреждение основной игры"
        );
        g.coverage = parent.coverage;
        g.passes = parent.passes;
        g.traces = parent.traces;
        g.first_seen = parent.first_seen;
        g.limited = parent.limited;
        g.guard = parent.guard;
    }
    Ok(())
}
fn history(g: &Game) -> Result<BTreeMap<String, Heat>> {
    let path = if let Some(root) = &g.workshop_owner {
        Game {
            root: root.clone(),
            ..Default::default()
        }
        .file("heat")
    } else {
        g.file("heat")
    };
    if !path.exists() {
        return Ok(Default::default());
    }
    let map: BTreeMap<String, Heat> = serde_json::from_slice(&fs::read(path)?)?;
    Ok(if g.workshop_owner.is_some() {
        map.into_iter()
            .filter_map(|(k, v)| Some((k.strip_prefix(r"@workshop\")?.to_string(), v)))
            .collect()
    } else {
        map
    })
}
fn cold_file(g: &Game, key: &str, m: &fs::Metadata, map: &BTreeMap<String, Heat>) -> bool {
    if !g.enough() || map.contains_key(key) {
        return false;
    }
    if g.workshop_owner.is_some() {
        let Some((id, _)) = key.split_once('\\') else {
            return false;
        };
        let prefix = format!("{id}\\");
        if !id.chars().all(|x| x.is_ascii_digit())
            || map
                .range(prefix.clone()..)
                .next()
                .is_some_and(|(k, _)| k.starts_with(&prefix))
        {
            return false;
        }
    }
    let stamp = m.creation_time().max(m.last_write_time()) / 10_000_000;
    stamp < g.first_seen + 11644473600
}
fn inventory(g: &Game, items: &[Candidate], plan: &Plan, w: &Work) -> Result<()> {
    use std::collections::HashMap;
    let lookup: HashMap<_, _> = items.iter().map(|c| (c.path.as_path(), c.access)).collect();
    let mut tmp = tempfile::NamedTempFile::new_in(library::home())?;
    tmp.write_all(&[0xef, 0xbb, 0xbf])?;
    let mut out = csv::WriterBuilder::new()
        .delimiter(b';')
        .from_writer(tmp.as_file_mut());
    out.write_record([
        "Папка",
        "Путь",
        "Байт",
        "Чтений",
        "Прочитано байт",
        "Записей",
        "История",
        "Рекомендация",
        "Учтено секунд",
        "Запусков",
    ])?;
    for mut game in std::iter::once(g.clone()).chain(g.workshop()) {
        game.first_seen = g.first_seen;
        game.coverage = g.coverage;
        game.passes = g.passes;
        game.limited = g.limited;
        let is_child = game.root != g.root;
        let map = history(&game)?;
        for e in WalkDir::new(&game.root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0
                    || !e.file_type().is_dir()
                    || e.path()
                        .symlink_metadata()
                        .is_ok_and(|m| m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
            })
        {
            w.check()?;
            let e = match e {
                Ok(e) => e,
                Err(err) => {
                    out.write_record([
                        "Ошибка",
                        &format!("'{err}"),
                        "",
                        "",
                        "",
                        "",
                        "Нет доступа",
                        "",
                        "",
                        "",
                    ])?;
                    continue;
                }
            };
            if e.file_type().is_dir() {
                continue;
            }
            let rel = e.path().strip_prefix(&game.root)?;
            let key = rel.to_string_lossy().to_lowercase();
            let Ok(m) = e.path().symlink_metadata() else {
                out.write_record([
                    "Ошибка",
                    &format!(".\\{key}"),
                    "",
                    "",
                    "",
                    "",
                    "Нет метаданных",
                    "",
                    "",
                    "",
                ])?;
                continue;
            };
            let h = map.get(&key);
            let cold = cold_file(&game, &key, &m, &map);
            let history = if h.is_some() {
                "Замечен"
            } else if cold {
                "Не замечен за время записи"
            } else {
                "Недостаточно данных"
            };
            let tip = if excluded(rel) || crate::protection::marker(&key).is_some() {
                "Служебный или исключённый файл"
            } else if !safe_attrs(m.file_attributes()) || !m.is_file() {
                "Специальные атрибуты или ссылка"
            } else if h.is_some_and(|v| v.writes > 0) {
                "Оставить · запись"
            } else if access(h, g.traces).is_none() {
                "Оставить · высокая нагрузка"
            } else if g.cold() && !cold {
                "Нет оснований для сильного сжатия"
            } else if is_child {
                "Открыть профиль мастерской"
            } else if m.len() < if plan.deep.is_some() { 8192 } else { 65536 } {
                "Маленький файл"
            } else if !lookup.contains_key(e.path()) {
                "Не прошёл пробу или проверку доступа"
            } else if cold {
                "Кандидат на плотное сжатие"
            } else if matches!(access(h, g.traces), Some(Access::Frequent)) {
                "Быстрый режим или пропуск"
            } else if matches!(access(h, g.traces), Some(Access::Rare)) {
                "Редкие обращения · подбор"
            } else {
                "Сравнить методы"
            };
            out.serialize((
                format!("Игра · {}", game.name),
                format!(".\\{}", rel.display()),
                m.len(),
                h.map(|q| q.reads),
                h.map(|q| q.bytes),
                h.map(|q| q.writes),
                history,
                tip,
                g.coverage,
                g.passes,
            ))?;
        }
    }
    out.flush()?;
    drop(out);
    tmp.persist(g.file("inventory.csv"))?;
    Ok(())
}
#[cfg(test)]
mod selection {
    use super::*;
    #[test]
    fn individual() {
        let mut h = Heat {
            reads: 1,
            windows: 1,
            ..Default::default()
        };
        assert_eq!(access(None, 30), Some(Access::Unknown));
        assert_eq!(access(Some(&h), 1), Some(Access::Regular));
        assert_eq!(access(Some(&h), 3), Some(Access::Rare));
        h.reads = 12;
        assert_eq!(access(Some(&h), 3), Some(Access::Frequent));
        h.writes = 1;
        assert_eq!(access(Some(&h), 3), None);
        h.writes = 0;
        h.reads = 100;
        assert_eq!(access(Some(&h), 3), None);
        let mut p = Plan {
            selected: Some(1),
            budget: 4.,
            tail: 1.,
            ..Default::default()
        };
        for (i, code) in [None, Some(0), Some(2), Some(3), Some(1)]
            .into_iter()
            .enumerate()
        {
            p.trials.push(Trial {
                code,
                saved: i as f64 / 10.,
                speed: 500.,
                p95: 100.,
                repeat: 1.,
                ..Default::default()
            });
        }
        assert_eq!(p.mode_for(Access::Rare), Some(1));
        assert_eq!(p.mode_for(Access::Frequent), Some(0));
        p.trials[1].p95 = 160.;
        assert_eq!(p.mode_for(Access::Frequent), None);
    }
}
