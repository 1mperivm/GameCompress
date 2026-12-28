//! Standalone, read-only capture. Only the trace writer requests elevation.
//! The normal user process owns the session, UI and shortcut launch.
use super::*;
use crate::wide;
use serde_json::json;
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::{DEFAULT_GUI_FONT, GetStockObject},
    System::{Com::CoInitializeEx, LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
    UI::WindowsAndMessaging::*,
};

pub(super) fn cache_asset(p: &Path) -> bool {
    let ext = p
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "yft"
            | "ybn"
            | "ymap"
            | "ytyp"
            | "ycd"
            | "ypt"
            | "yld"
            | "yftx"
            | "awc"
            | "yvr"
            | "ydd"
            | "ymt"
            | "yfd"
            | "ycdx"
            | "ynd"
            | "ynv"
            | "yddx"
            | "ytdx"
    ) || (ext == "dat"
        && p.components()
            .any(|c| c.as_os_str().eq_ignore_ascii_case("dlccache")))
}
pub(super) fn heartbeat_recent(dir: &Path) -> bool {
    dir.join("session.json")
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|d| d.as_secs() < 40)
}
fn is_game(n: &str) -> bool {
    n.eq_ignore_ascii_case("GTA5.exe") || n.eq_ignore_ascii_case("GTA5_Enhanced.exe")
}
#[derive(Default)]
struct Timer {
    first: Option<u64>,
    gone: Option<u64>,
}
impl Timer {
    fn tick(&mut self, sec: u64, playing: bool) -> Option<&'static str> {
        if playing {
            self.first.get_or_insert(sec);
            self.gone = None;
        } else if self.first.is_some() && sec.saturating_sub(*self.gone.get_or_insert(sec)) >= 15 {
            return Some("game_exit");
        }
        if sec >= 5400 {
            Some("time_limit")
        } else if sec >= 1800 && self.first.is_none() {
            Some("no_game")
        } else {
            None
        }
    }
}
struct Window(HWND, HWND);
impl Window {
    unsafe fn open() -> Result<Self> {
        let class = wide("GameCompress.Recorder");
        let inst = GetModuleHandleW(null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: inst,
            hIcon: LoadIconW(inst, 1usize as _),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: 16usize as _,
            lpszClassName: class.as_ptr(),
            ..Default::default()
        };
        ensure!(RegisterClassW(&wc) != 0, "Не удалось создать окно");
        let w = CreateWindowExW(
            0,
            class.as_ptr(),
            wide("GameCompress   •   Запись обращений к файлам").as_ptr(),
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            530,
            190,
            null_mut(),
            null_mut(),
            inst,
            null(),
        );
        ensure!(!w.is_null(), "Не удалось открыть окно записи");
        let text = CreateWindowExW(
            0,
            wide("STATIC").as_ptr(),
            wide("Подготовка записи…").as_ptr(),
            WS_CHILD | WS_VISIBLE | 0x80,
            22,
            18,
            478,
            116,
            w,
            null_mut(),
            inst,
            null(),
        );
        ensure!(!text.is_null(), "Не удалось показать состояние записи");
        SendMessageW(
            text,
            WM_SETFONT,
            GetStockObject(DEFAULT_GUI_FONT) as usize,
            1,
        );
        #[cfg(not(test))]
        ShowWindow(w, SW_SHOWNORMAL);
        Ok(Self(w, text))
    }
    fn show(&self, s: &str) {
        unsafe {
            SetWindowTextW(self.1, wide(s).as_ptr());
        }
    }
    fn pump(&self, ms: u64) -> bool {
        unsafe {
            let until = Instant::now() + Duration::from_millis(ms);
            loop {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                    if msg.message == WM_CLOSE || msg.message == WM_QUIT {
                        return false;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if IsWindow(self.0) == 0 {
                    return false;
                }
                let now = Instant::now();
                if now >= until {
                    return true;
                }
                MsgWaitForMultipleObjects(
                    0,
                    null(),
                    0,
                    (until - now).as_millis() as u32 + 1,
                    QS_ALLINPUT,
                );
            }
        }
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

// Keep only lifecycle markers from newly appended client log lines.
// No server IP, chat, user data or text of individual log lines is retained.
#[derive(Default)]
pub(crate) struct Client {
    pub(crate) folder: PathBuf,
    offsets: BTreeMap<PathBuf, u64>,
    pub(crate) stages: Vec<(u64, String)>,
}
fn stage(s: &str) -> Option<&'static str> {
    if s.contains("[hooks] Game Started in ") {
        Some("loaded")
    } else if s.contains("[net] Connecting to:") {
        Some("connecting")
    } else if s.contains("[net] Connection failed: Server not responding") {
        Some("server_not_responding")
    } else if s.contains("[net] Connection failed:") {
        Some("connection_failed")
    } else if s.contains("[net] Connected")
        || s.split_once(']').is_some_and(|(stamp, rest)| {
            let rest = rest.trim_start();
            stamp.starts_with('[')
                && (rest.starts_with("Connected with id:")
                    || rest.starts_with("Connected with id "))
        })
    {
        Some("connected")
    } else if s.contains("] Shutting down") {
        Some("shutdown")
    } else {
        None
    }
}
impl Client {
    pub(crate) fn read(&mut self, ms: u64, initial: bool) {
        let Ok(list) = fs::read_dir(&self.folder) else {
            return;
        };
        for item in list.flatten() {
            let name = item.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with("client_") || !name.ends_with(".log") {
                continue;
            }
            let p = item.path();
            if crate::storage::plain(&p).is_err() {
                continue;
            }
            // Directory listings may lag writes while the game keeps its
            // logger open on NTFS. Query the actual file handle.
            let Ok(mut f) = File::open(&p) else { continue };
            let Ok(m) = f.metadata() else { continue };
            if !m.is_file() {
                continue;
            }
            let n = m.len();
            if initial {
                self.offsets.insert(p, n);
                continue;
            }
            let at = self.offsets.entry(p.clone()).or_default();
            if n == *at {
                continue;
            }
            if n < *at {
                *at = 0;
            }
            if f.seek(SeekFrom::Start(*at)).is_err() {
                continue;
            }
            let mut buf = vec![];
            if f.take((n - *at).min(512 * 1024))
                .read_to_end(&mut buf)
                .is_err()
            {
                continue;
            }
            if let Some(i) = buf.iter().rposition(|b| *b == b'\n') {
                *at += i as u64 + 1;
                for line in String::from_utf8_lossy(&buf[..=i]).lines() {
                    if let Some(event) = stage(line) {
                        self.stages.push((ms, event.to_owned()));
                    }
                }
            } else if buf.len() == 512 * 1024 {
                *at += buf.len() as u64;
            }
        }
    }
}
pub(super) fn done(dir: &Path) -> bool {
    let Ok(mut f) = File::open(dir.join("io.jsonl")) else {
        return false;
    };
    let Ok(m) = f.metadata() else { return false };
    if f.seek(SeekFrom::Start(m.len().saturating_sub(96))).is_err() {
        return false;
    }
    let mut bytes = vec![];
    f.read_to_end(&mut bytes).is_ok() && bytes.ends_with(b"{\"status\":\"done\"}\n")
}
fn flush_paths(o: &mut Observation, l: &mut Link) {
    while let Some(h) = o.helper.as_mut() {
        let old = h.offset;
        let found = h.read();
        if old == h.offset {
            break;
        }
        o.accept_paths(l, found);
    }
}
fn report(
    dir: &Path,
    o: &Observation,
    l: &Link,
    client: &Client,
    clock: &Timer,
    sec: u64,
    reason: &str,
) -> Result<()> {
    library::save(
        &dir.join("session.json"),
        &json!({
            "version":env!("CARGO_PKG_VERSION"),"status":reason,"elapsed_s":sec,
            "first_game_s":clock.first,"exit_s":clock.gone,"client_events_ms":client.stages,
            "launcher_seen":o.launched,"known_processes":o.processes,"paths":l.opened,
            "download":l.download,"signals":o.signals,"roots":o.roots,"trace_finished":done(dir)
        }),
    )
}
pub(super) fn record(path: PathBuf) -> Result<()> {
    unsafe {
        CoInitializeEx(null(), 2);
    }
    let mutex = unsafe {
        CreateMutexW(
            null(),
            0,
            wide("Local\\GameCompress.MajesticRecorder.01").as_ptr(),
        )
    };
    ensure!(
        !mutex.is_null() && unsafe { GetLastError() } != ERROR_ALREADY_EXISTS,
        "Запись уже запущена. Откройте её окно на панели задач."
    );
    let mut g = chain::add(path)?;
    ensure!(
        !resources::active(&g),
        "Сначала верните архивированные ресурсы в GameCompress."
    );
    let l = g.link.as_mut().unwrap();
    ensure!(
        l.target
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("Majestic Launcher.exe")),
        "Ярлык должен указывать на Majestic Launcher.exe"
    );
    let w = unsafe { Window::open()? };
    w.show("Подтвердите запрос Windows для наблюдателя GameCompress.\r\n\r\nЛаунчер и игра запускаются с обычными правами.");
    if !w.pump(30) {
        return Ok(());
    }
    let helper = Helper::start(w.0, true)?;
    let dir = helper.dir.clone();
    let mut client = Client {
        folder: resources::launcher_data(&l.target)
            .context("Каталог лаунчера")?
            .join(r"Multiplayer\logs"),
        ..Default::default()
    };
    client.read(0, true);
    let start = Instant::now();
    let running = names().iter().any(|(pid, _, n)| {
        n.eq_ignore_ascii_case("Majestic Launcher.exe")
            && library::image(*pid).is_some_and(|p| {
                p.to_string_lossy()
                    .eq_ignore_ascii_case(&l.target.to_string_lossy())
            })
    });
    let mut o = if running {
        Observation::new(l)
    } else {
        chain::Session::start(w.0, l)?.observed
    };
    o.helper = Some(helper);
    let mut timer = Timer::default();
    let mut next = 0;
    let mut saves = 0;
    let mut download = 0;
    let reason = loop {
        let sec = start.elapsed().as_secs();
        if sec >= next {
            next = sec + 1;
            let game = names().iter().any(|(_, _, n)| is_game(n));
            o.update(l, &HashSet::new());
            if sec % 2 == 0 {
                client.read(start.elapsed().as_millis() as u64, false);
            }
            if sec >= saves || download != l.download.done {
                saves = sec + 5;
                download = l.download.done;
                report(&dir, &o, l, &client, &timer, sec, "recording")?;
            }
            if let Some(end) = timer.tick(sec, game) {
                break end;
            }
            if done(&dir) {
                break "observer_stopped";
            }
            let message = if let Some(gone) = timer.gone {
                format!(
                    "Игра закрыта. Сохраним запись через {} с.",
                    15 - (sec - gone)
                )
            } else if game {
                "GTA V запущена. Можно играть.".into()
            } else if o.launched {
                "Выберите сервер в лаунчере и нажмите «Играть».".into()
            } else {
                "Ожидание лаунчера. Если он не открылся, запустите его вручную.".into()
            };
            w.show(&format!("Идёт запись   •   {:02}:{:02}   •   Уникальных путей ресурсов  {}\r\n\r\n{}\r\n\r\nОкно можно свернуть. После выхода из GTA запись сохранится сама.\r\nКрестик завершает запись досрочно. Сжатие отключено.",sec/60,sec%60,l.opened,message));
        }
        if !w.pump(500) {
            break "manual_stop";
        }
    };
    w.show("Завершаем запись и сверяем размеры папок…");
    let _ = File::create_new(dir.join("stop"));
    for _ in 0..50 {
        if done(&dir) {
            break;
        }
        w.pump(100);
    }
    flush_paths(&mut o, l);
    client.read(start.elapsed().as_millis() as u64, false);
    report(
        &dir,
        &o,
        l,
        &client,
        &timer,
        start.elapsed().as_secs(),
        reason,
    )?;
    library::save(&dir.join("inventory.json"), &inventory(&o))?;
    let result = if !done(&dir) || reason == "observer_stopped" {
        "Запись прервалась. Частичные данные сохранены."
    } else if timer.first.is_none() {
        "Запись сохранена. Запуск GTA не обнаружен."
    } else if l.opened == 0 {
        "Запись сохранена. События файлов не получены."
    } else {
        "Запись сохранена."
    };
    unsafe {
        ShowWindow(w.0, SW_RESTORE);
    }
    crate::app::info(
        w.0,
        &format!(
            "{result}\n\nУникальных путей ресурсов  {}\n\n{}\n\nМожно вернуться в чат. Пересылать файлы не нужно.",
            l.opened,
            dir.display()
        ),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn game_connection_is_distinct_from_voice() {
        assert_eq!(
            stage("[10:00:02.000] Connected with id: 1"),
            Some("connected")
        );
        assert_eq!(
            stage("[10:00:03.000] Connected with id 1"),
            Some("connected")
        );
        assert_eq!(
            stage("[10:00:04.000][voice] Connected to external server"),
            None
        );
        assert_eq!(stage("[10:00:04.000][chat] Connected with id 1"), None);
        assert_eq!(stage("[10:00:03.000][net] Connected"), Some("connected"));
    }
    #[test]
    fn status_window() -> Result<()> {
        let w = unsafe { Window::open()? };
        w.show("Идёт запись");
        assert!(w.pump(25));
        assert!(unsafe { GetWindowTextLengthW(w.1) } > 0);
        Ok(())
    }
    #[test]
    fn survives_loading_and_reconnect() {
        let mut t = Timer::default();
        for sec in 0..1500 {
            assert_eq!(t.tick(sec, (340..380).contains(&sec) || sec >= 386), None);
        }
        assert_eq!(t.first, Some(340));
        assert_eq!(t.tick(1500, false), None);
        assert_eq!(t.tick(1514, false), None);
        assert_eq!(t.tick(1515, false), Some("game_exit"));
        assert_eq!(Timer::default().tick(1800, false), Some("no_game"));
        assert_eq!(Timer::default().tick(5400, true), Some("time_limit"));
    }
    #[test]
    fn partial_log_lines_and_fresh_session() -> Result<()> {
        let d = tempfile::tempdir()?;
        let p = d.path().join("client_1.log");
        fs::write(&p, b"[net] Connection failed: old\n")?;
        let mut c = Client {
            folder: d.path().into(),
            ..Default::default()
        };
        c.read(0, true);
        let mut writer = File::options().append(true).open(p)?;
        write!(
            writer,
            "[hooks] Game Started in 10 ms\n[net] Connecting to: ignored\n[net] Connection failed: Server not"
        )?;
        c.read(100, false);
        assert_eq!(c.stages.len(), 2);
        writeln!(writer, " responding\n[10:30:41] Shutting down")?;
        c.read(200, false);
        c.read(300, false);
        assert_eq!(
            c.stages.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(),
            ["loaded", "connecting", "server_not_responding", "shutdown"]
        );
        Ok(())
    }
    #[test]
    fn incremental_io_and_watchdog() -> Result<()> {
        let d = tempfile::tempdir()?;
        let p = d.path().join("io.jsonl");
        fs::write(&p, "{\"status\":\"ready\"}\n{\"path\":\"file")?;
        let mut h = Helper {
            dir: d.path().into(),
            offset: 0,
            play: true,
        };
        assert!(h.read().is_empty());
        assert!(!done(d.path()));
        let mut w = File::options().append(true).open(p)?;
        writeln!(w, ".resource\"}}\n{{\"status\":\"done\"}}")?;
        assert_eq!(h.read(), [PathBuf::from("file.resource")]);
        assert!(h.read().is_empty());
        assert!(done(d.path()));
        report(
            d.path(),
            &Observation::default(),
            &Link::default(),
            &Client::default(),
            &Timer::default(),
            2,
            "recording",
        )?;
        assert!(heartbeat_recent(d.path()));
        drop(h);
        assert!(d.path().join("stop").is_file());
        Ok(())
    }
    #[test]
    #[ignore = "explicit local replay without launch or elevation"]
    fn replay() -> Result<()> {
        let input = PathBuf::from(std::env::var_os("GC_SCAN_REPLAY").context("input")?);
        let mut l = chain::add(std::env::var_os("GC_PREVIEW_LINK").context("link")?.into())?
            .link
            .unwrap();
        let d = tempfile::tempdir()?;
        fs::copy(input.join("io.jsonl"), d.path().join("io.jsonl"))?;
        let mut o = Observation::new(&l);
        o.helper = Some(Helper {
            dir: d.path().into(),
            offset: 0,
            play: true,
        });
        let data: serde_json::Value =
            serde_json::from_slice(&fs::read(input.join("inventory.json"))?)?;
        for (root, source) in data["roots"].as_object().unwrap() {
            o.add(&mut l, PathBuf::from(root), source.as_str().unwrap());
        }
        if input.join("update.log").exists() {
            for line in fs::read_to_string(input.join("update.log"))?.lines() {
                o.download.line(line);
            }
        }
        assert!(done(d.path()));
        flush_paths(&mut o, &mut l);
        assert!(l.opened > 0);
        let inv = inventory(&o);
        println!(
            "Unique paths {}, roots {}, files {}, bytes {}, skipped {}, errors {}",
            l.opened,
            inv.roots.len(),
            inv.files,
            inv.bytes,
            inv.skipped,
            inv.unreadable
        );
        library::save(&d.path().join("scan.json"), &inv)?;
        Ok(())
    }
}
