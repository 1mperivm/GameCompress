#![cfg_attr(not(test), windows_subsystem = "windows")]
#![allow(unsafe_op_in_unsafe_fn)]
mod app;
mod assets;
mod chain;
mod discovery;
mod display;
mod drivers;
mod engine;
mod fps;
mod fps_helper;
mod hud;
fn hud_pref() -> (bool, u8) {
    std::fs::read(library::home().join("hud.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<(bool, u8)>(&b).ok())
        .filter(|&(_, corner)| (1..=4).contains(&corner))
        .unwrap_or((false, 1))
}
fn hud_corner() -> u8 {
    let (active, corner) = hud_pref();
    if active { corner } else { 0 }
}
mod icons;
mod library;
mod monitor;
mod native_fps;
mod paint;
mod play;
mod protection;
mod ranges;
mod resources;
mod storage;
mod tuning;
mod ui;
mod win;
use app::{Action, App, READY, info, repaint};
use std::{
    cell::RefCell,
    os::windows::ffi::OsStrExt,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Dwm::DwmSetWindowAttribute, Gdi::ValidateRect},
    System::{Com::*, LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};
fn wide(p: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    p.as_ref().encode_wide().chain([0]).collect()
}
thread_local! {static STATE:RefCell<Option<App>>=const{RefCell::new(None)};}
const TRAY: u32 = WM_APP + 21;
const SHOW: u32 = WM_APP + 23;
const QUIT: u32 = WM_APP + 24;
unsafe fn tray(h: HWND, icon: HICON, op: u32) -> bool {
    let mut nd = NOTIFYICONDATAW::default();
    nd.cbSize = size_of_val(&nd) as u32;
    nd.hWnd = h;
    nd.uID = 1;
    nd.hIcon = icon;
    nd.uFlags = NIF_ICON | NIF_TIP | NIF_MESSAGE;
    nd.uCallbackMessage = TRAY;
    let tip = wide("GameCompress  ·  Нажмите, чтобы открыть");
    nd.szTip[..tip.len()].copy_from_slice(&tip);
    Shell_NotifyIconW(op, &nd) != 0
}
unsafe fn show(h: HWND) {
    ShowWindow(h, SW_RESTORE);
    SetForegroundWindow(h);
    repaint(h);
}
unsafe extern "system" fn proc(h: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    if msg == WM_DESTROY {
        PostQuitMessage(0);
        return 0;
    }
    if msg == QUIT {
        DestroyWindow(h);
        return 0;
    }
    if msg == SHOW {
        show(h);
        return 0;
    }
    if msg == WM_ERASEBKGND {
        return 1;
    }
    if msg == WM_APP + 25 || msg == WM_SYSCOMMAND && wp & 0xfff0 == SC_MINIMIZE as usize {
        ShowWindow(h, SW_MINIMIZE);
        return 0;
    }
    // A minimized window still has WS_VISIBLE. Skip its full-size GDI
    // backbuffer and Steam artwork without suspending game detection.
    if msg == WM_PAINT && (IsIconic(h) != 0 || IsWindowVisible(h) == 0) {
        ValidateRect(h, null());
        return 0;
    }
    if msg == WM_CLOSE || (msg == WM_SIZE && wp == SIZE_MINIMIZED as usize) {
        STATE.with(|v| {
            if let Ok(a) = v.try_borrow()
                && let Some(s) = a.as_ref()
            {
                s.art.clear();
            }
        });
        if msg == WM_CLOSE {
            ShowWindow(h, SW_HIDE);
            return 0;
        }
    }
    if msg == WM_SIZE && wp == SIZE_RESTORED as usize {
        repaint(h);
    }
    if msg == WM_NCLBUTTONDOWN {
        return DefWindowProcW(h, msg, wp, lp);
    }
    STATE.with(|cell| {
        let Ok(mut state) = cell.try_borrow_mut() else {
            return DefWindowProcW(h, msg, wp, lp);
        };
        let Some(s) = state.as_mut() else {
            return DefWindowProcW(h, msg, wp, lp);
        };
        let mut action = None;
        match msg {
            WM_NCHITTEST => {
                let mut p = POINT {
                    x: lp as i16 as i32,
                    y: (lp >> 16) as i16 as i32,
                };
                windows_sys::Win32::Graphics::Gdi::ScreenToClient(h, &mut p);
                let (x, y) = ((p.x as f32 / s.scale) as i32, (p.y as f32 / s.scale) as i32);
                if y < 68
                    && !s
                        .hits
                        .iter()
                        .any(|a| x >= a.0.left && x < a.0.right && y >= a.0.top && y < a.0.bottom)
                {
                    return HTCAPTION as isize;
                }
                return HTCLIENT as isize;
            }
            WM_NCLBUTTONDBLCLK => return 0,
            0x02a3 => {
                s.pointer = (-1, -1);
                repaint(h)
            }
            WM_PAINT => ui::paint(h, s),
            WM_DISPLAYCHANGE => {
                s.screens = display::all();
                s.screen_page = 0;
                repaint(h);
            }
            WM_MOUSEMOVE | WM_LBUTTONUP => {
                if s.pointer == (-1, -1) {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: h,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut t);
                }
                let x = lp as i16 as f32 / s.scale;
                let y = (lp >> 16) as i16 as f32 / s.scale;
                let find = |pos: (i32, i32)| {
                    s.hits.iter().position(|v| {
                        pos.0 >= v.0.left
                            && pos.0 < v.0.right
                            && pos.1 >= v.0.top
                            && pos.1 < v.0.bottom
                    })
                };
                let old = find(s.pointer);
                s.pointer = (x as i32, y as i32);
                let id = find(s.pointer);
                if old != id || s.focus.is_some() {
                    s.focus = None;
                    repaint(h)
                }
                if id.is_some() {
                    SetCursor(LoadCursorW(null_mut(), IDC_HAND));
                }
                if msg == WM_LBUTTONUP {
                    action = id.map(|i| s.hits[i].1)
                }
            }
            WM_KEYDOWN => {
                let len = s.hits.len();
                if wp == VK_TAB as usize && len != 0 {
                    let reverse = GetKeyState(VK_SHIFT as i32) < 0;
                    s.focus = Some(match s.focus {
                        Some(i) => (i + if reverse { len - 1 } else { 1 }) % len,
                        None => 0,
                    });
                    repaint(h)
                }
                if (wp == VK_RETURN as usize || wp == VK_SPACE as usize) && s.focus.is_some() {
                    action = s.hits.get(s.focus.unwrap()).map(|v| v.1)
                }
                if wp == 0x51 && GetKeyState(VK_CONTROL as i32) < 0 {
                    action = Some(Action::Exit);
                }
                if wp == VK_ESCAPE as usize {
                    PostMessageW(h, WM_CLOSE, 0, 0);
                }
                if wp == VK_F5 as usize {
                    action = Some(Action::Refresh)
                }
            }
            WM_MOUSEWHEEL => {
                action = Some(if ((wp >> 16) as i16) > 0 {
                    Action::Prev
                } else {
                    Action::Next
                })
            }
            WM_TIMER => s.tick(h),
            READY => s.done(h),
            TRAY => match lp as u32 {
                WM_LBUTTONUP => show(h),
                WM_RBUTTONUP => {
                    let menu = CreatePopupMenu();
                    let mut pos = POINT::default();
                    GetCursorPos(&mut pos);
                    AppendMenuW(menu, MF_STRING, 1, wide("Открыть GameCompress").as_ptr());
                    AppendMenuW(menu, MF_STRING, 2, wide("Выйти").as_ptr());
                    SetForegroundWindow(h);
                    let choice = TrackPopupMenu(
                        menu,
                        TPM_RETURNCMD | TPM_RIGHTBUTTON,
                        pos.x,
                        pos.y,
                        0,
                        h,
                        null(),
                    );
                    DestroyMenu(menu);
                    if choice == 1 {
                        show(h)
                    }
                    if choice == 2 {
                        action = Some(Action::Exit)
                    }
                }
                _ => {}
            },
            _ if msg == s.taskbar && msg != 0 => {
                tray(h, s.icon, NIM_ADD);
            }
            _ => return DefWindowProcW(h, msg, wp, lp),
        }
        if let Some(a) = action {
            if let Err(e) = s.action(h, a) {
                s.error(h, &format!("{e:#}"))
            }
            repaint(h)
        }
        0
    })
}
unsafe fn start() -> anyhow::Result<()> {
    SetProcessDPIAware();
    let _ = CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
    let class = wide("GameCompress.Desktop.01");
    let mutex = CreateMutexW(null(), 0, wide("Local\\GameCompress.Desktop.01").as_ptr());
    if !mutex.is_null() && GetLastError() == ERROR_ALREADY_EXISTS {
        let h = FindWindowW(class.as_ptr(), null());
        if !h.is_null() {
            PostMessageW(h, SHOW, 0, 0);
        }
        return Ok(());
    }
    let _runtime = paint::Runtime::start()?;
    let inst = GetModuleHandleW(null());
    let load = |side| {
        let v = LoadImageW(
            inst,
            1usize as *const u16,
            IMAGE_ICON,
            side,
            side,
            LR_SHARED,
        );
        if v.is_null() {
            LoadIconW(null_mut(), IDI_APPLICATION)
        } else {
            v
        }
    };
    let icon = load(32);
    let small = load(GetSystemMetrics(SM_CXSMICON));
    let wc = WNDCLASSW {
        lpfnWndProc: Some(proc),
        hInstance: inst,
        hIcon: icon,
        hCursor: LoadCursorW(null_mut(), IDC_ARROW),
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    RegisterClassW(&wc);
    let style = WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX;
    let mut area = RECT::default();
    SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0);
    let scale = (GetDpiForSystem() as f32 / 96.)
        .min((area.right - area.left - 24) as f32 / ui::W as f32)
        .min((area.bottom - area.top - 24) as f32 / ui::H as f32)
        .max(0.55);
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: (ui::W as f32 * scale).round() as i32,
        bottom: (ui::H as f32 * scale).round() as i32,
    };
    AdjustWindowRect(&mut rect, style, 0);
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    let hwnd = CreateWindowExW(
        0,
        class.as_ptr(),
        wide("GameCompress").as_ptr(),
        style,
        (area.left + area.right - w) / 2,
        (area.top + area.bottom - h) / 2,
        w,
        h,
        null_mut(),
        null_mut(),
        inst,
        null(),
    );
    if hwnd.is_null() {
        return Err(std::io::Error::last_os_error().into());
    }
    let _ = DwmSetWindowAttribute(hwnd, 20, (&1i32 as *const i32).cast(), 4);
    let _ = DwmSetWindowAttribute(hwnd, 33, (&2i32 as *const i32).cast(), 4);
    SendMessageW(hwnd, WM_SETICON, ICON_SMALL as usize, small as isize);
    let mut s = App::new(small, scale)?;
    let hidden = std::env::args_os().any(|a| a == "--tray");
    if !hidden {
        s.action(hwnd, Action::Refresh)?
    }
    s.timer(hwnd);
    STATE.with(|v| v.replace(Some(s)));
    let ok = tray(hwnd, small, NIM_ADD);
    if !hidden || !ok {
        ShowWindow(hwnd, SW_SHOW);
    }
    let mut m = MSG::default();
    while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
        TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    tray(hwnd, small, NIM_DELETE);
    STATE.with(|v| v.take());
    CloseHandle(mutex);
    CoUninitialize();
    Ok(())
}
/// Run the very same binary as an isolated filesystem worker. The UI can
/// stay in the tray without carrying a mounted volume or a decoder cache.
fn vault_command() -> anyhow::Result<std::process::Command> {
    let exe = std::env::current_exe()?;
    #[cfg(test)]
    let exe = exe.with_file_name("GameCompress.exe");
    let mut command = std::process::Command::new(exe);
    command.arg("--vault");
    Ok(command)
}

fn main() {
    #[cfg(feature = "qa-steam")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|s| s == "--benchmark-gva")
    {
        if let Err(e) = play::benchmark() {
            eprintln!("{e:#}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|s| s == "--fps-helper")
    {
        if fps_helper::run(std::env::args_os().skip(2)).is_err() {
            std::process::exit(1);
        }
        return;
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|s| s == "--fps-probe")
    {
        if let Err(e) = fps_helper::probe() {
            eprintln!("{e:#}");
            std::process::exit(1);
        }
        println!("fps_etw_probe=ok");
        return;
    }
    if std::env::args_os().nth(1).is_some_and(|s| s == "--vault") {
        if let Err(e) = gamevault::run(std::env::args_os().skip(2)) {
            eprintln!("{e:#}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(result) = discovery::command() {
        if let Err(e) = result {
            eprintln!("{e:#}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(e) = unsafe { start() } {
        info(null_mut(), &format!("Не удалось открыть приложение. {e:#}"))
    }
}

#[cfg(test)]
mod tests;
