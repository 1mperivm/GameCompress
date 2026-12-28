use crate::{
    display, drivers,
    engine::{self, Job, Work},
    library::{self, Game},
    monitor, wide,
};
use anyhow::{Context, Result, ensure};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Com::*, Threading::*},
    UI::{Shell::*, WindowsAndMessaging::*},
};
pub const READY: u32 = WM_APP + 22;
pub const SETTINGS: u8 = 5; // Tab 4 is the expanded overview.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Tab(u8),
    Select(usize),
    Toggle(usize),
    Prev,
    Next,
    Refresh,
    Folder(bool),
    Shortcut,
    RunLink,
    RunPrepared,
    CompressAssets,
    ReturnAssets,
    ConfirmLink,
    DismissLink,
    OpenLinked,
    FindAssets,
    NextAsset,
    StopLink,
    Sample,
    PlayArchive,
    StoreSteam,
    UpdateSteam,
    RestoreSteam,
    Strategy(bool),
    Workshop,
    Report,
    Analyse,
    Deep,
    Change,
    Test,
    NativeFps(bool),
    AutoFps,
    TailFps,
    FpsUac,
    HudCorner(u8),
    Launch,
    Cancel,
    Forget,
    More,
    Algorithm(Option<u32>),
    Help,
    Exit,
    Auto,
    Screen(Option<usize>),
    NextScreens,
    Minimize,
    Hide,
    Protection,
    Rescan,
    Archive(&'static str),
    Vault(&'static str),
    Dense,
    CheckDokan,
    InstallDokan,
    ProbeDokan,
    CheckLauncher,
    UpdateLauncher,
    Diagnostics,
}
pub struct Hotspot(pub RECT, pub Action);
enum Done {
    Archive(String),
    Measured(usize, String, Result<monitor::Stats>),
    Prepared(usize),
    Archived(usize, String),
    RestoreOffer(usize, String),
    Unpacked(usize, bool, String),
    Library(Vec<Game>),
    Profile(usize, Game, Result<String>),
    FpsError(usize, String),
    System(Vec<(String, String)>),
    Dokan(Result<drivers::Status>),
    Settings(Result<String>),
    Link(Game),
    Error(String),
    Progress(String),
}
fn game_finished(i: usize, msg: String, trial: Option<crate::fps::Trial>) -> Done {
    if let Some(t) = trial {
        Done::Measured(i, msg, t.result())
    } else {
        Done::Archive(msg)
    }
}
pub struct App {
    pub art: crate::paint::Art,
    pub screen_page: usize,
    pub games: Vec<Game>,
    pub idx: usize,
    pub page: usize,
    pub tab: u8,
    pub status: String,
    pub busy: bool,
    pub packing: bool,
    pub focus: Option<usize>,
    pub hits: Vec<Hotspot>,
    pub pointer: (i32, i32),
    pub system: Vec<(String, String)>,
    pub dokan: Option<drivers::Status>,
    pub diagnostic: String,
    pub screens: Vec<display::Screen>,
    pub config: Option<display::Screen>,
    pub tail_fps: bool,
    pub armed: Option<usize>,
    armed_at: Instant,
    armed_pid: Option<u32>,
    watcher: Option<monitor::Watcher>,
    session: Option<crate::protection::Session>,
    pub active: Option<usize>,
    pub chain: Option<crate::chain::Session>,
    pub icon: HICON,
    pub taskbar: u32,
    pub scale: f32,
    pub admin: bool,
    rx: Option<Receiver<Done>>,
    cancel: Arc<AtomicBool>,
    last: Instant,
    since: Instant,
    session_counted: bool,
    checkpoint: Instant,
    pub auto: bool,
    pub fps_uac: bool,
    pub hud: (bool, u8),
}
fn question(hwnd: HWND, msg: &str) -> bool {
    unsafe {
        MessageBoxW(
            hwnd,
            wide(msg).as_ptr(),
            wide("GameCompress").as_ptr(),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION,
        ) == IDYES
    }
}
pub fn info(hwnd: HWND, msg: &str) {
    unsafe {
        MessageBoxW(
            hwnd,
            wide(msg).as_ptr(),
            wide("GameCompress").as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}
fn pick(hwnd: HWND) -> Option<PathBuf> {
    unsafe {
        let title = wide("Выберите отдельную игру или каталог с играми");
        let mut desc = BROWSEINFOW::default();
        desc.hwndOwner = hwnd;
        desc.lpszTitle = title.as_ptr();
        desc.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_NONEWFOLDERBUTTON;
        let id = SHBrowseForFolderW(&desc);
        if id.is_null() {
            return None;
        }
        let mut buf = [0; 512];
        let ok = SHGetPathFromIDListW(id, buf.as_mut_ptr());
        CoTaskMemFree(id.cast());
        if ok == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(
            &buf[..buf.iter().position(|v| *v == 0)?],
        )))
    }
}
pub fn repaint(h: HWND) {
    unsafe {
        if IsWindowVisible(h) != 0 {
            windows_sys::Win32::Graphics::Gdi::InvalidateRect(h, std::ptr::null(), 0);
        }
    }
}
impl App {
    pub fn new(icon: HICON, scale: f32) -> Result<Self> {
        let games = library::load()?;
        let config = games.first().and_then(display::cs2);
        let auto = library::reg(
            winreg::enums::HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Run",
            "GameCompress",
        )
        .is_some();
        Ok(Self {
            art: Default::default(),
            screen_page: 0,
            games,
            idx: 0,
            page: 0,
            tab: 0,
            status: "Готово  ·  Сжатие запускается только по вашей команде".into(),
            busy: false,
            packing: false,
            focus: None,
            hits: vec![],
            pointer: (-1, -1),
            system: vec![],
            dokan: None,
            diagnostic: String::new(),
            screens: display::all(),
            config,
            tail_fps: false,
            armed: None,
            armed_at: Instant::now(),
            armed_pid: None,
            watcher: None,
            session: None,
            active: None,
            chain: None,
            icon,
            taskbar: unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) },
            scale,
            admin: unsafe { IsUserAnAdmin() != 0 },
            rx: None,
            cancel: Arc::default(),
            last: Instant::now(),
            since: Instant::now(),
            session_counted: false,
            checkpoint: Instant::now(),
            auto,
            fps_uac: crate::native_fps::allow_uac(),
            hud: crate::hud_pref(),
        })
    }
    pub fn save(&mut self) {
        if let Err(e) = library::save(&library::home().join("games.json"), &self.games) {
            self.status = format!("Профиль не сохранён · {e}")
        }
    }
    pub fn timer(&self, h: HWND) {
        unsafe {
            if self.chain.is_some() {
                SetTimer(
                    h,
                    1,
                    if self.chain.as_ref().is_some_and(|c| c.game.is_some()) {
                        5000
                    } else {
                        2000
                    },
                    None,
                );
            } else if self.armed.is_some() && !self.busy {
                SetTimer(h, 1, 1000, None);
            } else if self.games.iter().any(|g| g.watch && g.link.is_none()) {
                SetTimer(h, 1, 5000, None);
            } else {
                KillTimer(h, 1);
            }
        }
    }
    fn work(
        &mut self,
        h: HWND,
        status: &str,
        job: impl FnOnce(&AtomicBool, &dyn Fn(String)) -> Result<Done> + Send + 'static,
    ) {
        if self.busy {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.busy = true;
        self.cancel = Arc::default();
        let stop = self.cancel.clone();
        self.status = status.into();
        let window = h as usize;
        thread::spawn(move || {
            unsafe {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            let send = |d| {
                let _ = tx.send(d);
                unsafe {
                    PostMessageW(window as HWND, READY, 0, 0);
                }
            };
            let last = Instant::now() - Duration::from_secs(2);
            let clock = std::cell::Cell::new(last);
            let result = job(&stop, &|s| {
                if clock.get().elapsed().as_millis() > 225 {
                    clock.set(Instant::now());
                    send(Done::Progress(s))
                }
            });
            send(result.unwrap_or_else(|e| Done::Error(format!("{e:#}"))));
        });
    }
    fn settings_work(
        &mut self,
        h: HWND,
        status: &str,
        job: impl FnOnce() -> Done + Send + 'static,
    ) {
        self.packing = true; // These jobs do not support cancellation via the status bar.
        self.diagnostic = status.into();
        self.work(h, status, move |_, _| Ok(job()));
    }
    fn settings_result(&mut self, result: Result<String>) {
        self.diagnostic = result.unwrap_or_else(|e| format!("Ошибка · {e:#}"));
        self.status = self.diagnostic.clone();
    }
    pub fn can_install_dokan(&self) -> bool {
        self.dokan
            .as_ref()
            .is_some_and(|s| s.can_install && (s.installed.is_none() || s.available.is_some()))
    }
    pub fn done(&mut self, h: HWND) {
        let mut next = None;
        while let Some(d) = self.rx.as_ref().and_then(|r| r.try_recv().ok()) {
            self.busy = false;
            match d {
                Done::Progress(s) => {
                    self.status = s;
                    self.busy = true;
                    continue;
                }
                Done::Link(g) => {
                    let k = g.key();
                    self.idx = if let Some(i) = self.games.iter().position(|v| v.key() == k) {
                        let old = &mut self.games[i];
                        if old.link.as_ref().map(|l| &l.target)
                            != g.link.as_ref().map(|l| &l.target)
                        {
                            *old = g;
                        }
                        i
                    } else {
                        self.games.push(g);
                        self.games.len() - 1
                    };
                    self.page = self.idx / 8;
                    self.tab = 0;
                    self.config = None;
                    self.save();
                    self.status = "Ярлык добавлен · запуск только по кнопке".into();
                }
                Done::Library(g) => {
                    let path = self.games.get(self.idx).map(|v| v.key());
                    self.games = g;
                    self.idx = self
                        .games
                        .iter()
                        .position(|v| Some(v.key()) == path)
                        .unwrap_or(0);
                    self.page = self.idx / 8;
                    self.config = self.games.get(self.idx).and_then(display::cs2);
                    self.status = format!(
                        "В библиотеке {}  ·  Отметьте игры слева для наблюдения",
                        self.games.len()
                    );
                    self.active = None;
                    self.save();
                    self.timer(h);
                }
                Done::Profile(i, mut g, res) => {
                    let old = &self.games[i];
                    if old.fault.is_some() {
                        g.fault = old.fault.clone();
                        g.watch = false
                    }
                    g.seconds = old.seconds;
                    g.sessions = old.sessions;
                    self.games[i] = g;
                    self.timer(h);
                    self.save();
                    match res {
                        Ok(msg) => self.status = msg,
                        Err(e) => self.error(h, &format!("{e:#}")),
                    }
                }
                Done::FpsError(i, message) => {
                    // A permission denial must not bring a modal window over a game.
                    self.status = format!("Замер FPS не сохранён · {message}");
                    self.diagnostic = format!("{} · {}", self.games[i].name, self.status);
                    self.timer(h);
                }
                Done::System(rows) => {
                    self.system = rows;
                    self.screens = display::all();
                    self.status = "Конфигурация загружена из Windows".into();
                }
                Done::Dokan(result) => {
                    let message = result.map(|s| {
                        let message = s.message.clone();
                        self.dokan = Some(s);
                        message
                    });
                    self.settings_result(message);
                }
                Done::Settings(result) => self.settings_result(result),
                Done::Archived(i, msg) => {
                    self.games[i].plan = None;
                    self.games[i].watch = false;
                    self.save();
                    self.timer(h);
                    self.status = msg;
                }
                Done::RestoreOffer(i, reason) => {
                    self.status = "Запуск из GVA остановлен · проверьте состояние игры".into();
                    if question(
                        h,
                        &format!(
                            "{reason}\n\nВосстановить «{}» для проверки и обновления Steam? Закройте игру и приостановите загрузки. Новые файлы в папке будут отложены отдельно. Понадобится место под полную установку.",
                            self.games[i].name
                        ),
                    ) {
                        next = Some((i, Action::UpdateSteam));
                    }
                }
                Done::Unpacked(i, updating, msg) => {
                    self.games[i].plan = None;
                    self.save();
                    self.status = msg.clone();
                    if updating {
                        if question(
                            h,
                            &format!(
                                "{msg}\n\nОткрыть игру через Steam сейчас? Если Steam предложит обновление, дождитесь его завершения."
                            ),
                        ) {
                            next = Some((i, Action::Launch));
                        }
                    } else {
                        info(h, &msg)
                    }
                }
                Done::Prepared(i) => next = Some((i, Action::RunPrepared)),
                Done::Measured(i, msg, result) => {
                    self.games[i].fps_attempted[1] = true;
                    match result {
                        Ok(stats) => {
                            self.status = format!(
                                "{msg}  ·  {:.1} FPS  ·  1% low {:.1}",
                                stats.avg, stats.low
                            );
                            self.games[i].after = Some(stats);
                            if self.idx == i {
                                self.tab = 1;
                            }
                        }
                        Err(e) => {
                            self.status = format!("Замер не сохранён · {e}");
                            self.diagnostic = format!("{msg}\n\nЗамер не сохранён. {e:#}");
                        }
                    }
                    self.save();
                    self.timer(h);
                }
                Done::Archive(msg) => self.status = msg,
                Done::Error(s) => self.error(h, &s),
            }
            self.rx = None;
            self.packing = false;
        }
        if let Some((i, action)) = next {
            self.idx = i;
            self.page = i / 8;
            if action == Action::UpdateSteam {
                self.restore_steam(h, i, true);
            } else if let Err(e) = self.action(h, action) {
                self.error(h, &format!("{e:#}"));
            }
        }
        repaint(h)
    }
    fn restore_steam(&mut self, h: HWND, i: usize, update: bool) {
        let g = self.games[i].clone();
        self.finish_observation();
        self.packing = true;
        self.work(
            h,
            "Восстанавливаем установку и сверяем файлы…",
            move |stop, _| {
                Ok(Done::Unpacked(
                    i,
                    update,
                    crate::storage::restore(&g, update, stop)?,
                ))
            },
        );
    }
    fn pack_assets(&mut self, h: HWND, i: usize) {
        let g = self.games[i].clone();
        self.packing = true;
        self.work(
            h,
            "Проверяем ресурсы после выхода…",
            move |stop, progress| Ok(Done::Archive(crate::resources::store(&g, stop, progress)?)),
        );
    }
    pub fn error(&mut self, h: HWND, s: &str) {
        self.status = s.into();
        if unsafe { IsWindowVisible(h) } != 0 {
            info(h, s)
        }
    }
    fn finish_observation(&mut self) {
        if let Some(trace) = self.watcher.take() {
            if let Some(g) = self
                .games
                .iter_mut()
                .find(|g| g.link.is_none() && g.root == trace.root)
            {
                if let Err(e) = trace.stop(g) {
                    g.limited = true;
                    self.status = e.to_string()
                }
                self.save();
            }
        }
    }
    pub fn tick(&mut self, h: HWND) {
        let now = Instant::now();
        if self.armed.is_some() && self.armed_at.elapsed().as_secs() >= 300 {
            self.armed = None;
            self.armed_pid = None;
            self.status =
                "Время ожидания замера истекло. Повтор доступен на вкладке «До и после».".into();
            self.timer(h);
        }
        let dt = now.duration_since(self.last).as_secs().min(6);
        self.last = now;
        if let Some((root, code)) = self
            .session
            .as_ref()
            .and_then(|v| v.ended().map(|c| (v.root.clone(), c)))
        {
            self.session = None;
            if crate::protection::crash(code) {
                if let Some((i, g)) = self
                    .games
                    .iter_mut()
                    .enumerate()
                    .find(|(_, g)| g.link.is_none() && g.root == root && g.watch)
                {
                    g.watch = false;
                    g.fault = Some(format!(
                        "Аварийный выход 0x{code:08X} во время наблюдения. Причина неизвестна. Проверьте журнал Windows и целостность игры."
                    ));
                    self.status = format!(
                        "{}  ·  Аварийный выход 0x{code:08X}. Наблюдение приостановлено.",
                        g.name
                    );
                    if self.armed == Some(i) {
                        self.armed = None;
                    }
                    self.save();
                    self.timer(h);
                    repaint(h);
                }
            }
        }
        let fg = library::foreground();
        if let Some(mut chain) = self.chain.take() {
            let mut continuing = false;
            if let Some(i) = self
                .games
                .iter()
                .position(|g| g.link.as_ref().is_some_and(|l| l.shortcut == chain.owner))
            {
                let mut l = self.games[i].link.clone().unwrap();
                let count = l.folders.len();
                let old = l.pending.clone();
                let last = l.evidence.clone();
                let watch = self.games[i].watch && self.games[i].protection().is_none();
                let mut failed = false;
                match chain.poll(
                    &mut l,
                    &self.games,
                    watch,
                    fg.as_ref().map(|v| v.0).unwrap_or_default(),
                ) {
                    Ok(more) => continuing = more,
                    Err(e) => {
                        failed = true;
                        self.status = format!("Поиск завершён · {e}")
                    }
                }
                if !failed && !continuing && crate::resources::active(&self.games[i]) {
                    if !chain.exited {
                        self.status =
                            "Запуск игры не подтверждён · ресурсы оставлены на месте".into();
                    } else if !chain.resource_watch.as_ref().is_some_and(|w| w.ready) || self.busy {
                        continuing = true;
                    } else if crate::discovery::candidate(&l) {
                        l.evidence = "Игра закрыта · проверяем обновлённые ресурсы".into();
                        self.games[i].link = Some(l.clone());
                        self.pack_assets(h, i);
                    } else {
                        self.status =
                            "Проверка или загрузка не завершена · файлы оставлены на месте".into();
                    }
                }
                let changed = old != l.pending
                    || count != l.folders.len()
                    || last != l.evidence
                    || self.games[i].link.as_ref().is_some_and(|before| {
                        before.scan.as_ref().map(|s| (s.count, s.bytes))
                            != l.scan.as_ref().map(|s| (s.count, s.bytes))
                            || before.download.pending() != l.download.pending()
                    });
                if old != l.pending && l.pending.is_some() {
                    self.status =
                        "Найдена возможная игра · подтвердите связь в карточке ярлыка".into()
                }
                if !continuing && watch && l.trace_note.contains("Собираем") {
                    l.trace_note = format!("Сеанс завершён · найдено папок: {}", l.folders.len())
                }
                self.games[i].link = Some(l);
                if changed || !continuing {
                    self.save()
                }
            }
            if continuing {
                self.chain = Some(chain);
            }
            self.timer(h);
        }
        let active = fg.and_then(|(pid, p)| {
            self.games
                .iter()
                .enumerate()
                .position(|(i, g)| {
                    g.link.is_none()
                        && (g.watch
                            || (!self.busy && self.armed == Some(i) && !crate::storage::exists(g)))
                        && library::under(&p, &g.root)
                })
                .map(|i| (i, pid))
        });
        if !self.busy && self.armed.is_none() {
            if let Some((i, _)) = active {
                let g = &self.games[i];
                if g.watch && !crate::storage::exists(g) && g.first_measurement(g.changed()) {
                    self.arm_fps(h, i);
                }
            }
        }
        if self.watcher.as_ref().is_some_and(|t| {
            !active.is_some_and(|(i, pid)| t.pid == pid && self.games[i].root == t.root)
        }) {
            self.finish_observation()
        }
        if let Some((i, pid)) = active {
            if self.watcher.is_none() && !self.busy && self.games[i].watch && self.armed != Some(i)
            {
                self.watcher = monitor::Watcher::start(&self.games[i], pid);
                if self.watcher.is_none() {
                    let g = &mut self.games[i];
                    g.fault=Some("Windows не открыла запись файлов ETW. Проверьте права на журналы производительности. Это не доказывает конфликт с античитом.".into());
                    g.watch = false;
                    self.active = None;
                    self.armed = None;
                    self.status = "Запись ETW недоступна. Откройте «Сбой» в карточке игры.".into();
                    self.save();
                    self.timer(h);
                    repaint(h);
                    return;
                }
            }
            if self.session.as_ref().is_none_or(|v| v.pid != pid) {
                self.session = crate::protection::Session::start(&self.games[i], pid)
            }
        }
        let current_pid = active
            .filter(|(i, _)| self.armed == Some(*i))
            .map(|(_, pid)| pid);
        if current_pid != self.armed_pid {
            self.armed_pid = current_pid;
            self.since = now;
        }
        let idx = active.map(|a| a.0);
        if idx != self.active {
            if self.active.is_some() {
                self.save();
            }
            self.active = idx;
            self.since = now;
            self.session_counted = false;
        } else if let Some((i, pid)) = active {
            self.games[i].seconds += dt;
            if self.since.elapsed().as_secs() >= 60 && !self.session_counted {
                self.games[i].sessions += 1;
                self.session_counted = true
            }
            if self.checkpoint.elapsed().as_secs() >= 300 {
                self.save();
                self.checkpoint = now;
            }
            if !self.busy && self.armed == Some(i) && self.since.elapsed().as_secs() >= 15 {
                self.armed = None;
                let after = self.games[i].changed();
                self.games[i].fps_attempted[after as usize] = true;
                self.save();
                self.timer(h);
                if let Some(id) = &self.games[i].screen_id {
                    if *id != display::current().id {
                        self.status="Игра на другом экране. Перенесите её на выбранный монитор и повторите замер.".into();
                        repaint(h);
                        return;
                    }
                }
                self.finish_observation();
                let mut game = self.games[i].clone();
                self.work(
                    h,
                    "Записываем время кадров…",
                    move |stop, n| {
                        Ok(match monitor::capture(&mut game, pid, stop, n) {
                            Ok(msg) => Done::Profile(i, game, Ok(msg)),
                            Err(e) => Done::FpsError(i, format!("{e:#}")),
                        })
                    },
                );
            }
        }
        repaint(h)
    }
    fn arm_fps(&mut self, h: HWND, i: usize) {
        self.finish_observation();
        self.armed = Some(i);
        self.armed_pid = None;
        self.armed_at = Instant::now();
        self.since = self.armed_at;
        self.timer(h);
        self.status = format!(
            "{} · замер 90 с начнётся после 15 с в фокусе",
            self.games[i].name
        );
    }
    fn take_trial(&mut self, h: HWND, i: usize) -> Option<crate::fps::Trial> {
        if self.armed != Some(i) && !self.games[i].first_measurement(true) {
            return None;
        }
        self.armed = None;
        self.timer(h);
        Some(crate::fps::Trial::new(&self.games[i]))
    }
    fn play_archive(&mut self, h: HWND, i: usize) -> Result<()> {
        let Some(g) = self.games.get_mut(i) else {
            return Ok(());
        };
        g.refresh_guard();
        ensure!(
            g.guard.is_none()
                && g.protection().is_none()
                && g.link.is_none()
                && g.workshop_owner.is_none(),
            "Запуск из GVA отключён для защищённых игр, ярлыков и мастерской."
        );
        let Some(archive) = choose_file(h, false, true, true) else {
            return Ok(());
        };
        let exe = if g.steam.is_none() {
            info(
                h,
                "Выберите EXE игры в установленной папке. Откроется соответствующий файл из архива.",
            );
            let Some(p) = choose_program(h) else {
                return Ok(());
            };
            Some(p)
        } else {
            None
        };
        let method = if g.steam.is_some() {
            "После сверки с архивом временно переместим оригинал внутри steamapps\\common и подключим рабочую папку на его место. После выхода вернём оригинал. Не завершайте GameCompress принудительно. При сбое см. файл RECOVERY.txt в папке .gva-* рядом с игрой."
        } else {
            "Запустим EXE во временной папке. Установленная папка не изменится."
        };
        if !question(
            h,
            &format!(
                "Экспериментальный запуск «{}» из GVA?\n\nДля запуска игр из GVA требуется драйвер Dokan. Проверить версию или установить драйвер можно на вкладке «Настройки».\n\n{method}\n\nПосле выхода изменения внутри игры сохраняются рядом с архивом в папке .gva.changes. Храните её вместе с GVA. Сделайте отдельную копию важных сохранений.\n\nВ адаптивном режиме локально сохраняются частоты чтения участков игры.\nТолько для игр без античита и активных обновлений.",
                g.name
            ),
        ) {
            return Ok(());
        }
        let game = g.clone();
        crate::drivers::require()?;
        self.finish_observation();
        let trial = self.take_trial(h, i);
        self.packing = true;
        self.work(
            h,
            "Сверяем архив с игрой перед подключением…",
            move |_, progress| {
                let msg =
                    crate::play::run(&game, &archive, exe.as_deref(), progress, trial.as_ref())?;
                let mut done = game_finished(i, msg, trial);
                if let Done::Measured(_, _, Ok(stats)) = &mut done {
                    stats.trial_bytes = archive.metadata().ok().and_then(|meta| {
                        meta.len()
                            .checked_add(gamevault::changes_bytes(&archive).ok()?)
                    });
                }
                Ok(done)
            },
        );
        Ok(())
    }
    pub fn action(&mut self, h: HWND, a: Action) -> Result<()> {
        use Action::*;
        if matches!(a, Minimize | Hide) {
            unsafe {
                PostMessageW(h, if a == Hide { WM_CLOSE } else { WM_APP + 25 }, 0, 0);
            }
            return Ok(());
        }
        if a == Cancel {
            self.cancel.store(true, Ordering::Relaxed);
            self.status = "Завершаем текущую операцию…".into();
            return Ok(());
        }
        if a == Exit {
            ensure!(
                !self.busy,
                "Дождитесь завершения операции или нажмите «Стоп»."
            );
            self.finish_observation();
            self.chain = None;
            self.save();
            unsafe {
                PostMessageW(h, WM_APP + 24, 0, 0);
            }
            return Ok(());
        }
        if a == Tab(SETTINGS) || (a == Refresh && self.tab == SETTINGS) {
            self.tab = SETTINGS;
            if self.dokan.is_none() || (a == Refresh && !self.busy) {
                let local = drivers::status();
                if self.diagnostic.is_empty() || a == Refresh {
                    self.diagnostic = local.message.clone();
                }
                self.dokan = Some(local);
            }
            return Ok(());
        }
        if a == Diagnostics {
            info(h, &self.diagnostic);
            return Ok(());
        }
        if self.chain.is_some()
            && matches!(
                a,
                Refresh
                    | Rescan
                    | Folder(_)
                    | Shortcut
                    | Forget
                    | Workshop
                    | PlayArchive
                    | StoreSteam
                    | UpdateSteam
                    | RestoreSteam
                    | CompressAssets
                    | ReturnAssets
                    | RunPrepared
            )
        {
            anyhow::bail!("Сначала завершите поиск в карточке активного ярлыка");
        }
        if self.busy && !matches!(a, Tab(_) | Select(_) | Prev | Next | Help) {
            return Ok(());
        }
        if matches!(
            a,
            Refresh
                | Rescan
                | Folder(_)
                | Forget
                | Protection
                | Workshop
                | Toggle(_)
                | Analyse
                | Deep
                | Change
        ) {
            self.finish_observation();
        }
        let i = self.idx;
        if self.games.get(i).is_some_and(crate::resources::active) {
            ensure!(
                !matches!(a, Forget | FindAssets | NextAsset),
                "Сначала верните ресурсы и отключите их автосжатие."
            );
        }
        if let Some(g) = self.games.get(i).filter(|g| crate::storage::exists(g)) {
            ensure!(
                !matches!(a, Forget | Analyse | Deep | Change),
                "Откройте «Архивы» для управления игрой в GVA."
            );
            if matches!(a, Launch | PlayArchive) && !crate::storage::updating(g) {
                let game = g.clone();
                crate::drivers::require()?;
                self.finish_observation();
                let trial = self.take_trial(h, i);
                self.packing = true;
                self.work(
                    h,
                    "Проверяем GVA, сохранения и версию Steam…",
                    move |_, progress| {
                        Ok(
                            match crate::storage::start(&game, progress, trial.as_ref()) {
                                Ok(msg) => game_finished(i, msg, trial),
                                Err(e) => Done::RestoreOffer(i, format!("{e:#}")),
                            },
                        )
                    },
                );
                return Ok(());
            }
        }
        match a {
            CheckDokan => self.settings_work(
                h,
                "Проверяем обновления Dokan…",
                || Done::Dokan(drivers::check()),
            ),
            InstallDokan if self.can_install_dokan() => self.settings_work(
                h,
                "Проверяем установщик Dokan…",
                || Done::Dokan(drivers::install()),
            ),
            ProbeDokan if self.dokan.as_ref().is_some_and(|s| s.installed.is_some()) => {
                if let Some(src) = choose_file(h, false, true, true) {
                    self.settings_work(
                        h,
                        "Проверяем чтение GVA через Dokan…",
                        move || Done::Settings(drivers::probe(&src)),
                    );
                }
            }
            CheckLauncher => self.settings_work(
                h,
                "Проверяем обновления GameCompress…",
                || Done::Settings(drivers::check_launcher()),
            ),
            UpdateLauncher => self.settings_work(
                h,
                "Проверяем обновление GameCompress…",
                || Done::Settings(drivers::update_launcher()),
            ),
            Help => info(
                h,
                "1. Отметьте игры для записи файлов ETW. Игра в фокусе проверяется раз в 5 секунд. Учитываются успешные записи от минуты, нужны 3 запуска и 2 часа. Открытия и чтения видны не всегда.\n\n2. Режим Rust записывает 90 секунд после 15 секунд в фокусе один раз до и один раз после сжатия. На вкладке «До и после» можно выключить автозамер или повторить тест вручную. Для ETW могут потребоваться дополнительные права.\n\n3. Закройте игру. Выполните анализ и подтвердите сжатие. После него повторите замер. Сверьте частоту, настройки и сцену. Нажмите «Распаковать», чтобы убрать наше сжатие.\n\nКрестик прячет окно. Выход — через меню значка в трее. Данные хранятся локально.",
            ),
            Tab(t) => {
                self.tab = t;
                if t == 2 && !self.busy && self.system.is_empty() {
                    self.work(
                        h,
                        "Читаем параметры компьютера…",
                        |_, _| Ok(Done::System(library::hardware()?)),
                    )
                }
            }
            Refresh | Rescan => {
                self.art.clear();
                if self.tab == 2 && a != Rescan {
                    self.work(
                        h,
                        "Обновляем параметры ПК…",
                        |_, _| Ok(Done::System(library::hardware()?)),
                    )
                } else {
                    self.armed = None;
                    let g = self.games.clone();
                    self.work(
                        h,
                        "Ищем установленные игры…",
                        move |_, _| Ok(Done::Library(library::discover(g))),
                    )
                }
            }
            Shortcut => {
                if let Some(p) = choose_program(h) {
                    self.work(h, "Читаем ярлык…", move |_, _| {
                        Ok(Done::Link(crate::chain::add(p)?))
                    })
                }
            }
            Folder(single) => {
                if let Some(path) = pick(h) {
                    let mut g = self.games.clone();
                    self.work(h, "Поиск игр в папке…", move |_, _| {
                        library::manual(&mut g, &path, single)?;
                        Ok(Done::Library(g))
                    })
                }
            }
            Select(n) => {
                if n < self.games.len() {
                    self.idx = n;
                    self.screen_page = 0;
                    self.config = self.games.get(n).and_then(display::cs2);
                    if matches!(self.tab, 2 | 4 | SETTINGS) {
                        self.tab = 0
                    }
                }
            }
            Toggle(n) => {
                if let Some(g) = self.games.get_mut(n) {
                    if g.link.is_some() {
                        if !g.watch
                            && !question(
                                h,
                                "Собирать папки игровых ресурсов? После запуска ярлыка учитываются открытия игровых контейнеров выбранным лаунчером и подтверждённой игрой. Пути сохраняются на этом ПК. Для ETW нужны права Windows.",
                            )
                        {
                            return Ok(());
                        }
                        g.watch = !g.watch;
                        let l = g.link.as_mut().unwrap();
                        l.trace_note = if g.watch {
                            "При запуске проверим доступ к ETW"
                        } else {
                            "Запись файлов отключена"
                        }
                        .into();
                        if !g.watch {
                            if let Some(c) = self.chain.as_mut().filter(|c| c.owner == l.shortcut) {
                                c.disable();
                            }
                        }
                        self.save();
                        self.timer(h);
                        return Ok(());
                    }
                    if g.protection().is_some() {
                        info(h, crate::protection::NOTICE);
                        return Ok(());
                    }
                    if g.workshop_owner.is_some() {
                        info(h, "Наблюдение за мастерской включается у основной игры.");
                        return Ok(());
                    }
                    if !g.watch
                        && !question(
                            h,
                            "Наблюдать за этой игрой? Пока окно в фокусе, Windows ETW будет учитывать открытия, чтение и запись файлов игры и её мастерской. Данные остаются на ПК. Нужны права ETW. Возможна дополнительная нагрузка.",
                        )
                    {
                        return Ok(());
                    }
                    g.watch = !g.watch;
                    if !g.watch {
                        if self.session.as_ref().is_some_and(|s| s.root == g.root) {
                            self.session = None
                        }
                        if self.armed == Some(n) {
                            self.armed = None
                        }
                        if self.active == Some(n) {
                            self.active = None
                        }
                    }
                    self.status = if g.watch {
                        "Тихое наблюдение включено  ·  Для записи FPS нажмите «Замер 90 с»"
                    } else {
                        "Наблюдение выключено"
                    }
                    .into();
                    self.save();
                    self.timer(h);
                    self.action(h, Select(n))?;
                }
            }
            Prev => self.page = self.page.saturating_sub(1),
            Next => {
                if (self.page + 1) * 8 < self.games.len() {
                    self.page += 1;
                }
            }
            Auto => {
                let (k, _) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
                    .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")?;
                if self.auto {
                    k.delete_value("GameCompress")?
                } else {
                    k.set_value(
                        "GameCompress",
                        &format!("\"{}\" --tray", std::env::current_exe()?.display()),
                    )?
                }
                self.auto = !self.auto;
            }
            FpsUac => {
                let next = !self.fps_uac;
                if next
                    && !question(
                        h,
                        "Разрешить запрос UAC для встроенного замера FPS, если Windows закрывает доступ к ETW?\n\nПри начале замера подтвердите запуск модуля GameCompress и вернитесь к игре. Повышенные права получит только сборщик событий. Игра и основной лаунчер останутся с обычными правами.",
                    )
                {
                    return Ok(());
                }
                library::save(&library::home().join("fps-uac.json"), &next)?;
                self.fps_uac = next;
                self.diagnostic = if next {
                    "При отказе ETW только модуль FPS запросит права через UAC."
                } else {
                    "Запросы UAC для FPS отключены."
                }
                .into();
            }
            HudCorner(c) => {
                let next = if c == 0 {
                    (!self.hud.0, self.hud.1)
                } else {
                    (true, c.clamp(1, 4))
                };
                library::save(&library::home().join("hud.json"), &next)?;
                self.hud = next;
                self.status = if next.0 {
                    "FPS и 1% low будут видны во время замера Rust в оконном режиме."
                } else {
                    "Счётчик поверх игры выключен."
                }
                .into();
            }
            TailFps => self.tail_fps = !self.tail_fps,
            AutoFps => {
                let g = &mut self.games[i];
                g.fps_auto_off = !g.fps_auto_off;
                if g.fps_auto_off && self.armed == Some(i) {
                    self.armed = None;
                    self.timer(h);
                }
                self.save();
            }
            NativeFps(native) => {
                if let Some(g) = self.games.get_mut(i) {
                    ensure!(
                        self.armed != Some(i),
                        "Отмените ожидание замера, чтобы сменить способ записи."
                    );
                    g.fps_presentmon = !native;
                    self.status=if native{"Rust · FPS и время между вызовами Present в DirectX, без замера задержки клика."}else{"PresentMon · FPS и доступные метрики задержки."}.into();
                    self.save();
                }
            }
            Dense => {
                if let Some(g) = self.games.get_mut(i) {
                    g.dense = !g.dense;
                    self.status = if g.dense {
                        "Все файлы · плотное сжатие до 256 КиБ"
                    } else {
                        "При упаковке только часто читаемые участки получат блоки 32 КиБ"
                    }
                    .into();
                    self.save()
                }
            }
            RunLink | RunPrepared | ConfirmLink | DismissLink | OpenLinked | FindAssets
            | NextAsset | StopLink | Sample | CompressAssets | ReturnAssets => {
                let Some(l) = self.games.get(i).and_then(|g| g.link.clone()) else {
                    return Ok(());
                };
                match a {
                    CompressAssets => {
                        ensure!(
                            self.chain.is_none() && crate::discovery::candidate(&l),
                            "Сначала запустите ярлык из GameCompress и дождитесь завершения загрузки и сканирования"
                        );
                        let g = &self.games[i];
                        let root = l.folders.first().context("Выберите папку ресурсов")?;
                        if question(
                            h,
                            &format!(
                                "Включить перенос .resource в GVA для «{}»?\n\n{}\n\nТолько для повторно скачиваемого кэша. После полной сверки выбранные файлы будут удалены, архив сохранится в {}. Не используйте для личных файлов.\n\nВсегда запускайте этот ярлык через GameCompress. Перед открытием вернём ресурсы. Повторное сжатие возможно только после подтверждённого выхода из привязанной игры, закрытия лаунчера и 30 секунд без обновлений. Если игра не распознана, файлы останутся на месте. Для отключения выберите «Вернуть файлы».\n\nПродолжить?",
                                g.name,
                                root.display(),
                                g.file("resources").display()
                            ),
                        ) {
                            self.pack_assets(h, i);
                        }
                    }
                    ReturnAssets => {
                        let g = self.games[i].clone();
                        if question(
                            h,
                            "Вернуть файлы .resource и отключить автосжатие? Коллизии не перезаписываются. Проверенная копия GVA удаляется только при совпадении всех файлов.",
                        ) {
                            self.packing = true;
                            self.work(
                                h,
                                "Возвращаем ресурсы…",
                                move |stop, _| {
                                    Ok(Done::Archive(crate::resources::restore(&g, true, stop)?))
                                },
                            );
                        }
                    }
                    RunLink if crate::resources::active(&self.games[i]) => {
                        ensure!(self.chain.is_none(), "Уже есть активный запуск");
                        let g = self.games[i].clone();
                        self.packing = true;
                        self.work(
                            h,
                            "Восстанавливаем ресурсы до запуска лаунчера…",
                            move |stop, _| {
                                crate::resources::restore(&g, false, stop)?;
                                ensure!(
                                    !stop.load(Ordering::Relaxed),
                                    "Запуск отменён, файлы восстановлены"
                                );
                                Ok(Done::Prepared(i))
                            },
                        );
                    }
                    RunLink | RunPrepared => {
                        ensure!(self.chain.is_none(), "Уже есть активный запуск");
                        let helper = if self.games[i].watch
                            && l.target
                                .file_name()
                                .is_some_and(|n| n.eq_ignore_ascii_case("Majestic Launcher.exe"))
                            && question(
                                h,
                                "Записать обращения лаунчера и игры к контейнерам и метаданным на этом запуске? Только для наблюдателя GameCompress появится UAC. Без него останется сканирование папок и журнала.",
                            ) {
                            match crate::discovery::Helper::begin(h) {
                                Ok(v) => Some(v),
                                Err(e) => {
                                    info(h, &format!("{e}. Продолжим без отдельного наблюдателя."));
                                    None
                                }
                            }
                        } else {
                            None
                        };
                        let mut chain = crate::chain::Session::start(h, &l)?;
                        chain.observed.helper = helper;
                        let g = &mut self.games[i];
                        let l = g.link.as_mut().unwrap();
                        l.scan = None;
                        l.opened = 0;
                        l.download = Default::default();
                        l.pending = None;
                        l.evidence = "Ищем игру, включая запуск через другой клиент".into();
                        if g.watch {
                            chain.begin(l)
                        }
                        self.chain = Some(chain);
                        self.timer(h);
                        self.status =
                            "Поиск запущен на 5 минут · игру можно открыть через другой клиент"
                                .into();
                    }
                    StopLink => {
                        ensure!(
                            self.chain.as_ref().is_some_and(|c| c.owner == l.shortcut),
                            "Другой ярлык"
                        );
                        if let Some(mut c) = self.chain.take() {
                            c.end(self.games[i].link.as_mut().unwrap());
                        }
                        self.timer(h);
                        let link = self.games[i].link.as_mut().unwrap();
                        link.evidence = "Наблюдение остановлено".into();
                        link.trace_note.clear();
                        self.status = "Сеанс завершён · игра продолжает работать".into()
                    }
                    DismissLink => {
                        if let Some(c) = self.chain.as_mut().filter(|c| c.owner == l.shortcut) {
                            c.dismiss()
                        }
                        let link = self.games[i].link.as_mut().unwrap();
                        link.pending = None;
                        link.evidence = "Совпадение отклонено".into();
                    }
                    ConfirmLink | OpenLinked => {
                        let Some(p) = (if a == ConfirmLink {
                            l.pending
                        } else {
                            l.linked
                        }) else {
                            return Ok(());
                        };
                        ensure!(p.is_file(), "Файл игры больше не найден");
                        if a == ConfirmLink
                            && !question(
                                h,
                                &format!(
                                    "Запомнить эту игру для ярлыка «{}»?\n\n{}\n\nВремя запуска само по себе не доказывает связь. При включённой галочке GameCompress сможет учитывать папки игровых ресурсов.",
                                    self.games[i].name,
                                    p.display()
                                ),
                            )
                        {
                            return Ok(());
                        }
                        let pos = self
                            .games
                            .iter()
                            .enumerate()
                            .filter(|(_, g)| {
                                g.link.is_none()
                                    && g.workshop_owner.is_none()
                                    && library::under(&p, &g.root)
                            })
                            .max_by_key(|(_, g)| g.root.components().count())
                            .map(|(n, _)| n);
                        let n = if let Some(n) = pos {
                            n
                        } else {
                            let root = p.parent().ok_or_else(|| anyhow::anyhow!("Нет каталога"))?;
                            library::manual(&mut self.games, root, true)?;
                            self.games
                                .iter()
                                .position(|g| g.link.is_none() && library::under(&p, &g.root))
                                .ok_or_else(|| anyhow::anyhow!("Укажите папку через «Игра»"))?
                        };
                        if a == ConfirmLink {
                            let link = self.games[i].link.as_mut().unwrap();
                            link.linked = Some(p);
                            link.pending = None;
                            link.evidence = "Связь подтверждена".into();
                            self.status="Игра привязана · полная статистика чтений включается в карточке игры".into();
                        } else {
                            self.idx = n;
                            self.page = n / 8;
                            self.tab = 0;
                            self.config = display::cs2(&self.games[n]);
                        }
                    }
                    FindAssets => {
                        if let Some(folder) = pick(h) {
                            use std::os::windows::fs::MetadataExt;
                            ensure!(
                                folder.parent().is_some()
                                    && folder.symlink_metadata()?.file_attributes() & 0x400 == 0,
                                "Нужна отдельная папка без ссылок"
                            );
                            let v = &mut self.games[i].link.as_mut().unwrap().folders;
                            v.retain(|d| *d != folder);
                            v.insert(0, folder);
                            v.truncate(128);
                        }
                    }
                    NextAsset => {
                        let v = &mut self.games[i].link.as_mut().unwrap().folders;
                        if v.len() > 1 {
                            v.rotate_left(1);
                        }
                    }
                    Sample => {
                        use std::{os::windows::process::CommandExt, process::Command};
                        let Some(root) = l.folders.first().cloned() else {
                            return Ok(());
                        };
                        ensure!(
                            self.chain.is_none() && !library::running(&root),
                            "Завершите наблюдение и закройте игру перед анализом"
                        );
                        if !question(
                            h,
                            &format!(
                                "Проверить сжимаемость игровых контейнеров в папке и подпапках?\n\n{}\n\nТолько чтение. Результат будет сохранён в CSV.",
                                root.display()
                            ),
                        ) {
                            return Ok(());
                        }
                        let report = self.games[i].file(&format!(
                            "{}.csv",
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)?
                                .as_millis()
                        ));
                        self.packing = true;
                        self.work(
                            h,
                            "Проверяем образцы игровых ресурсов…",
                            move |_, _| {
                                let out = crate::vault_command()?
                                    .arg("survey")
                                    .arg(root)
                                    .arg(&report)
                                    .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
                                    .output()?;
                                ensure!(
                                    out.status.success(),
                                    "{}",
                                    String::from_utf8_lossy(&out.stderr)
                                );
                                let result = String::from_utf8_lossy(&out.stdout);
                                let metric = |key: &str| {
                                    result
                                        .split_whitespace()
                                        .find_map(|s| s.strip_prefix(key))
                                        .unwrap_or("—")
                                };
                                let _ = Command::new(
                                    PathBuf::from(
                                        std::env::var_os("SystemRoot").unwrap_or_default(),
                                    )
                                    .join("explorer.exe"),
                                )
                                .arg("/select,")
                                .arg(&report)
                                .spawn();
                                Ok(Done::Archive(format!(
                                    "Файлов {} · кандидатов {} · ошибок {} · {}",
                                    metric("files="),
                                    metric("candidates="),
                                    metric("unreadable="),
                                    report.file_name().unwrap().to_string_lossy()
                                )))
                            },
                        )
                    }
                    _ => {}
                }
                self.save();
            }
            PlayArchive => self.play_archive(h, i)?,
            StoreSteam => {
                let mut g = self.games[i].clone();
                g.refresh_guard();
                let prompt = if crate::storage::updating(&g) {
                    "Обновление в Steam завершено и игра проверена? После сверки нового архива предыдущий GVA будет удалён."
                } else {
                    "Заменить установленную игру архивом? Запускайте её через GameCompress. Перед удалением программы верните обычную папку."
                };
                if question(
                    h,
                    &format!(
                        "«{}»\n\n{prompt}\n\nДля запуска игр из GVA требуется драйвер Dokan. Его можно установить на вкладке «Настройки».\n\nПосле полной проверки удалим исходные файлы игры. GVA в steamapps\\GameCompress-{} останется единственной игровой копией. Предварительно сохраните важные данные отдельно. Закройте игру и остановите обновления. Не используйте для игр с античитом, модами или сохранениями внутри папки установки.\n\nПродолжить?",
                        g.name,
                        g.steam.unwrap_or_default()
                    ),
                ) {
                    self.finish_observation();
                    self.armed = None;
                    self.packing = true;
                    self.work(
                        h,
                        "Готовим архив Steam…",
                        move |stop, progress| {
                            Ok(Done::Archived(
                                i,
                                crate::storage::store(&g, stop, progress)?,
                            ))
                        },
                    );
                }
            }
            UpdateSteam | RestoreSteam => {
                let msg = if a == UpdateSteam {
                    "Восстановить обычную папку для обновления Steam? Старый GVA останется до повторной упаковки."
                } else {
                    "Восстановить обычную папку и удалить управляемый GVA после полной сверки?"
                };
                if question(
                    h,
                    &format!(
                        "{msg}\n\nЗакройте игру и приостановите загрузки. Понадобится место под полную установку. Новые файлы будут сохранены отдельно."
                    ),
                ) {
                    self.restore_steam(h, i, a == UpdateSteam);
                }
            }
            Vault(cmd) => {
                let game = self.games.get(i);
                let mut packing = crate::ranges::Packing::default();
                let src = if cmd == "pack" {
                    let Some(g) = game else { return Ok(()) };
                    ensure!(g.link.is_none(), "Выберите карточку игры");
                    ensure!(
                        !library::running(g.play_root()) && !crate::protection::checker(),
                        "Закройте игру и дождитесь завершения проверок"
                    );
                    if !question(
                        h,
                        "Создать отдельную копию игры? Для уменьшения самой папки используйте «Сжать папку» на вкладке «Обзор». Дождитесь окончания обновлений и закройте игру. Файлы останутся на месте.\n\nДля запуска игр из GVA требуется драйвер Dokan. Упаковка и восстановление работают без него.",
                    ) {
                        return Ok(());
                    }
                    packing = crate::ranges::Packing::for_game(g);
                    g.root.clone()
                } else {
                    let Some(v) = choose_file(h, false, true, true) else {
                        return Ok(());
                    };
                    v
                };
                let dst = match cmd {
                    "verify" => None,
                    "pack" => {
                        let Some(v) = choose_file(h, true, true, true) else {
                            return Ok(());
                        };
                        Some(v)
                    }
                    _ => {
                        let Some(parent) = pick(h) else { return Ok(()) };
                        Some(parent.join(format!(
                            "{} - GameVault",
                            src.file_stem().unwrap_or_default().to_string_lossy()
                        )))
                    }
                };
                self.packing = true;
                self.work(
                    h,
                    "GameVault  ·  Обработка и проверка архива…",
                    move |stop, _| archive(cmd, src, dst, None, stop, Some(packing)),
                )
            }
            Archive(cmd) => {
                let Some(src) = choose_file(h, false, cmd != "pack", false) else {
                    return Ok(());
                };
                let dst = if cmd == "verify" {
                    None
                } else {
                    let Some(d) = choose_file(h, true, cmd == "pack", false) else {
                        return Ok(());
                    };
                    Some(d)
                };
                let json = self
                    .games
                    .get(i)
                    .map(|g| g.file("tuning.json"))
                    .filter(|p| p.is_file());
                self.packing = true;
                self.work(
                    h,
                    "GamePack  ·  Обработка и проверка данных…",
                    move |stop, _| archive(cmd, src, dst, json, stop, None),
                )
            }
            _ if self.games.get(i).is_none() => {}
            Strategy(cold) => {
                let game = &mut self.games[i];
                if game.cold() == cold || game.changed() {
                    return Ok(());
                }
                if !cold && game.guard.is_some() {
                    ensure!(
                        game.enough(),
                        "Сначала соберите 3 запуска и 120 минут успешной записи."
                    );
                    if !question(
                        h,
                        "Разрешить подбор для файлов, которые читает игра? Совместимость с античитом и влияние на кадры заранее неизвестны.",
                    ) {
                        return Ok(());
                    }
                }
                game.cold_only = cold;
                game.include_used = !cold;
                game.plan = None;
                self.tab = 0;
                self.status = "Настройки сохранены. Повторите анализ игры.".into();
                self.save();
            }
            Workshop => {
                let Some(mut child) = self.games[i].workshop() else {
                    return Ok(());
                };
                let owner = &self.games[i];
                child.passes = owner.passes;
                child.coverage = owner.coverage;
                child.first_seen = owner.first_seen;
                let index =
                    if let Some(index) = self.games.iter().position(|v| v.root == child.root) {
                        let target = &mut self.games[index];
                        target.passes = child.passes;
                        target.coverage = child.coverage;
                        target.first_seen = child.first_seen;
                        index
                    } else {
                        self.games.push(child);
                        self.games.len() - 1
                    };
                self.page = index / 8;
                self.action(h, Select(index))?;
                self.save();
                self.status = "Мастерская  ·  Наблюдение включается у основной игры".into();
            }
            Report => {
                let path = self.games[i].file("inventory.csv");
                ensure!(
                    path.is_file(),
                    "Сначала нажмите «Анализ» для создания отчёта."
                );
                unsafe {
                    ShellExecuteW(
                        h,
                        wide("open").as_ptr(),
                        wide("notepad.exe").as_ptr(),
                        wide(format!("\"{}\"", path.display())).as_ptr(),
                        std::ptr::null(),
                        SW_SHOW,
                    );
                }
            }
            NextScreens => {
                self.screen_page = (self.screen_page + 1) % self.screens.len().div_ceil(2).max(1);
            }
            Screen(n) => {
                let id = match n {
                    Some(idx) => Some(
                        self.screens
                            .get(idx)
                            .ok_or_else(|| anyhow::anyhow!("Обновите список мониторов"))?
                            .id
                            .clone(),
                    ),
                    None => None,
                };
                let g = &mut self.games[i];
                if g.screen_id != id {
                    g.screen_id = id;
                    if !g.changed() {
                        g.plan = None;
                    }
                    self.status =
                        "Монитор сохранён для этой игры. Перед сжатием повторите анализ.".into();
                    self.save();
                }
            }
            Protection => {
                let g = &mut self.games[i];
                if let Some(reason) = &g.fault {
                    if question(
                        h,
                        &format!(
                            "{reason}\n\nСбросить предупреждение после проверки? Наблюдение можно включить заново вручную."
                        ),
                    ) {
                        g.fault = None;
                        g.plan = None;
                        self.save()
                    }
                    return Ok(());
                }
                if !g.cautious && g.guard.is_some() {
                    info(
                        h,
                        "Обнаружен античит. По вашей отметке ETW учитывает обращения к файлам игры в фокусе. FPS записывается отдельно. Службы и настройки античита не изменяются.",
                    );
                }
                if !question(
                    h,
                    if g.cautious {
                        "Снять ручное ограничение для этой игры? Для игр с античитом рекомендуем оставить его включённым."
                    } else {
                        "Включить защитный режим для этой игры? Наблюдение, сбор FPS и новое сжатие будут отключены. Анализ и восстановление останутся доступны."
                    },
                ) {
                    return Ok(());
                }
                g.cautious = !g.cautious;
                if g.cautious {
                    g.watch = false;
                    if self.armed == Some(i) {
                        self.armed = None
                    }
                    if self.active == Some(i) {
                        self.active = None
                    }
                }
                self.status = if g.cautious {
                    "Защитный режим включён"
                } else {
                    "Ручное ограничение снято"
                }
                .into();
                self.timer(h);
                self.save();
            }
            Forget => {
                ensure!(!self.games[i].changed(), "Сначала распакуйте игру.");
                if question(
                    h,
                    "Удалить запись только из библиотеки? Игровые файлы останутся на месте. Автопоиск может снова найти игру.",
                ) {
                    self.games.remove(i);
                    self.idx = 0;
                    self.page = 0;
                    self.active = None;
                    self.armed = None;
                    self.config = self.games.first().and_then(display::cs2);
                    self.timer(h);
                    self.save();
                }
            }
            Launch => {
                self.games[i].refresh_guard();
                let g = &self.games[i];
                let path = if let Some(id) = g.steam {
                    format!("steam://rungameid/{id}")
                } else {
                    g.root.to_string_lossy().to_string()
                };
                ensure!(
                    unsafe {
                        ShellExecuteW(
                            h,
                            wide("open").as_ptr(),
                            wide(path).as_ptr(),
                            std::ptr::null(),
                            std::ptr::null(),
                            SW_SHOW,
                        )
                    } as usize
                        > 32,
                    "Не удалось открыть игру или папку"
                );
                if self.armed.is_none() && g.first_measurement(g.changed()) {
                    self.arm_fps(h, i);
                }
            }
            Test => {
                if self.games[i].workshop_owner.is_some() {
                    return Ok(());
                }
                self.games[i].refresh_guard();
                ensure!(
                    self.games[i].protection().is_none(),
                    crate::protection::NOTICE
                );
                if self.armed == Some(i) {
                    self.armed = None;
                    if self.games[i].watch {
                        let side = self.games[i].changed() as usize;
                        self.games[i].fps_attempted[side] = true;
                        self.save();
                    }
                    self.timer(h);
                    self.status = "Ожидание отключено".into();
                    return Ok(());
                }
                let game = &self.games[i];
                let mode = if !game.fps_presentmon {
                    "Rust запишет ритм Present для DirectX. Задержка до экрана и от клика в этом режиме не измеряется."
                } else {
                    "PresentMon измерит FPS и доступные задержки."
                };
                let start = if crate::storage::exists(game) {
                    "После подтверждения запустите игру из GVA через GameCompress."
                } else {
                    "Запустите игру и перейдите к выбранной сцене."
                };
                if !question(
                    h,
                    &format!(
                        "Записать 90 секунд после 15 секунд в фокусе?\n\n{start} {mode}\n\nДля ETW могут потребоваться дополнительные права Windows. Повторите одну сцену с теми же настройками и режимом замера. Успешный замер заменит предыдущий для этой стороны сравнения."
                    ),
                ) {
                    return Ok(());
                }
                self.arm_fps(h, i);
            }
            Analyse | Deep | Change => {
                let mut game = self.games[i].clone();
                let job = if a == Deep {
                    if !question(
                        h,
                        "Сравнить все четыре метода на временных копиях? Это приоритет размера. Файлы без истории чтения получат самый компактный метод. Проверка может занять часы и записать на диск несколько объёмов игры. Закройте игру. Оригиналы останутся без изменений.",
                    ) {
                        return Ok(());
                    }
                    Job::Deep
                } else if a == Analyse {
                    Job::Scan
                } else if game.changed() {
                    Job::Undo
                } else {
                    Job::Pack
                };
                if job == Job::Pack {
                    ensure!(
                        !crate::protection::guarded(&game),
                        crate::protection::NOTICE
                    );
                    ensure!(
                        game.plan.as_ref().is_some_and(|p| p.adaptive),
                        "Повторите анализ для адаптивного сжатия"
                    );
                    let plan = game.plan.as_ref().unwrap();
                    ensure!(
                        plan.applicable(),
                        "Нет подходящего режима. Выполните анализ."
                    );
                    if game.guard.is_some()
                        && !question(
                            h,
                            "В игре обнаружен античит. Совместимость с WOF не подтверждена. Убедитесь, что игра, проверка и обновление завершены. Продолжить?",
                        )
                    {
                        return Ok(());
                    }
                    let method = if plan.deep.is_some() {
                        "полный подбор по размеру"
                    } else {
                        plan.choice()
                            .ok_or_else(|| anyhow::anyhow!("Нет подходящего режима"))?
                            .name
                            .as_str()
                    };
                    if !question(
                        h,
                        &format!(
                            "Сжать подходящие файлы {}?\nБазовый метод — {}. Для отдельных файлов метод зависит от частоты чтения и результатов калибровки.\n\n{}\n\nЗакройте игру и обновления. Изменения применяются к файлам по очереди. Журнал позволяет снять сжатие, но не заменяет резервную копию. Сохраните важные данные отдельно.",
                            game.name,
                            method,
                            game.root.display()
                        ),
                    ) {
                        return Ok(());
                    }
                }
                if job == Job::Undo
                    && !question(
                        h,
                        "Снять WOF-сжатие с файлов, записанных в журнале этой игры? Изменённые файлы будут пропущены.",
                    )
                {
                    return Ok(());
                }
                self.armed = None;
                self.work(
                    h,
                    "Проверяем папку игры…",
                    move |stop, n| {
                        let res = engine::run(
                            &mut game,
                            job,
                            &Work {
                                cancel: stop,
                                notify: n,
                            },
                        );
                        Ok(Done::Profile(i, game, res))
                    },
                );
            }
            More => {
                self.tab = if self.tab == 4 { 0 } else { 4 };
            }
            Algorithm(code) => {
                if !self.games[i].changed() && self.games[i].protection().is_none() {
                    if let Some(plan) = &mut self.games[i].plan {
                        if plan.deep.is_some() {
                            return Ok(());
                        }
                        plan.manual = code;
                        self.status = if code.is_some() {
                            "Режим выбран вручную. Для применения нажмите «Сжать игру»."
                        } else {
                            "Автоподбор восстановлен."
                        }
                        .into();
                        self.save();
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn choose_file(h: HWND, save: bool, archive: bool, vault: bool) -> Option<PathBuf> {
    choose(h, save, archive, vault, false)
}
fn choose_program(h: HWND) -> Option<PathBuf> {
    choose(h, false, false, false, true)
}
fn choose(h: HWND, save: bool, archive: bool, vault: bool, program: bool) -> Option<PathBuf> {
    unsafe {
        use windows_sys::Win32::UI::Controls::Dialogs::*;
        let mut buf = vec![0u16; 32768];
        let title = wide(if save {
            "Новое имя файла"
        } else {
            "Выберите исходный файл"
        });
        let filter = wide(if program {
            "Приложения и ярлыки\0*.lnk;*.exe\0"
        } else if vault {
            "Архив GameVault\0*.gva\0Все файлы\0*.*\0"
        } else if archive {
            "Архив GamePack\0*.gpk\0Все файлы\0*.*\0"
        } else {
            "Все файлы\0*.*\0"
        });
        let ext = wide(if vault { "gva" } else { "gpk" });
        let mut d = OPENFILENAMEW::default();
        d.lStructSize = size_of_val(&d) as u32;
        d.hwndOwner = h;
        d.lpstrFilter = filter.as_ptr();
        d.lpstrFile = buf.as_mut_ptr();
        d.nMaxFile = buf.len() as u32;
        d.lpstrTitle = title.as_ptr();
        if save && archive {
            d.lpstrDefExt = ext.as_ptr()
        }
        d.Flags = OFN_EXPLORER
            | if program { OFN_NODEREFERENCELINKS } else { 0 }
            | OFN_NOCHANGEDIR
            | OFN_PATHMUSTEXIST
            | if save { 0 } else { OFN_FILEMUSTEXIST };
        let ok = if save {
            GetSaveFileNameW(&mut d)
        } else {
            GetOpenFileNameW(&mut d)
        };
        if ok == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(
            &buf[..buf.iter().position(|v| *v == 0)?],
        )))
    }
}
fn archive(
    cmd: &str,
    src: PathBuf,
    dst: Option<PathBuf>,
    profile: Option<PathBuf>,
    stop: &AtomicBool,
    vault: Option<crate::ranges::Packing>,
) -> Result<Done> {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    let mut c = if vault.is_some() {
        crate::vault_command()?
    } else {
        let exe = std::env::current_exe()?.with_file_name("GamePack.exe");
        ensure!(exe.is_file(), "Архиватор отсутствует рядом с лаунчером");
        Command::new(exe)
    };
    c.arg(if vault.is_some() && cmd == "unpack" {
        "unpack-game"
    } else {
        cmd
    })
    .arg(&src);
    if cmd == "pack"
        && let Some(packing) = &vault
    {
        packing.configure(&mut c)?;
    }
    if let Some(ref target) = dst {
        ensure!(
            !target.try_exists()?,
            "Выберите новое имя, существующие файлы не перезаписываются."
        );
        c.arg(target);
    }
    if cmd == "pack" {
        if let Some(json) = profile {
            c.arg(json);
        }
    }
    ensure!(!stop.load(Ordering::Relaxed), "Отменено");
    let out = c
        .creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS)
        .stderr(Stdio::piped())
        .output()?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    if vault.is_some() {
        return Ok(Done::Archive(match dst {
            Some(dest) if cmd == "pack" => format!(
                "Архив проверен  ·  {}  ·  {}",
                engine::bytes(dest.metadata()?.len()),
                dest.display()
            ),
            Some(dest) => format!("Файлы восстановлены  ·  {}", dest.display()),
            None => "Целостность архива подтверждена".into(),
        }));
    }
    Ok(Done::Archive(if let Some(dest) = dst {
        format!(
            "Готово  ·  {} → {}  ·  {}",
            engine::bytes(src.metadata()?.len()),
            engine::bytes(dest.metadata()?.len()),
            dest.display()
        )
    } else {
        "Целостность архива подтверждена".into()
    }))
}
