//! An opt-in GVA measurement has a shorter lifetime than the game mount.
//! Never hold a game file or a profile lock while waiting for focus.
use crate::{
    display::{self, Screen},
    library::{self, Game},
    monitor::{self, Stats},
};
use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromWindow},
    UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
};

const WARMUP: Duration = Duration::from_secs(15);
const CLOSED: &str = "Игра завершилась до окончания замера FPS.";

#[derive(Clone, Copy, PartialEq, Eq)]
struct Focus {
    pid: u32,
    monitor: usize,
}

#[derive(Default)]
struct Warmup(Option<(Focus, Instant)>);

impl Warmup {
    fn ready(&mut self, current: Option<Focus>, now: Instant) -> Option<Focus> {
        let Some(focus) = current else {
            self.0 = None;
            return None;
        };
        if let Some((last, since)) = self.0 {
            if last == focus {
                if now.duration_since(since) >= WARMUP {
                    self.0 = None;
                    return Some(focus);
                }
                return None;
            }
        }
        self.0 = Some((focus, now));
        None
    }
}

fn foreground() -> Option<Focus> {
    // Sample the PID and monitor of the same HWND. Avoid EDID/registry queries
    // on every tick and never open unrelated processes during capture.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_null() {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(window, &mut pid);
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONULL) as usize;
        (pid != 0 && monitor != 0).then_some(Focus { pid, monitor })
    }
}

#[derive(Clone)]
struct Target {
    root: PathBuf,
    screen: Option<String>,
    native: bool,
    guarded: bool,
}

impl Target {
    fn accepts(&self, exe: &Path, mount: &Path, screen: &Screen) -> bool {
        !screen.id.is_empty()
            && self.screen.as_ref().is_none_or(|id| id == &screen.id)
            && (library::under(exe, &self.root) || library::under(exe, mount))
    }

    fn measure(&self, mount: &Path, stop: Arc<AtomicBool>) -> Result<Stats> {
        ensure!(!self.guarded, crate::protection::NOTICE);
        let mut warmup = Warmup::default();
        let deadline = Instant::now() + Duration::from_secs(300);
        let (focus, exe, screen) = loop {
            ensure!(
                Instant::now() < deadline,
                "За 5 минут игра не появилась в фокусе на выбранном мониторе."
            );
            ensure!(!stop.load(Ordering::Acquire), CLOSED);
            if let Some(focus) = warmup.ready(foreground(), Instant::now())
                && let Some(exe) = library::image(focus.pid)
            {
                let screen = display::current();
                if self.accepts(&exe, mount, &screen) && foreground() == Some(focus) {
                    break (focus, exe, screen);
                }
            }
            thread::park_timeout(Duration::from_millis(500));
        };
        ensure!(!stop.load(Ordering::Acquire), CLOSED);
        let cancel = stop.clone();
        let stats = monitor::capture_gva(
            focus.pid,
            &exe,
            screen.clone(),
            stop.clone(),
            move |_| {
                if foreground() != Some(focus) {
                    cancel.store(true, Ordering::Release);
                }
            },
            self.native,
        );
        ensure!(
            !stop.load(Ordering::Acquire) && foreground() == Some(focus),
            "Замер прерван. Во время записи оставьте игру в фокусе на одном мониторе."
        );
        let stats = stats?;
        let end = display::current();
        ensure!(
            screen.id == end.id
                && screen.width == end.width
                && screen.height == end.height
                && screen.hz == end.hz,
            "Во время замера изменился режим монитора. Повторите замер."
        );
        Ok(stats)
    }
}

pub struct Trial {
    target: Target,
    outcome: Arc<Mutex<Option<Result<Stats>>>>,
}

impl Trial {
    pub fn new(g: &Game) -> Self {
        Self {
            target: Target {
                root: g.root.clone(),
                screen: g.screen_id.clone(),
                native: !g.fps_presentmon,
                guarded: g.guard.is_some() || g.protection().is_some(),
            },
            outcome: Arc::default(),
        }
    }

    pub fn attach(&self, mount: &Path) -> Guard {
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let target = self.target.clone();
        let path = mount.to_owned();
        let outcome = self.outcome.clone();
        let worker = thread::Builder::new()
            .name("GVA FPS".into())
            .spawn(move || {
                let result = target.measure(&path, cancel);
                if let Ok(mut slot) = outcome.lock() {
                    *slot = Some(result);
                }
            })
            .context("Не удалось запустить замер FPS")
            .map_err(|error| {
                if let Ok(mut slot) = self.outcome.lock() {
                    *slot = Some(Err(error));
                }
            })
            .ok();
        Guard { stop, worker }
    }

    pub fn result(self) -> Result<Stats> {
        self.outcome
            .lock()
            .map_err(|_| anyhow::anyhow!("Ошибка потока замера FPS"))?
            .take()
            .context(CLOSED)?
    }
}

pub struct Guard {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            // A slow collector must never block unmount or Steam restoration.
            if worker.is_finished() {
                let _ = worker.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_process_and_screen_changes_restart_warmup() {
        let start = Instant::now();
        let a = Focus { pid: 1, monitor: 1 };
        let b = Focus { pid: 2, monitor: 1 };
        let c = Focus { pid: 2, monitor: 2 };
        let mut timer = Warmup::default();
        let mut ready = |target, sec| timer.ready(target, start + Duration::from_secs(sec));
        assert!(ready(Some(a), 0).is_none());
        assert!(ready(Some(b), 14).is_none());
        assert!(ready(Some(b), 15).is_none());
        assert!(ready(Some(c), 28).is_none());
        assert!(ready(Some(c), 29).is_none());
        assert!(ready(None, 42).is_none());
        assert!(ready(Some(c), 43).is_none());
        assert!(ready(Some(c), 57).is_none());
        assert!(ready(Some(c), 58) == Some(c));
    }

    #[test]
    fn accepts_both_game_paths_only_on_the_selected_screen() {
        let g = Game {
            root: r"C:\Steam\Game".into(),
            screen_id: Some("left".into()),
            ..Default::default()
        };
        let trial = Trial::new(&g);
        let mount = Path::new(r"D:\Mount");
        let mut screen = Screen {
            id: "left".into(),
            ..Default::default()
        };
        let accepts = |exe: &str, s: &Screen| trial.target.accepts(Path::new(exe), mount, s);
        assert!(accepts(r"C:\Steam\game\bin\game.exe", &screen));
        assert!(accepts(r"D:\Mount\game.exe", &screen));
        assert!(!accepts(r"D:\Mount-other\game.exe", &screen));
        screen.id = "right".into();
        assert!(!accepts(r"D:\Mount\game.exe", &screen));
        assert!(trial.result().is_err());
    }
}
