use crate::{
    library::{self, Game},
    wide,
};
use anyhow::{Context, Result, bail, ensure};
use ferrisetw::{
    EventRecord, GUID, SchemaLocator,
    parser::Parser,
    provider::{EventFilter, Provider},
    trace::UserTrace,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{BufWriter, Read, Write},
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, QueryDosDeviceW},
    System::Threading::CREATE_NO_WINDOW,
};
#[derive(Clone, Serialize, Deserialize, Default, Debug)]
#[serde(default)]
pub struct Stats {
    pub native: bool,
    /// Full native Present intervals starting at least 65 seconds after the first Present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_65: Option<Box<Stats>>,
    /// External GVA and its saved changes, measured after unmount.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trial_bytes: Option<u64>,
    pub n: usize,
    pub seconds: f64,
    pub avg: f64,
    pub low: f64,
    pub min: f64,
    pub max: f64,
    pub p95: f64,
    pub p99: f64,
    pub input: Option<f64>,
    pub clicks: usize,
    pub display: Option<f64>,
    pub exe: String,
    pub screen: crate::display::Screen,
}
#[derive(Clone, Serialize, Deserialize, Default, Debug)]
pub struct Heat {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default)]
    pub windows: u32,
    pub reads: u64,
    pub bytes: u64,
    pub writes: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub regions: BTreeMap<u64, u16>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub regions_32k: BTreeMap<u64, u32>,
}
const REGION_SHIFT: u32 = 18;
const PAGE_SHIFT: u32 = 15;
const PAGES_PER_REGION: usize = 1 << (REGION_SHIFT - PAGE_SHIFT);
const MAX_READ_REGIONS: u64 = 16;
const MAX_FILE_REGIONS: usize = 4096;
const MAX_TOTAL_REGIONS: usize = 32768;

// Keep separate limits for the two resolutions, covering the same maximum
// byte range. These counters are shared by all files in one observation.
#[derive(Default)]
struct Counts {
    regions: usize,
    pages: usize,
}

fn add_hit<T: Copy>(
    map: &mut BTreeMap<u64, T>,
    total: &mut usize,
    scale: usize,
    idx: u64,
    count: T,
    add: fn(T, T) -> T,
) -> bool {
    use std::collections::btree_map::Entry;
    let full = map.len() >= MAX_FILE_REGIONS * scale || *total >= MAX_TOTAL_REGIONS * scale;
    match map.entry(idx) {
        Entry::Occupied(mut entry) => {
            let hits = entry.get_mut();
            *hits = add(*hits, count);
        }
        Entry::Vacant(_) if full => return false,
        Entry::Vacant(entry) => {
            entry.insert(count);
            *total += 1;
        }
    }
    true
}

impl Heat {
    // Both live observations and the merged history bound distinct regions,
    // never the number of hits on a region that is already tracked.
    fn add_region(&mut self, total: &mut Counts, idx: u64, count: u16) -> bool {
        add_hit(
            &mut self.regions,
            &mut total.regions,
            1,
            idx,
            count,
            u16::saturating_add,
        )
    }

    fn add_page(&mut self, total: &mut Counts, idx: u64, count: u32) -> bool {
        add_hit(
            &mut self.regions_32k,
            &mut total.pages,
            PAGES_PER_REGION,
            idx,
            count,
            u32::saturating_add,
        )
    }

    fn record_read(&mut self, total: &mut Counts, offset: Option<u64>, len: Option<u32>) -> bool {
        self.reads += 1;
        let Some(len) = len else { return false };
        if len == 0 {
            return true;
        }
        self.bytes += u64::from(len);
        let Some(offset) = offset else { return false };
        let Some(last) = offset.checked_add(u64::from(len) - 1) else {
            return false;
        };
        let first = offset >> REGION_SHIFT;
        let last_region = last >> REGION_SHIFT;
        let end = last_region.min(first + MAX_READ_REGIONS - 1);
        let mut complete = end == last_region;
        for idx in first..=end {
            // A skipped new region can be followed by a known one.
            complete &= self.add_region(total, idx, 1);
        }
        // Inclusive last byte. Each touched page gets exactly one hit per
        // read, even for an unaligned request crossing a region boundary.
        let last_page = (last >> PAGE_SHIFT).min((end + 1) * PAGES_PER_REGION as u64 - 1);
        for page in (offset >> PAGE_SHIFT)..=last_page {
            complete &= self.add_page(total, page, 1);
        }
        complete
    }
}
// One budget across all swap chains. 131072 f64 samples are 1 MiB of
// frame times, enough for over 1400 presents/s during a 90-second capture.
const MAX_FRAMES: usize = 131_072;
const MAX_CHAINS: usize = 64;

#[derive(Default)]
struct Average {
    sum: f64,
    count: usize,
}
impl Average {
    fn add(&mut self, value: f64) {
        self.sum += value;
        self.count += 1;
    }
    fn mean(&self) -> Option<f64> {
        (self.count != 0).then(|| self.sum / self.count as f64)
    }
}
#[derive(Default)]
struct Stream {
    frames: Vec<f64>,
    input: Average,
    display: Average,
}

fn stats(input: impl Read, pid: u32) -> Result<Stats> {
    let mut r = csv::ReaderBuilder::new().flexible(true).from_reader(input);
    let h = r.headers()?;
    let col = |names: &[&str]| {
        h.iter().position(|k| {
            names
                .iter()
                .any(|v| k.trim_start_matches('\u{feff}').eq_ignore_ascii_case(v))
        })
    };
    let dt =
        col(&["MsBetweenPresents", "FrameTime"]).context("PresentMon не передал время кадра")?;
    let swap = col(&["SwapChainAddress"]);
    let process = col(&["ProcessID"]);
    let input = col(&["MsClickToPhotonLatency", "ClickToPhotonLatency"]);
    let display = col(&["DisplayLatency", "MsDisplayLatency", "MsUntilDisplayed"]);
    let mut streams: HashMap<Box<[u8]>, Stream> = HashMap::new();
    let mut row = csv::ByteRecord::new();
    let mut total = 0;
    while r.read_byte_record(&mut row)? {
        let text = |i| std::str::from_utf8(row.get(i)?.trim_ascii()).ok();
        if let Some(i) = process {
            if text(i).and_then(|s| s.parse::<u32>().ok()) != Some(pid) {
                continue;
            }
        }
        let val = |i: Option<usize>| {
            i.and_then(|j| text(j)?.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v > 0.)
        };
        let Some(d) = val(Some(dt)) else { continue };
        let key = swap
            .and_then(|i| row.get(i))
            .unwrap_or_default()
            .trim_ascii();
        if total >= MAX_FRAMES
            || key.len() > 64
            || (streams.len() >= MAX_CHAINS && !streams.contains_key(key))
        {
            // Drain the child's pipe. A truncated prefix would bias the lows
            // and could select the wrong primary swap chain.
            std::io::copy(&mut r.into_inner(), &mut std::io::sink())?;
            bail!("Превышен лимит кадров или цепочек PresentMon. Замер не сохранён.");
        }
        let a = if let Some(stream) = streams.get_mut(key) {
            stream
        } else {
            streams.entry(key.into()).or_default()
        };
        total += 1;
        a.frames.push(d);
        if let Some(x) = val(input) {
            a.input.add(x)
        }
        if let Some(x) = val(display) {
            a.display.add(x)
        }
    }
    let Some(s) = streams.into_values().max_by_key(|s| s.frames.len()) else {
        bail!("Нет кадров для выбранной игры")
    };
    frame_stats(s, None, 30.)
}

const TICKS_PER_SEC: u64 = 10_000_000;
const FROM_65: u64 = 65 * TICKS_PER_SEC;

fn frame_stats(mut s: Stream, ticks: Option<u64>, min_seconds: f64) -> Result<Stats> {
    let n = s.frames.len();
    let seconds = ticks.map_or_else(
        || s.frames.iter().sum::<f64>() / 1000.,
        |t| t as f64 / TICKS_PER_SEC as f64,
    );
    ensure!(
        n >= 300 && seconds >= min_seconds,
        "Мало кадров. Дождитесь 90 секунд игрового процесса."
    );
    // Two in-place partitions give exact nearest-rank percentiles. The
    // slowest ceil(n/100) frames include p99 only when n % 100 != 0.
    let p99_idx = (n * 99).div_ceil(100) - 1;
    let (lower, p99, _) = s.frames.select_nth_unstable_by(p99_idx, f64::total_cmp);
    let p99 = *p99;
    let p95 = *lower
        .select_nth_unstable_by((n * 95).div_ceil(100) - 1, f64::total_cmp)
        .1;
    let fastest = lower.iter().copied().fold(f64::INFINITY, f64::min);
    let tail = &s.frames[n - n.div_ceil(100)..];
    let slowest = tail.iter().copied().fold(0., f64::max);
    Ok(Stats {
        n,
        seconds,
        avg: n as f64 / seconds,
        low: 1000. / (tail.iter().sum::<f64>() / tail.len() as f64),
        min: 1000. / slowest,
        max: 1000. / fastest,
        p95,
        p99,
        input: s.input.mean(),
        clicks: s.input.count,
        display: s.display.mean(),
        ..Default::default()
    })
}

fn native_stats(frames: Vec<f64>, exe: &Path, screen: crate::display::Screen) -> Result<Stats> {
    let log = std::env::var_os("GAMECOMPRESS_FRAME_LOG").map(PathBuf::from);
    native_report(frames, exe, screen, log.as_deref())
}

fn native_report(
    mut frames: Vec<f64>,
    exe: &Path,
    screen: crate::display::Screen,
    log: Option<&Path>,
) -> Result<Stats> {
    frames.retain(|d| d.is_finite() && *d > 0.);
    ensure!(frames.len() <= MAX_FRAMES, "Превышен лимит кадров");
    // Native intervals come from integer 100 ns timestamps. Recover each
    // delta before summation so 65.0000000 s cannot drift across a frame.
    let ticks = |ms: f64| (ms * 10_000.).round() as u64;
    let mut elapsed = 0u64;
    let mut split = 0;
    let mut skipped = 0;
    for (i, &ms) in frames.iter().enumerate() {
        let start = elapsed;
        let dt = ticks(ms);
        ensure!(dt > 0, "Некорректный интервал Present");
        elapsed = elapsed
            .checked_add(dt)
            .context("Слишком длинная запись FPS")?;
        if start < FROM_65 {
            split = i + 1;
            skipped = elapsed;
        }
    }

    // frame_stats partitions its input in place. Both the CSV and the suffix
    // must use the original chronological order.
    if let Some(path) = log {
        ensure!(
            path.is_absolute(),
            "Укажите полный путь в GAMECOMPRESS_FRAME_LOG"
        );
        let file = std::fs::File::create_new(path)
            .context("Не удалось создать журнал FPS. Укажите новый файл")?;
        let mut out = BufWriter::new(file);
        writeln!(out, "frame,start_100ns,end_100ns,frame_ms,from_65")?;
        let mut start = 0u64;
        for (i, &ms) in frames.iter().enumerate() {
            let end = start + ticks(ms);
            writeln!(
                out,
                "{},{start},{end},{ms:.4},{}",
                i + 1,
                u8::from(i >= split)
            )?;
            start = end;
        }
        out.flush()?;
    }
    let summarize = |frames, duration, min_seconds| -> Result<Stats> {
        let stream = Stream {
            frames,
            ..Default::default()
        };
        Ok(Stats {
            native: true,
            exe: exe.file_name().unwrap_or_default().to_string_lossy().into(),
            screen: screen.clone(),
            ..frame_stats(stream, Some(duration), min_seconds)?
        })
    };
    // Keep a useful full measurement when a late first Present, early exit
    // or long stall leaves insufficient independent data after 65 seconds.
    let from_65 = if frames.len() - split >= 300 && elapsed - skipped >= 20 * TICKS_PER_SEC {
        Some(Box::new(summarize(
            frames[split..].to_vec(),
            elapsed - skipped,
            20.,
        )?))
    } else {
        None
    };
    let mut stats = summarize(frames, elapsed, 30.)?;
    stats.from_65 = from_65;
    Ok(stats)
}

type History = Arc<Mutex<BTreeMap<String, Heat>>>;

// Inspect only freshly observed relative names, once per merge. Never open
// game data or follow a reparse point to determine a size.
fn observed_size(root: &Path, key: &str, checked: &mut HashSet<PathBuf>) -> Option<u64> {
    if !root.is_absolute()
        || key.contains([':', '/', '\0'])
        || key
            .split('\\')
            .any(|p| p.is_empty() || p.ends_with(['.', ' ']))
    {
        return None;
    }
    let path = root.join(key);
    let parents: Vec<_> = path
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.is_absolute() && !checked.contains(*dir))
        .collect();
    for dir in parents.into_iter().rev() {
        let meta = dir.symlink_metadata().ok()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return None;
        }
        checked.insert(dir.to_owned());
    }
    let meta = path.symlink_metadata().ok()?;
    (meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
        .then_some(meta.len())
}

fn merge(g: &mut Game, hits: &BTreeMap<String, Heat>, mut incomplete: bool) -> Result<()> {
    let mut map: BTreeMap<String, Heat> = if g.file("heat").exists() {
        serde_json::from_slice(&std::fs::read(g.file("heat"))?)?
    } else {
        BTreeMap::new()
    };

    let mut total = Counts::default();
    // Preserve existing entries in older profiles even if they exceeded a cap.
    for h in map.values() {
        total.regions += h.regions.len();
        total.pages += h.regions_32k.len();
        incomplete |= h.regions.len() > MAX_FILE_REGIONS
            || h.regions_32k.len() > MAX_FILE_REGIONS * PAGES_PER_REGION;
    }
    incomplete |=
        total.regions > MAX_TOTAL_REGIONS || total.pages > MAX_TOTAL_REGIONS * PAGES_PER_REGION;
    let mut checked = HashSet::new();
    let mut workshop = None;
    for (path, item) in hits.iter() {
        let h = map.entry(path.clone()).or_default();
        h.windows = h.windows.saturating_add(1);
        h.reads += item.reads;
        h.writes += item.writes;
        h.bytes += item.bytes;
        for (&idx, &count) in &item.regions {
            incomplete |= !h.add_region(&mut total, idx, count);
        }
        if !item.regions_32k.is_empty() {
            let size = if let Some(key) = path.strip_prefix(r"@workshop\") {
                workshop
                    .get_or_insert_with(|| g.maps())
                    .as_deref()
                    .and_then(|root| observed_size(root, key, &mut checked))
            } else {
                observed_size(&g.root, path, &mut checked)
            };
            if size != h.size {
                // Never give offsets from the old version a fresh size tag.
                total.pages -= h.regions_32k.len();
                h.regions_32k.clear();
                h.size = size;
            }
        }
        for (&idx, &count) in &item.regions_32k {
            incomplete |= !h.add_page(&mut total, idx, count);
        }
    }
    g.limited |= incomplete;
    if !hits.is_empty() {
        library::save(&g.file("heat"), &map)?;
        if !incomplete {
            g.traces = g.traces.saturating_add(1);
        }
        g.observed = map.len();
        g.reads = map.values().map(|v| v.reads).sum();
        g.writes = map.values().map(|v| v.writes).sum();
        if !g.changed() {
            g.plan = None;
        }
    }

    Ok(())
}
pub struct Watcher {
    pub root: std::path::PathBuf,
    pub pid: u32,
    heat: History,
    trace: UserTrace,
    started: Instant,
    overflow: Arc<AtomicBool>,
}
impl Watcher {
    pub fn start(g: &Game, pid: u32) -> Option<Self> {
        let heat = History::default();
        let overflow = Arc::new(AtomicBool::new(false));
        let trace = observe(g, pid, heat.clone(), overflow.clone())?;
        Some(Self {
            root: g.root.clone(),
            pid,
            heat,
            trace,
            started: Instant::now(),
            overflow,
        })
    }
    pub fn stop(self, g: &mut Game) -> Result<()> {
        let elapsed = self.started.elapsed().as_secs();
        let stopped = self.trace.stop().is_ok();
        let map = self
            .heat
            .lock()
            .map_err(|_| anyhow::anyhow!("Нет событий"))?;
        let useful = map.values().any(|v| v.reads > 0);
        merge(g, &map, !stopped || self.overflow.load(Ordering::Relaxed))?;
        if useful && elapsed >= 60 && stopped && !g.limited {
            if g.first_seen == 0 {
                g.first_seen = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_secs()
                    .saturating_sub(elapsed);
            }
            g.coverage += elapsed;
            if g.last_pid != self.pid {
                g.passes += 1;
                g.last_pid = self.pid
            }
        }
        Ok(())
    }
}
fn observe(g: &Game, pid: u32, heat: History, overflow: Arc<AtomicBool>) -> Option<UserTrace> {
    let dos = g.root.to_str()?.to_lowercase();
    let mut buf = [0u16; 512];
    let n = unsafe { QueryDosDeviceW(wide(dos.get(..2)?).as_ptr(), buf.as_mut_ptr(), 512) };
    if n == 0 {
        return None;
    }
    let nt = String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0)?]).to_lowercase()
        + &dos[2..]
        + r"\";
    let dos = dos + r"\";
    let maps = g.maps().map(|p| {
        let drive = p.to_string_lossy().to_lowercase() + r"\";
        let native = nt.trim_end_matches(&dos[2..]).to_string() + &drive[2..];
        (drive, native)
    });
    let mut handles = HashMap::<u64, String>::new();
    let mut regions = Counts::default();
    let provider = Provider::by_guid(GUID::from_u128(0xedd08927_9cc4_4e65_b970_c2560fb5c289))
        .any(0x3a0)
        .add_filter(EventFilter::ByProcessIds(vec![pid]))
        .add_filter(EventFilter::ByEventIds(vec![12, 14, 15, 16]))
        .add_callback(move |ev: &EventRecord, schemas: &SchemaLocator| {
            if ev.process_id() != pid {
                return;
            }
            let Ok(schema) = schemas.event_schema(ev) else {
                return;
            };
            let p = Parser::create(ev, &schema);
            let Ok(id) = p
                .try_parse::<u64>("FileObject")
                .or_else(|_| p.try_parse::<u32>("FileObject").map(u64::from))
            else {
                return;
            };
            match ev.event_id() {
                12 => {
                    handles.remove(&id);
                    let Ok(s) = p.try_parse::<String>("FileName") else {
                        return;
                    };
                    let s = s.to_lowercase();
                    let key =
                        if let Some(path) = s.strip_prefix(&nt).or_else(|| s.strip_prefix(&dos)) {
                            path.to_string()
                        } else if let Some(path) = maps
                            .as_ref()
                            .and_then(|(d, n)| s.strip_prefix(d).or_else(|| s.strip_prefix(n)))
                        {
                            format!(r"@workshop\{path}")
                        } else {
                            return;
                        };
                    if handles.len() >= 8192 {
                        overflow.store(true, Ordering::Relaxed);
                        return;
                    }
                    if let Ok(mut map) = heat.lock() {
                        if map.len() >= 50000 && !map.contains_key(&key) {
                            overflow.store(true, Ordering::Relaxed);
                            return;
                        }
                        // Even a map opened through file mapping must not be tagged as unused.
                        map.entry(key.clone()).or_default();
                    }
                    handles.insert(id, key);
                }
                14 => {
                    handles.remove(&id);
                }
                15 | 16 => {
                    if let Some(path) = handles.get(&id) {
                        if let Ok(mut map) = heat.lock() {
                            let Some(hit) = map.get_mut(path) else {
                                overflow.store(true, Ordering::Relaxed);
                                return;
                            };
                            if ev.event_id() == 15 {
                                if !hit.record_read(
                                    &mut regions,
                                    p.try_parse::<u64>("ByteOffset").ok(),
                                    p.try_parse::<u32>("IOSize").ok(),
                                ) {
                                    overflow.store(true, Ordering::Relaxed);
                                }
                            } else {
                                hit.writes += 1
                            }
                        }
                    }
                }
                _ => {}
            }
        })
        .build();
    UserTrace::new()
        .named(format!("GameCompress_IO_{}_{}", std::process::id(), pid))
        .stop_if_exist(false)
        .enable(provider)
        .start_and_process()
        .ok()
}
fn presentmon(
    pid: u32,
    exe: &Path,
    screen: crate::display::Screen,
    stop: &AtomicBool,
    progress: impl Fn(u64),
    denied: impl FnOnce(),
) -> Result<Stats> {
    ensure!(pid != 0, "Игра закрыта");
    ensure!(!stop.load(Ordering::Relaxed), "Замер отменён");
    let pm = std::env::current_exe()?.with_file_name("PresentMon.exe");
    ensure!(
        pm.is_file(),
        "Не найден PresentMon.exe рядом с GameCompress"
    );
    let tag = format!("GameCompress_FPS_{}_{}", std::process::id(), pid);
    let mut child = Command::new(&pm)
        .creation_flags(CREATE_NO_WINDOW)
        .args([
            "--process_id",
            &pid.to_string(),
            "--session_name",
            &tag,
            "--timed",
            "90",
            "--terminate_after_timed",
            "--terminate_on_proc_exit",
            "--output_stdout",
            "--no_console_stats",
            "--no_track_gpu",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let output = child.stdout.take().unwrap();
    let reader = thread::spawn(move || stats(output, pid));
    let start = Instant::now();
    let mut exited = false;
    let code = loop {
        if let Some(status) = child.try_wait()? {
            break status.code();
        }
        if stop.load(Ordering::Relaxed) || start.elapsed().as_secs() > 110 {
            let _ = Command::new(&pm)
                .creation_flags(CREATE_NO_WINDOW)
                .args(["--session_name", &tag, "--terminate_existing_session"])
                .output();
            let _ = child.wait();
            exited = true;
            break None;
        }
        progress(start.elapsed().as_secs());
        thread::sleep(Duration::from_secs(1));
    };
    let res = reader
        .join()
        .map_err(|_| anyhow::anyhow!("Ошибка чтения кадров"))?;
    ensure!(!exited, "Замер отменён");
    if code == Some(6) {
        denied();
        bail!(
            "ETW недоступна. Закройте лаунчер через трей и запустите от администратора либо используйте группу «Пользователи журналов производительности»."
        )
    }
    ensure!(code == Some(0), "PresentMon завершился с кодом {code:?}");
    let mut stats = res?;
    stats.screen = screen;
    stats.exe = exe.file_name().unwrap_or_default().to_string_lossy().into();
    Ok(stats)
}

/// Frame metrics only. File I/O on the GVA mount must not train the original
/// installation's heat map.
pub fn capture_gva(
    pid: u32,
    exe: &Path,
    screen: crate::display::Screen,
    stop: Arc<AtomicBool>,
    notify: impl Fn(String),
    native: bool,
) -> Result<Stats> {
    if native {
        return native_stats(
            crate::native_fps::capture(pid, &stop, &notify)?,
            exe,
            screen,
        );
    }
    presentmon(
        pid,
        exe,
        screen,
        &stop,
        |elapsed| notify(format!("Замер GVA  ·  {elapsed} / 90 с")),
        || {},
    )
}

pub fn capture(
    g: &mut Game,
    pid: u32,
    stop: &AtomicBool,
    notify: &dyn Fn(String),
) -> Result<String> {
    ensure!(!crate::protection::guarded(g), crate::protection::NOTICE);
    let exe = library::image(pid)
        .filter(|p| library::under(p, &g.root))
        .context("Игра закрыта")?;
    let screen = crate::display::current();
    if !g.fps_presentmon {
        let interrupted = AtomicBool::new(false);
        let intervals = crate::native_fps::capture(pid, stop, &|message| {
            if !library::foreground().is_some_and(|(fg, _)| fg == pid) {
                interrupted.store(true, Ordering::Relaxed);
                stop.store(true, Ordering::Relaxed);
            }
            notify(message)
        });
        let lost_focus = interrupted.load(Ordering::Relaxed)
            || !library::foreground().is_some_and(|(fg, _)| fg == pid);
        let end = crate::display::current();
        ensure!(
            !lost_focus
                && screen.id == end.id
                && screen.width == end.width
                && screen.height == end.height
                && screen.hz == end.hz,
            "Фокус или режим монитора изменился. Замер не сохранён."
        );
        let intervals = intervals?;
        return Ok(store_stats(g, native_stats(intervals, &exe, screen)?));
    }
    let watch = g.watch;
    let watcher = if watch { Watcher::start(g, pid) } else { None };
    let result = presentmon(
        pid,
        &exe,
        screen,
        stop,
        |elapsed| {
            if let Some(w) = &watcher {
                let count = w.heat.lock().map(|m| m.len()).unwrap_or(0);
                notify(format!(
                    "Замер  ·  {elapsed} / 90 с  ·  файлов с обращениями {count}"
                ));
            } else {
                notify(format!("Замер  ·  {elapsed} / 90 с"));
            }
        },
        || {
            if watch {
                g.fault = Some("PresentMon не получил доступ к ETW. Проверьте разрешения Windows. Связь с античитом не установлена.".into());
                g.watch = false;
            }
        },
    );
    let profile = watcher.map(|w| {
        let incomplete = w.trace.stop().is_err() || w.overflow.load(Ordering::Relaxed);
        (w.heat, incomplete)
    });
    let msg = store_stats(g, result?);
    if let Some((heat, incomplete)) = profile {
        let hits = heat.lock().map_err(|_| anyhow::anyhow!("Ошибка профиля"))?;
        merge(g, &hits, incomplete)?;
        Ok(format!("{msg}  ·  файлов в замере {}", hits.len()))
    } else if watch {
        g.fault = Some("Не удалось открыть сессию ETW для файлов. Причиной могут быть права Windows или другая сессия.".into());
        g.watch = false;
        Ok(format!("{msg}  ·  ETW файлов недоступна"))
    } else {
        Ok(msg)
    }
}

fn store_stats(g: &mut Game, stats: Stats) -> String {
    let msg = format!("{:.1} FPS  ·  {:.1} FPS 1% low", stats.avg, stats.low);
    if g.changed() {
        g.after = Some(stats);
    } else {
        g.before = Some(stats);
        g.plan = None;
    }
    msg
}

#[cfg(test)]
mod tests {
    use super::*;
    const REGION: u32 = 1 << REGION_SHIFT;
    const PAGE: u32 = 1 << PAGE_SHIFT;

    #[test]
    fn precise_reads_cover_each_page_once_and_preserve_legacy_profiles() -> Result<()> {
        let mut h: Heat =
            serde_json::from_str(r#"{"reads":1,"bytes":1,"writes":0,"regions":{"0":1}}"#)?;
        assert!(h.regions_32k.is_empty() && h.size.is_none());
        assert!(serde_json::to_value(&h)?.get("regions_32k").is_none());
        let mut total = Counts {
            regions: 1,
            pages: 0,
        };
        assert!(h.record_read(&mut total, Some(u64::from(REGION - 1)), Some(2)));
        assert!(h.record_read(&mut total, Some(u64::from(REGION)), Some(PAGE)));
        assert_eq!(h.regions, BTreeMap::from([(0, 2), (1, 2)]));
        assert_eq!(h.regions_32k, BTreeMap::from([(7, 1), (8, 2)]));
        assert_eq!((total.regions, total.pages), (2, 2));
        assert!(!h.record_read(&mut total, Some(u64::MAX), Some(2)));
        assert_eq!(total.pages, 2);
        Ok(())
    }

    #[test]
    fn page_limits_preserve_hits_and_saturate() {
        for (used, pages) in [
            (
                MAX_FILE_REGIONS * PAGES_PER_REGION,
                MAX_FILE_REGIONS * PAGES_PER_REGION,
            ),
            (1, MAX_TOTAL_REGIONS * PAGES_PER_REGION),
        ] {
            let mut total = Counts { regions: 0, pages };
            let mut h = Heat {
                regions_32k: (1..=used as u64).map(|id| (id, u32::MAX - 1)).collect(),
                ..Default::default()
            };
            assert!(!h.record_read(&mut total, Some(0), Some(2 * PAGE)));
            assert!(h.record_read(&mut total, Some(u64::from(PAGE)), Some(PAGE)));
            assert_eq!(h.regions_32k[&1], u32::MAX);
            assert!(!h.regions_32k.contains_key(&0));
            assert_eq!(total.pages, pages);
        }
    }

    #[test]
    fn full_region_tables_still_count_known_reads() {
        for (used, regions) in [
            (MAX_FILE_REGIONS - 1, MAX_FILE_REGIONS - 1),
            (1, MAX_TOTAL_REGIONS - 1),
        ] {
            let mut heat = Heat {
                regions: (2..2 + used as u64).map(|id| (id, 1)).collect(),
                ..Default::default()
            };
            let mut total = Counts { regions, pages: 0 };
            let limit = regions + 1;
            // Region 0 fits, 1 does not, and 2 was already known.
            assert!(!heat.record_read(&mut total, Some(0), Some(3 * REGION)));
            assert_eq!(total.regions, limit);
            assert_eq!(heat.regions.len(), used + 1);
            assert!(!heat.regions.contains_key(&1));
            assert_eq!(heat.regions[&2], 2);
            assert!(heat.record_read(&mut total, Some(0), Some(1)));
            assert_eq!(heat.regions[&0], 2);
            assert_eq!(total.regions, limit);
        }
    }

    #[test]
    fn truncated_and_unknown_ranges_are_incomplete() {
        let mut heat = Heat::default();
        let mut total = Counts::default();
        let len = REGION * MAX_READ_REGIONS as u32;
        assert!(heat.record_read(&mut total, Some(0), Some(len)));
        assert!(!heat.record_read(&mut total, Some(1), Some(len)));
        assert_eq!(total.regions, MAX_READ_REGIONS as usize);
        assert_eq!(total.pages, MAX_READ_REGIONS as usize * PAGES_PER_REGION);
        assert_eq!(heat.regions[&0], 2);
        assert_eq!(heat.bytes, 2 * u64::from(len));
        assert!(!heat.record_read(&mut total, None, Some(1)));
        assert!(!heat.record_read(&mut total, Some(1), None));
        assert!(!heat.record_read(&mut total, Some(u64::MAX), Some(2)));
        assert!(heat.record_read(&mut total, None, Some(0)));
        assert_eq!(heat.reads, 6);
    }

    fn covered_game(name: &str) -> Game {
        Game {
            root: name.into(),
            coverage: 7200,
            passes: 3,
            first_seen: 1,
            ..Default::default()
        }
    }

    #[test]
    fn page_history_discards_offsets_after_resize() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut game = Game {
            root: tmp.path().to_owned(),
            ..Default::default()
        };
        let key = r"assets\map.bin";
        let file = game.root.join(key);
        std::fs::create_dir(file.parent().unwrap())?;
        let mut checked = HashSet::new();
        for path in [r"..\map.bin", r"\map.bin", r"C:\map.bin", "map.bin:stream"] {
            assert!(observed_size(&game.root, path, &mut checked).is_none());
        }
        assert!(checked.is_empty());
        for (size, page, expected) in [(64000, 1, 1), (64000, 1, 2), (100, 0, 1)] {
            std::fs::File::create(&file)?.set_len(size)?;
            let h = Heat {
                regions_32k: BTreeMap::from([(page, 1)]),
                ..Default::default()
            };
            merge(&mut game, &BTreeMap::from([(key.to_owned(), h)]), false)?;
            let saved: BTreeMap<String, Heat> =
                serde_json::from_slice(&std::fs::read(game.file("heat"))?)?;
            assert_eq!(saved[key].size, Some(size));
            assert_eq!(saved[key].regions_32k, BTreeMap::from([(page, expected)]));
        }
        Ok(())
    }

    #[test]
    fn merge_limits_history_and_keeps_known_counts() -> Result<()> {
        for files in [1, MAX_TOTAL_REGIONS / MAX_FILE_REGIONS] {
            let mut game = covered_game(&format!("merge-{files}"));
            let heat = Heat {
                regions: (1..=MAX_FILE_REGIONS as u64).map(|id| (id, 1)).collect(),
                ..Default::default()
            };
            let history = (0..files).map(|i| (i.to_string(), heat.clone())).collect();
            merge(&mut game, &history, false)?;
            assert!(game.enough());
            let mut hits = BTreeMap::from([(
                "0".into(),
                Heat {
                    regions: BTreeMap::from([(1, 2)]),
                    ..Default::default()
                },
            )]);
            if files == 1 {
                hits.get_mut("0").unwrap().regions.insert(0, 1);
            } else {
                hits.insert("new".into(), hits["0"].clone());
            }
            merge(&mut game, &hits, false)?;
            assert!(game.limited && !game.enough());
            assert_eq!(game.traces, 1);
            let saved: BTreeMap<String, Heat> =
                serde_json::from_slice(&std::fs::read(game.file("heat"))?)?;
            assert_eq!(saved["0"].regions[&1], 3);
            assert_eq!(saved["0"].regions.len(), MAX_FILE_REGIONS);
            assert!(saved.get("new").is_none_or(|h| h.regions.is_empty()));
        }
        Ok(())
    }

    #[test]
    fn incomplete_capture_cannot_certify_cold_regions() -> Result<()> {
        let mut game = covered_game("incomplete");
        let hits = BTreeMap::from([("map".into(), Heat::default())]);
        merge(&mut game, &hits, true)?;
        assert!(game.limited && !game.enough());
        assert_eq!(game.traces, 0);
        merge(&mut game, &hits, false)?;
        assert!(!game.enough());
        Ok(())
    }

    #[test]
    fn tail() {
        let mut s =
            "ProcessID,SwapChainAddress,MsBetweenPresents,MsClickToPhotonLatency,DisplayLatency\n"
                .to_owned();
        for i in 0..4000 {
            s += if i % 100 == 0 {
                "7,1,40,33,12\n"
            } else {
                "7,1,10,NA,12\n"
            }
        }
        s += "8,2,100,2,2\n7,5,50,5,6\n";
        let t = stats(s.as_bytes(), 7).unwrap();
        assert!(!t.native);
        assert_eq!(t.n, 4000);
        assert_eq!(t.low, 25.);
        assert_eq!(t.input, Some(33.));
        assert_eq!(t.clicks, 40);
        assert_eq!(t.display, Some(12.));
        assert_eq!(t.p99, 10.);
        assert!((t.avg - 97.087).abs() < 0.01);
    }

    #[test]
    fn byte_records_filter_pid_and_keep_only_primary_latencies() -> Result<()> {
        let mut csv = b"\xef\xbb\xbfApplication,ProcessID,SwapChainAddress,FrameTime,ClickToPhotonLatency,MsUntilDisplayed\n".to_vec();
        // A non-UTF-8 application name is irrelevant to the numeric fields.
        csv.extend(b"\xff,7,0x1,100,10,20\n".repeat(150));
        csv.extend(b"app,7,0x1,100,30,NA\n".repeat(150));
        csv.extend(b"app,7,0x1,NaN,999,999\napp,7,0x1,0,999,999\n");
        csv.extend(b"app,7,0x2,200,999,999\n".repeat(200));
        csv.extend(b"app,8,0x1,200,999,999\n".repeat(500));
        let t = stats(csv.as_slice(), 7)?;
        assert_eq!((t.n, t.clicks, t.seconds), (300, 300, 30.));
        assert_eq!((t.input, t.display), (Some(20.), Some(20.)));
        Ok(())
    }

    #[test]
    fn native_and_csv_match_sorted_reference() -> Result<()> {
        use std::fmt::Write;
        let old: Stats = serde_json::from_str(r#"{"n":300}"#)?;
        assert!(!old.native && old.from_65.is_none());
        for n in [300usize, 301, 399, 400, 401, 2345] {
            let mut csv = String::from("ProcessID,FrameTime\n");
            let mut frames = Vec::new();
            for i in 0..n {
                let d = 100 + (i * 43) % 303;
                writeln!(csv, "7,{d}")?;
                frames.push(d as f64);
            }
            let t = stats(csv.as_bytes(), 7)?;
            let mut intervals = frames.clone();
            intervals.extend([0., f64::NAN, -1., f64::INFINITY]);
            let u = native_report(intervals, Path::new("x/game.exe"), Default::default(), None)?;
            assert!(u.native && !t.native);
            assert_eq!(u.exe, "game.exe");
            assert_eq!((u.input, u.display, u.clicks), (None, None, 0));
            assert_eq!((t.n, t.avg, t.low), (u.n, u.avg, u.low));
            assert_eq!((t.p95, t.p99), (u.p95, u.p99));
            frames.sort_by(f64::total_cmp);
            assert_eq!(u.n, n);
            assert_eq!(u.min, 1000. / frames[n - 1]);
            assert_eq!(u.max, 1000. / frames[0]);
            assert_eq!(u.p95, frames[(n * 95).div_ceil(100) - 1]);
            assert_eq!(u.p99, frames[(n * 99).div_ceil(100) - 1]);
            let tail = &frames[n - n.div_ceil(100)..];
            assert_eq!(
                u.low,
                1000. / (tail.iter().sum::<f64>() / tail.len() as f64)
            );
        }
        Ok(())
    }

    #[test]
    fn native_tail_uses_exact_ticks_and_excludes_a_straddling_interval() -> Result<()> {
        for (last_ms, expected_n) in [(0.65, 2500), (0.6499, 2499)] {
            let mut frames = vec![3.3333; 19500];
            // 64.99935 s followed by either 6500 or 6499 100-ns ticks.
            frames.push(last_ms);
            frames.extend([10.; 2500]);
            let screen = crate::display::Screen {
                id: "display".into(),
                ..Default::default()
            };
            let stats = native_report(frames, Path::new("game.exe"), screen, None)?;
            assert_eq!(stats.n, 22001);
            let saved: Stats = serde_json::from_slice(&serde_json::to_vec(&stats)?)?;
            let tail = saved.from_65.unwrap();
            assert!(tail.native && tail.from_65.is_none());
            assert_eq!(
                (tail.exe.as_str(), tail.screen.id.as_str()),
                ("game.exe", "display")
            );
            assert_eq!(tail.n, expected_n);
            assert_eq!(tail.seconds, expected_n as f64 / 100.);
            assert!((tail.avg - 100.).abs() < 1e-10);
            assert_eq!((tail.low, tail.p99), (100., 10.));
        }
        Ok(())
    }

    #[test]
    fn insufficient_suffix_does_not_discard_full_capture() -> Result<()> {
        for suffix in [vec![], vec![10.; 1999], vec![100.; 250]] {
            let mut frames = vec![100.; 650];
            frames.extend(suffix);
            let stats = native_report(frames, Path::new("game.exe"), Default::default(), None)?;
            assert!(stats.native && stats.from_65.is_none());
            assert!(serde_json::to_value(stats)?.get("from_65").is_none());
        }
        Ok(())
    }

    #[test]
    fn frame_log_keeps_chronological_order_and_never_replaces_files() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("frames.csv");
        let run = || {
            let mut frames = vec![100.; 650];
            frames.extend([80.; 300]);
            native_report(
                frames,
                Path::new("game.exe"),
                Default::default(),
                Some(&path),
            )
        };
        let stats = run()?;
        assert_eq!(stats.from_65.unwrap().n, 300);
        let log = std::fs::read_to_string(&path)?;
        assert_eq!(log.lines().count(), 951);
        assert_eq!(
            log.lines().nth(650),
            Some("650,649000000,650000000,100.0000,0")
        );
        assert_eq!(
            log.lines().nth(651),
            Some("651,650000000,650800000,80.0000,1")
        );
        assert!(run().is_err());
        assert_eq!(std::fs::read_to_string(path)?, log);
        Ok(())
    }

    #[test]
    fn excessive_samples_fail_instead_of_truncating() {
        use std::fmt::Write;
        let header = "ProcessID,SwapChainAddress,FrameTime\n";
        let mut csv = header.to_string();
        csv += &"7,0,100\n".repeat(300);
        for i in 1..MAX_CHAINS {
            writeln!(csv, "7,{i},100").unwrap();
        }
        csv += "7,0,100\n";
        assert_eq!(stats(csv.as_bytes(), 7).unwrap().n, 301);
        writeln!(csv, "7,{MAX_CHAINS},100").unwrap();
        assert!(stats(csv.as_bytes(), 7).is_err());
        let csv = header.to_owned() + &"7,0,1\n".repeat(MAX_FRAMES) + "7,1,1\n";
        assert!(stats(csv.as_bytes(), 7).is_err());
    }

    #[test]
    fn short() {
        assert!(stats("ProcessID,MsBetweenPresents\n1,10\n".as_bytes(), 1).is_err());
    }
}
