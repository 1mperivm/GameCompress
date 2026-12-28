//! Per-process CPU Present cadence. No display, GPU or input-latency claim.
//! Event IDs and visibility rules follow the DXGI and D3D9 runtime events in
//! GameTechDev/PresentMon v2.6.1, PresentData/PresentMonTraceConsumer.cpp.
use anyhow::{Context, Result, bail, ensure};
use ferrisetw::{
    EventRecord, GUID, SchemaLocator,
    native::{EvntraceNativeError, TraceHandle},
    parser::Parser,
    provider::{EventFilter, Provider},
    trace::{ClockType, TraceError, TraceProperties, TraceTrait, UserTrace},
};
use std::{
    cmp::Reverse,
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{
        DXGI_STATUS_MODE_CHANGE_IN_PROGRESS, DXGI_STATUS_NO_DESKTOP_ACCESS, DXGI_STATUS_OCCLUDED,
    },
    System::Diagnostics::Etw::{
        CONTROLTRACE_HANDLE, ControlTraceW, EVENT_TRACE_CONTROL_FLUSH, EVENT_TRACE_CONTROL_QUERY,
        EVENT_TRACE_PROPERTIES,
    },
};

const WINDOW: Duration = Duration::from_secs(90);
const MAX_SAMPLES: usize = 131_072;
const MAX_CHAINS: usize = 64;
const MAX_PENDING: usize = 256;
const TICKS_PER_SEC: i64 = 10_000_000;
const DXGI_PRESENT_TEST: u32 = 1;
const S_PRESENT_OCCLUDED: u32 = (0x876 << 16) | 2168;

#[derive(Clone, Copy, Eq, PartialEq, Hash, Ord, PartialOrd)]
enum Api {
    Dxgi,
    D3d9,
}

impl Api {
    fn descriptor(self) -> (GUID, &'static [u16], &'static str) {
        match self {
            Self::Dxgi => (
                GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9),
                &[42, 43, 55, 56],
                "pIDXGISwapChain",
            ),
            Self::D3d9 => (
                GUID::from_u128(0x783aca0a_790e_4d7f_8451_aa850511c6b9),
                &[1, 2],
                "pSwapchain",
            ),
        }
    }

    fn visible(self, result: u32) -> bool {
        let hr = result as i32;
        hr >= 0
            && match self {
                Self::Dxgi => !matches!(
                    hr,
                    DXGI_STATUS_OCCLUDED
                        | DXGI_STATUS_MODE_CHANGE_IN_PROGRESS
                        | DXGI_STATUS_NO_DESKTOP_ACCESS
                ),
                Self::D3d9 => result != S_PRESENT_OCCLUDED,
            }
    }

    fn accepts(self, expected: u32, pid: u32, event: u16) -> bool {
        pid == expected && self.descriptor().1.contains(&event)
    }
}

enum Payload {
    Start { chain: u64, flags: u32 },
    Stop(u32),
}

struct Pending {
    chain: u64,
    start: i64,
    test: bool,
}

#[derive(Default)]
struct Samples {
    // Include the start event ID to distinguish DXGI Present and MPO pairs.
    pending: HashMap<(Api, u32, u16), Pending>,
    chains: HashMap<(Api, u64), Vec<i64>>,
    count: usize,
    failure: Option<&'static str>,
}

impl Samples {
    fn event(&mut self, api: Api, tid: u32, id: u16, ticks: i64, data: Payload) {
        if self.failure.is_some() {
            return;
        }
        match data {
            Payload::Start { chain, flags } => {
                if self.pending.len() >= MAX_PENDING {
                    self.failure = Some("Превышен лимит одновременных вызовов Present");
                    return;
                }
                let pending = Pending {
                    chain,
                    start: ticks,
                    test: api == Api::Dxgi && flags & DXGI_PRESENT_TEST != 0,
                };
                if self.pending.insert((api, tid, id), pending).is_some() {
                    self.failure = Some("ETW пропустила завершение вызова Present");
                }
            }
            Payload::Stop(result) => {
                // A call already underway when the session began has no start.
                let Some(call) = self.pending.remove(&(api, tid, id - 1)) else {
                    return;
                };
                if call.test || !api.visible(result) {
                    return;
                }
                if call.chain == 0 || call.start <= 0 || ticks < call.start {
                    self.failure = Some("Некорректная цепочка или время Present");
                    return;
                }
                let key = (api, call.chain);
                if self.count >= MAX_SAMPLES
                    || (self.chains.len() >= MAX_CHAINS && !self.chains.contains_key(&key))
                {
                    self.failure = Some("Превышен лимит кадров или цепочек Present");
                    return;
                }
                self.chains.entry(key).or_default().push(call.start);
                self.count += 1;
            }
        }
    }

    fn hud_snapshot(&self, previous: &mut Option<(Api, u64, usize)>, out: &mut Vec<i64>) {
        out.clear();
        let Some((&(api, chain), times)) = self
            .chains
            .iter()
            .max_by_key(|(key, values)| (values.len(), Reverse(**key)))
        else {
            return;
        };
        let mark = Some((api, chain, times.len()));
        if *previous != mark {
            *previous = mark;
            // Copy at most 32 KiB under the lock. Sort and render after release.
            out.extend_from_slice(&times[times.len().saturating_sub(4096)..]);
        }
    }

    fn intervals(self) -> Result<Vec<f64>> {
        if let Some(reason) = self.failure {
            bail!("{reason}. Замер не сохранён.");
        }
        let (_, mut times) = self.chains.into_iter()
            .max_by_key(|(key, values)| (values.len(), Reverse(*key)))
            .context("Нет успешных вызовов Present для выбранной игры. Проверьте процесс и поддержку DXGI или Direct3D 9.")?;
        // Different presenting threads can finish in a different order.
        times.sort_unstable();
        ensure!(
            times.len() >= 2,
            "Недостаточно событий Present для замера FPS"
        );
        // UserTrace 1.2.1 uses QPC but does not request RAW_TIMESTAMP.
        // ProcessTrace therefore returns 100 ns FILETIME units. Subtract
        // integers first so the large epoch does not reduce precision.
        let mut intervals = Vec::with_capacity(times.len() - 1);
        for pair in times.windows(2) {
            let delta = pair[1] - pair[0];
            ensure!(
                delta > 0,
                "Совпадают метки времени Present. Повторите замер."
            );
            intervals.push(delta as f64 / 10_000.);
        }
        Ok(intervals)
    }
}

// Approximate live readout for the most recent second of the primary chain.
// The final statistics are computed independently from the complete capture.
fn hud_rates(times: &mut [i64]) -> (f64, f64) {
    if times.len() < 2 {
        return (0., 0.);
    }
    times.sort_unstable();
    let end = times[times.len() - 1];
    let first = times
        .partition_point(|&t| t < end - TICKS_PER_SEC)
        .min(times.len() - 2);
    let times = &mut times[first..];
    let count = times.len() - 1;
    let span = end - times[0];
    if span == 0 {
        return (0., 0.);
    }
    for i in 0..count {
        times[i] = times[i + 1] - times[i];
    }
    let frames = &mut times[..count];
    let tail = count.div_ceil(100);
    frames.select_nth_unstable(count - tail);
    let slow = frames[count - tail..].iter().sum::<i64>();
    let hz = TICKS_PER_SEC as f64;
    (
        hz * count as f64 / span as f64,
        hz * tail as f64 / slow as f64,
    )
}

type Shared = Arc<Mutex<Samples>>;

fn provider(api: Api, pid: u32, samples: Shared) -> Provider {
    let (guid, ids, pointer) = api.descriptor();
    Provider::by_guid(guid)
        .any(0x2)
        .add_filter(EventFilter::ByProcessIds(vec![pid]))
        .add_filter(EventFilter::ByEventIds(ids.to_vec()))
        .add_callback(move |event: &EventRecord, schemas: &SchemaLocator| {
            let id = event.event_id();
            if !api.accepts(pid, event.process_id(), id) {
                return;
            }
            let payload = schemas.event_schema(event).ok().and_then(|schema| {
                let parser = Parser::create(event, &schema);
                if matches!(id, 1 | 42 | 55) {
                    let chain = parser
                        .try_parse::<u64>(pointer)
                        .or_else(|_| parser.try_parse::<u32>(pointer).map(u64::from))
                        .ok()?;
                    Some(Payload::Start {
                        chain,
                        flags: parser.try_parse("Flags").ok()?,
                    })
                } else {
                    Some(Payload::Stop(parser.try_parse("Result").ok()?))
                }
            });
            if let Ok(mut state) = samples.lock() {
                if let Some(data) = payload {
                    state.event(api, event.thread_id(), id, event.raw_timestamp(), data);
                } else {
                    state.failure = Some("Windows не вернула ожидаемые поля событий Present");
                }
            }
        })
        .build()
}

#[derive(Debug)]
struct Denied;
impl std::fmt::Display for Denied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Windows запретила доступ к ETW. Разрешите запрос UAC для замера FPS в настройках."
        )
    }
}
impl std::error::Error for Denied {}

fn start(pid: u32, name: &str, samples: Shared) -> Result<(UserTrace, TraceHandle)> {
    ensure!(pid != 0, "Игра закрыта");
    UserTrace::new()
        .named(name.to_owned())
        .stop_if_exist(false)
        .set_clock_type(ClockType::QueryPerformanceCounter)
        .set_trace_properties(TraceProperties {
            buffer_size: 32,
            min_buffer: 4,
            max_buffer: 32,
            ..TraceProperties::default()
        })
        .enable(provider(Api::Dxgi, pid, Arc::clone(&samples)))
        .enable(provider(Api::D3d9, pid, samples))
        .start()
        .map_err(|error| match &error {
            TraceError::EtwNativeError(EvntraceNativeError::IoError(e))
                if e.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                anyhow::Error::new(Denied)
            }
            _ => anyhow::anyhow!("Не удалось открыть сеанс ETW для Present. {error}"),
        })
}

fn check_loss(events: u32, buffers: u32) -> Result<()> {
    ensure!(
        events == 0 && buffers == 0,
        "Потери ETW за время замера — событий {events}, буферов {buffers}. Результат не сохранён."
    );
    Ok(())
}

// ferrisetw does not expose session loss counters. Query our own session
// by name before closing it. No session is created or stopped here.
fn session_stats(name: &str, flush: bool) -> Result<()> {
    #[repr(C)]
    struct Query {
        info: EVENT_TRACE_PROPERTIES,
        logger: [u16; 1025],
        file: [u16; 1025],
    }
    let mut buffer = Query {
        info: EVENT_TRACE_PROPERTIES::default(),
        logger: [0; 1025],
        file: [0; 1025],
    };
    buffer.info.Wnode.BufferSize = size_of::<Query>() as u32;
    buffer.info.LoggerNameOffset = std::mem::offset_of!(Query, logger) as u32;
    buffer.info.LogFileNameOffset = std::mem::offset_of!(Query, file) as u32;
    let name = crate::wide(name);
    let command = if flush {
        EVENT_TRACE_CONTROL_FLUSH
    } else {
        EVENT_TRACE_CONTROL_QUERY
    };
    // SAFETY: name is NUL-terminated. Query starts with the native header and
    // contains the writable name buffers at the byte offsets specified above.
    let code = unsafe {
        ControlTraceW(
            CONTROLTRACE_HANDLE { Value: 0 },
            name.as_ptr(),
            std::ptr::from_mut(&mut buffer).cast(),
            command,
        )
    };
    ensure!(
        code == 0,
        "Не удалось проверить потери ETW. Код Windows {code}"
    );
    check_loss(buffer.info.EventsLost, buffer.info.RealTimeBuffersLost)
}

pub fn probe() -> Result<()> {
    let pid = std::process::id();
    let name = format!("GameCompress_Present_Test_{pid}");
    let (trace, handle) = start(pid, &name, Shared::default())?;
    let worker = thread::spawn(move || UserTrace::process_from_handle(handle));
    thread::sleep(Duration::from_millis(250));
    let query = session_stats(&name, true).and_then(|_| session_stats(&name, false));
    let stopped = trace.stop();
    let processed = worker
        .join()
        .map_err(|_| anyhow::anyhow!("Ошибка потока ETW"))?;
    query?;
    stopped?;
    processed?;
    Ok(())
}

pub fn allow_uac() -> bool {
    std::fs::read(crate::library::home().join("fps-uac.json")).is_ok_and(|b| b == b"true")
}
pub fn capture(pid: u32, stop: &AtomicBool, notify: &dyn Fn(String)) -> Result<Vec<f64>> {
    match capture_local(pid, stop, notify, crate::hud_corner()) {
        Err(e) if e.is::<Denied>() && allow_uac() && !stop.load(Ordering::Relaxed) => {
            crate::fps_helper::elevated(pid, stop, notify)
        }
        other => other,
    }
}
pub fn capture_local(
    pid: u32,
    stop: &AtomicBool,
    notify: &dyn Fn(String),
    corner: u8,
) -> Result<Vec<f64>> {
    ensure!(!stop.load(Ordering::Relaxed), "Замер отменён");
    let name = format!("GameCompress_Present_{}_{pid}", std::process::id());
    let samples = Shared::default();
    let (trace, handle) = start(pid, &name, Arc::clone(&samples))?;
    let worker = thread::Builder::new()
        .name("gc-present".into())
        .spawn(move || UserTrace::process_from_handle(handle))
        .context("Не удалось запустить обработчик ETW")?;
    let began = Instant::now();
    let mut next = 0;
    let mut hud = (corner != 0).then(|| crate::hud::Hud::new(pid, corner));
    let mut previous = None;
    let mut recent = Vec::new();
    while began.elapsed() < WINDOW && !stop.load(Ordering::Relaxed) && !worker.is_finished() {
        let elapsed = began.elapsed().as_secs();
        if elapsed >= next {
            notify(format!("Замер Present  ·  {elapsed} / 90 с"));
            next = elapsed + 1;
            let Ok(state) = samples.lock() else { break };
            if state.failure.is_some() {
                break;
            }
            if let Some(hud) = &mut hud {
                state.hud_snapshot(&mut previous, &mut recent);
                drop(state);
                let (fps, low) = hud_rates(&mut recent);
                hud.update(fps, low);
            }
        }
        thread::sleep(
            WINDOW
                .saturating_sub(began.elapsed())
                .min(Duration::from_millis(200)),
        );
    }
    // Drain queued events before ferrisetw closes the real-time consumer.
    // All paths below stop our owned session and join the processing thread.
    let early = worker.is_finished();
    let losses = session_stats(&name, true).and_then(|_| session_stats(&name, false));
    let stopped = trace.stop();
    let processed = worker
        .join()
        .map_err(|_| anyhow::anyhow!("Сбой обработчика ETW"))?;
    ensure!(!stop.load(Ordering::Relaxed), "Замер отменён");
    stopped.context("Не удалось остановить сеанс ETW")?;
    processed.context("Не удалось обработать события ETW")?;
    ensure!(!early, "Сеанс ETW завершился до конца замера");
    losses?;
    let mut state = samples
        .lock()
        .map_err(|_| anyhow::anyhow!("Сбой сбора данных Present"))?;
    std::mem::take(&mut *state).intervals()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: i64 = 133_700_000_000_000_000;

    fn call(s: &mut Samples, api: Api, id: u16, chain: u64, tick: i64, flags: u32, hr: u32) {
        s.event(api, 7, id, BASE + tick, Payload::Start { chain, flags });
        s.event(api, 7, id + 1, BASE + tick + 10, Payload::Stop(hr));
    }

    #[test]
    fn pid_and_event_ids_are_scoped_to_the_provider() {
        assert!(Api::Dxgi.accepts(100_001, 100_001, 42));
        assert!(!Api::Dxgi.accepts(100_001, 100_001 - 65536, 42));
        assert!(!Api::Dxgi.accepts(7, 7, 1));
        assert!(Api::Dxgi.accepts(7, 7, 56));
        assert!(Api::D3d9.accepts(7, 7, 2));
        assert!(!Api::D3d9.accepts(7, 7, 43));
    }

    #[test]
    fn dxgi_ignores_tests_failures_and_invisible_presents() {
        let mut s = Samples::default();
        call(&mut s, Api::Dxgi, 42, 3, 0, 0, 0);
        call(&mut s, Api::Dxgi, 42, 3, 500, 9, 0);
        for result in [0x80004005, 0x087a0001, 0x087a0005, 0x087a0008] {
            call(&mut s, Api::Dxgi, 42, 3, 1000, 0, result);
        }
        call(&mut s, Api::Dxgi, 55, 3, 41667, 0, 0);
        assert_eq!(s.intervals().unwrap(), vec![4.1667]);
    }

    #[test]
    fn d3d9_flag_one_is_do_not_wait_and_chain_selection_is_per_api() {
        let mut s = Samples::default();
        for t in [0, 100000, 200000] {
            call(&mut s, Api::D3d9, 1, 3, t, 1, 0);
        }
        call(&mut s, Api::D3d9, 1, 3, 250000, 0, 0x08760878);
        call(&mut s, Api::Dxgi, 42, 3, 300000, 0, 0);
        call(&mut s, Api::D3d9, 1, 9, 400000, 0, 0);
        assert_eq!(s.intervals().unwrap(), vec![10., 10.]);
    }

    #[test]
    fn timestamps_are_start_to_start_even_when_threads_finish_out_of_order() {
        let mut s = Samples::default();
        s.event(Api::Dxgi, 1, 43, BASE, Payload::Stop(0));
        s.event(
            Api::Dxgi,
            2,
            42,
            BASE,
            Payload::Start {
                chain: 12,
                flags: 0,
            },
        );
        call(&mut s, Api::Dxgi, 42, 12, 100001, 0, 0);
        s.event(Api::Dxgi, 2, 43, BASE + 200000, Payload::Stop(0));
        assert_eq!(s.intervals().unwrap(), vec![10.0001]);
    }

    #[test]
    fn loss_overflow_and_empty_measurements_are_rejected() {
        assert!(check_loss(1, 0).is_err());
        assert!(check_loss(0, 1).is_err());
        assert!(Samples::default().intervals().is_err());
        let mut s = Samples {
            count: MAX_SAMPLES,
            ..Samples::default()
        };
        call(&mut s, Api::Dxgi, 42, 3, 1, 0, 0);
        assert!(s.failure.is_some());
        assert!(s.intervals().is_err());
    }

    #[test]
    fn hud_uses_recent_intervals_without_mutating_the_capture() {
        let mut s = Samples::default();
        for t in [0, 20_000_000, 20_100_000, 20_300_000] {
            call(&mut s, Api::Dxgi, 42, 8, t, 0, 0);
        }
        let (mut mark, mut times) = (None, Vec::new());
        s.hud_snapshot(&mut mark, &mut times);
        assert_eq!(hud_rates(&mut times), (200. / 3., 50.));
        s.hud_snapshot(&mut mark, &mut times);
        assert_eq!(hud_rates(&mut times), (0., 0.));
        assert_eq!(s.intervals().unwrap(), vec![2000., 10., 20.]);
    }

    #[test]
    #[ignore = "Checks local user ETW permissions only. No capture, UAC, games or files."]
    fn live() -> Result<()> {
        let pid = std::process::id();
        let name = format!("GameCompress_Present_Test_{pid}");
        let (trace, _) = start(pid, &name, Shared::default())?;
        let query = session_stats(&name, false);
        trace
            .stop()
            .context("Не удалось остановить тестовый сеанс ETW")?;
        query?;
        println!("ETW доступна для текущего процесса, тестовый сеанс закрыт");
        Ok(())
    }
}
