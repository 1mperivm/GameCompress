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
    collections::{BTreeMap, HashMap},
    io::Read,
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Storage::FileSystem::QueryDosDeviceW, System::Threading::CREATE_NO_WINDOW,
};
#[derive(Clone, Serialize, Deserialize, Default, Debug)]
#[serde(default)]
pub struct Stats {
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
    #[serde(default)]
    pub windows: u32,
    pub reads: u64,
    pub bytes: u64,
    pub writes: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub regions: BTreeMap<u64, u16>,
}
#[derive(Default)]
struct Stream {
    frames: Vec<f64>,
    input: Vec<f64>,
    display: Vec<f64>,
}
fn mean(a: &[f64]) -> Option<f64> {
    (!a.is_empty()).then(|| a.iter().sum::<f64>() / a.len() as f64)
}
fn stats(input: impl Read, pid: u32) -> Result<Stats> {
    let mut r = csv::ReaderBuilder::new().flexible(true).from_reader(input);
    let h = r.headers()?.clone();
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
    let mut streams: HashMap<String, Stream> = HashMap::new();
    for row in r.records().flatten() {
        if let Some(i) = process {
            if row.get(i).and_then(|s| s.parse::<u32>().ok()) != Some(pid) {
                continue;
            }
        }
        let val = |i: Option<usize>| {
            i.and_then(|j| row.get(j)?.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v > 0.)
        };
        let Some(d) = val(Some(dt)) else { continue };
        let a = streams
            .entry(swap.and_then(|i| row.get(i)).unwrap_or("").into())
            .or_default();
        a.frames.push(d);
        if let Some(x) = val(input) {
            a.input.push(x)
        }
        if let Some(x) = val(display) {
            a.display.push(x)
        }
    }
    let Some(mut s) = streams.into_values().max_by_key(|s| s.frames.len()) else {
        bail!("Нет кадров для выбранной игры")
    };
    let n = s.frames.len();
    let seconds = s.frames.iter().sum::<f64>() / 1000.;
    ensure!(
        n >= 300 && seconds >= 30.,
        "Мало кадров. Дождитесь 90 секунд игрового процесса."
    );
    s.frames.sort_by(f64::total_cmp);
    let q = |x: usize| s.frames[(n * x).div_ceil(100) - 1];
    Ok(Stats {
        n,
        seconds,
        avg: n as f64 / seconds,
        low: 1000. / mean(&s.frames[n - n.div_ceil(100)..]).unwrap(),
        min: 1000. / s.frames[n - 1],
        max: 1000. / s.frames[0],
        p95: q(95),
        p99: q(99),
        input: mean(&s.input),
        clicks: s.input.len(),
        display: mean(&s.display),
        exe: String::new(),
        screen: Default::default(),
    })
}
type History = Arc<Mutex<BTreeMap<String, Heat>>>;
fn merge(g: &mut Game, hits: &BTreeMap<String, Heat>) -> Result<()> {
    let mut map: BTreeMap<String, Heat> = if g.file("heat").exists() {
        serde_json::from_slice(&std::fs::read(g.file("heat"))?)?
    } else {
        BTreeMap::new()
    };

    for (path, item) in hits.iter() {
        let h = map.entry(path.clone()).or_default();
        h.windows = h.windows.saturating_add(1);
        h.reads += item.reads;
        h.writes += item.writes;
        h.bytes += item.bytes;
        for (&idx, &count) in &item.regions {
            if h.regions.len() >= 4096 && !h.regions.contains_key(&idx) {
                continue;
            }
            let v = h.regions.entry(idx).or_default();
            *v = v.saturating_add(count)
        }
    }
    if !hits.is_empty() {
        library::save(&g.file("heat"), &map)?;
        g.traces = g.traces.saturating_add(1);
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
        merge(g, &map)?;
        if !stopped || self.overflow.load(Ordering::Relaxed) {
            g.limited = true;
        }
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
    let mut regions = 0usize;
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
                            if map.len() >= 50000 && !map.contains_key(path) {
                                return;
                            }
                            let hit = map.entry(path.clone()).or_default();
                            if ev.event_id() == 15 {
                                hit.reads += 1;
                                let len = p.try_parse::<u32>("IOSize").unwrap_or(0) as u64;
                                hit.bytes += len;
                                if regions < 32768 && hit.regions.len() < 4096 && len > 0 {
                                    if let Ok(off) = p.try_parse::<u64>("ByteOffset") {
                                        let first = off >> 18;
                                        let end =
                                            (off.saturating_add(len - 1) >> 18).min(first + 15);
                                        for id in first..=end {
                                            let v = hit.regions.entry(id).or_default();
                                            if *v == 0 {
                                                regions += 1
                                            }
                                            *v = v.saturating_add(1)
                                        }
                                    }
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
    let pm = std::env::current_exe()?.with_file_name("PresentMon.exe");
    ensure!(
        pm.is_file(),
        "Не найден PresentMon.exe рядом с GameCompress"
    );
    let screen = crate::display::current();
    let tag = format!("GameCompress_FPS_{}_{}", std::process::id(), pid);
    let heat = History::default();
    let trace = observe(g, pid, heat.clone(), Arc::new(AtomicBool::new(false)));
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
        let count = heat.lock().map(|m| m.len()).unwrap_or(0);
        notify(format!(
            "Замер  ·  {} / 90 с  ·  файлов с обращениями {count}",
            start.elapsed().as_secs()
        ));
        thread::sleep(Duration::from_secs(1));
    };
    let traced = trace.is_some();
    if let Some(t) = trace {
        let _ = t.stop();
    }
    let res = reader
        .join()
        .map_err(|_| anyhow::anyhow!("Ошибка чтения кадров"))?;
    ensure!(!exited, "Замер отменён");
    if code == Some(6) {
        g.fault=Some("PresentMon не получил доступ к ETW. Проверьте разрешения Windows. Связь с античитом не установлена.".into());
        g.watch = false;
        bail!(
            "ETW недоступна. Закройте лаунчер через трей и запустите от администратора либо используйте группу «Пользователи журналов производительности»."
        )
    }
    ensure!(code == Some(0), "PresentMon завершился с кодом {code:?}");
    if !traced {
        g.fault=Some("Не удалось открыть сессию ETW для файлов. Причиной могут быть права Windows или другая сессия.".into());
        g.watch = false;
    }
    let mut stats = res?;
    stats.screen = screen;
    stats.exe = exe.file_name().unwrap_or_default().to_string_lossy().into();
    let msg = format!("{:.1} FPS  ·  {:.1} FPS 1% low", stats.avg, stats.low);
    if g.changed() {
        g.after = Some(stats)
    } else {
        g.before = Some(stats);
        g.plan = None;
        g.after = None;
    }
    let hits = heat.lock().map_err(|_| anyhow::anyhow!("Ошибка профиля"))?;
    merge(g, &hits)?;
    Ok(format!(
        "{msg}  ·  {}",
        if !traced {
            "ETW файлов недоступна".into()
        } else {
            format!("файлов в замере {}", hits.len())
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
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
        assert_eq!(t.n, 4000);
        assert_eq!(t.low, 25.);
        assert_eq!(t.input, Some(33.));
        assert_eq!(t.p99, 10.);
        assert!((t.avg - 97.087).abs() < 0.01);
    }
    #[test]
    fn short() {
        assert!(stats("ProcessID,MsBetweenPresents\n1,10\n".as_bytes(), 1).is_err());
    }
}
