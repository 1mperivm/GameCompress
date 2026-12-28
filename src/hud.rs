//! A click-through, out-of-process FPS panel owned by the measurement thread.
use crate::wide;
use std::{
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState},
        WindowsAndMessaging::*,
    },
};

const WIDTH: i32 = 184;
const HEIGHT: i32 = 56;
const TICK: Duration = Duration::from_millis(500);

fn position(client: RECT, monitor: RECT, corner: u8, dpi: u32) -> Option<[i32; 4]> {
    // A window covering the entire monitor might be exclusive or borderless.
    // Stay hidden even when the shell cannot identify a fullscreen session.
    if client.left <= monitor.left
        && client.top <= monitor.top
        && client.right >= monitor.right
        && client.bottom >= monitor.bottom
    {
        return None;
    }
    let left = client.left.max(monitor.left);
    let top = client.top.max(monitor.top);
    let right = client.right.min(monitor.right);
    let bottom = client.bottom.min(monitor.bottom);
    let scale = |v| (v * dpi.clamp(96, 384) as i32 + 48) / 96;
    let (w, h, gap) = (scale(WIDTH), scale(HEIGHT), scale(12));
    if !(1..=4).contains(&corner) || right - left < w + 2 * gap || bottom - top < h + 2 * gap {
        return None;
    }
    let x = if corner == 1 || corner == 3 {
        left + gap
    } else {
        right - w - gap
    };
    let y = if corner <= 2 {
        top + gap
    } else {
        bottom - h - gap
    };
    Some([x, y, w, h])
}

fn bounds(pid: u32, corner: u8) -> Option<[i32; 4]> {
    unsafe {
        let game = GetForegroundWindow();
        let mut active = 0;
        if game.is_null()
            || GetWindowThreadProcessId(game, &mut active) == 0
            || active != pid
            || IsIconic(game) != 0
            || IsWindowVisible(game) == 0
        {
            return None;
        }
        let mut state = 0;
        if SHQueryUserNotificationState(&mut state) >= 0 && state == QUNS_RUNNING_D3D_FULL_SCREEN {
            return None;
        }
        let mut client = RECT::default();
        let mut origin = POINT::default();
        let mut info = MONITORINFO::default();
        info.cbSize = size_of_val(&info) as u32;
        if GetClientRect(game, &mut client) == 0
            || ClientToScreen(game, &mut origin) == 0
            || GetMonitorInfoW(MonitorFromWindow(game, MONITOR_DEFAULTTONULL), &mut info) == 0
        {
            return None;
        }
        if GetForegroundWindow() != game {
            return None;
        }
        OffsetRect(&mut client, origin.x, origin.y);
        position(client, info.rcMonitor, corner, GetDpiForWindow(game))
    }
}

fn reading(value: f64) -> usize {
    if value.is_finite() && value > 0. {
        value.round().clamp(1., 9999.) as usize
    } else {
        0
    }
}

fn paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut r = RECT::default();
        GetClientRect(hwnd, &mut r);
        let scale = |v| (v * r.right + WIDTH / 2) / WIDTH;
        let mid = r.right / 2;
        let packed = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as usize;
        let brush = GetStockObject(DC_BRUSH);
        SetDCBrushColor(dc, 0x251c17);
        FillRect(dc, &r, brush);
        SetDCBrushColor(dc, 0x48392f);
        FillRect(
            dc,
            &RECT {
                left: mid,
                top: scale(10),
                right: mid + 1,
                bottom: r.bottom - scale(10),
            },
            brush,
        );
        SetBkMode(dc, TRANSPARENT as i32);
        for (size, top, bottom, weight) in [(12, 4, 23, 600), (23, 21, 53, 700)] {
            let font = CreateFontW(
                -scale(size),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                wide("Segoe UI").as_ptr(),
            );
            let old = SelectObject(dc, font);
            for (i, label) in ["FPS", "1% LOW"].into_iter().enumerate() {
                let value = (packed >> (16 * i)) & 0xffff;
                let text = if size == 12 {
                    wide(label)
                } else if value == 0 {
                    wide("—")
                } else {
                    wide(value.to_string())
                };
                let mut area = RECT {
                    left: mid * i as i32,
                    right: mid * (i as i32 + 1),
                    top: scale(top),
                    bottom: scale(bottom),
                };
                let color = if size == 12 {
                    0xbfada2
                } else if i == 0 {
                    0xc3ea55
                } else {
                    0xfcf5f2
                };
                SetTextColor(dc, color);
                DrawTextW(
                    dc,
                    text.as_ptr(),
                    -1,
                    &mut area,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
            }
            SelectObject(dc, old);
            DeleteObject(font);
        }
        EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn window(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
    match msg {
        WM_NCHITTEST => HTTRANSPARENT as i32 as isize,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as isize,
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_CLOSE => 0,
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

fn create() -> HWND {
    unsafe {
        let name = wide("GameCompress.FpsHud");
        let class = WNDCLASSW {
            lpfnWndProc: Some(window),
            hInstance: GetModuleHandleW(null()),
            lpszClassName: name.as_ptr(),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return null_mut();
        }
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TOPMOST,
            name.as_ptr(),
            null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            class.hInstance,
            null(),
        );
        if !hwnd.is_null() && SetLayeredWindowAttributes(hwnd, 0, 234, LWA_ALPHA) == 0 {
            DestroyWindow(hwnd);
            return null_mut();
        }
        hwnd
    }
}

pub struct Hud {
    hwnd: HWND,
    pid: u32,
    corner: u8,
    last: Option<Instant>,
    rect: Option<[i32; 4]>,
}

impl Hud {
    pub fn new(pid: u32, corner: u8) -> Self {
        let hwnd = if pid > 0 && (1..=4).contains(&corner) {
            create()
        } else {
            null_mut()
        };
        Self {
            hwnd,
            pid,
            corner,
            last: None,
            rect: None,
        }
    }

    pub fn update(&mut self, fps: f64, low: f64) {
        let hwnd = self.hwnd;
        if hwnd.is_null() || self.last.is_some_and(|t| t.elapsed() < TICK) {
            return;
        }
        self.last = Some(Instant::now());
        unsafe {
            let mut msg = MSG::default();
            for _ in 0..16 {
                if PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) == 0 {
                    break;
                }
                DispatchMessageW(&msg);
            }
            let Some(rect @ [x, y, w, h]) = bounds(self.pid, self.corner) else {
                if self.rect.take().is_some() {
                    ShowWindow(hwnd, SW_HIDE);
                }
                return;
            };
            // Store numbers only. The window procedure never borrows Rust state.
            let values = (reading(fps) | reading(low) << 16) as isize;
            let previous = SetWindowLongPtrW(hwnd, GWLP_USERDATA, values);
            let moved = self.rect != Some(rect);
            if moved {
                let radius = w / 10;
                let region = CreateRoundRectRgn(0, 0, w + 1, h + 1, radius, radius);
                if !region.is_null() && SetWindowRgn(hwnd, region, 0) == 0 {
                    DeleteObject(region);
                }
                if SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    x,
                    y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                ) == 0
                {
                    ShowWindow(hwnd, SW_HIDE);
                    self.rect = None;
                    return;
                }
                self.rect = Some(rect);
            }
            if moved || previous != values {
                InvalidateRect(hwnd, null(), 0);
                UpdateWindow(hwnd);
            }
        }
    }
}

impl Drop for Hud {
    fn drop(&mut self) {
        if !self.hwnd.is_null() {
            unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_inside_visible_game_on_negative_monitor() {
        let game = RECT {
            left: -1500,
            top: 20,
            right: 300,
            bottom: 950,
        };
        let monitor = RECT {
            left: -1280,
            top: 0,
            right: 0,
            bottom: 800,
        };
        for (corner, x, y) in [
            (1, -1268, 32),
            (2, -196, 32),
            (3, -1268, 732),
            (4, -196, 732),
        ] {
            assert_eq!(
                position(game, monitor, corner, 96),
                Some([x, y, WIDTH, HEIGHT])
            );
        }
        assert_eq!(position(game, monitor, 4, 192), Some([-392, 664, 368, 112]));
    }

    #[test]
    fn disabled_or_too_small_is_hidden() {
        let screen = RECT {
            right: 600,
            bottom: 400,
            ..Default::default()
        };
        let window = RECT { top: 10, ..screen };
        assert!(position(window, screen, 0, 96).is_none());
        assert!(position(window, screen, 5, 96).is_none());
        assert!(position(screen, screen, 1, 96).is_none());
        assert!(
            position(
                RECT {
                    left: -10,
                    ..screen
                },
                screen,
                2,
                96
            )
            .is_none()
        );
        assert!(
            position(
                RECT {
                    right: 30,
                    ..screen
                },
                screen,
                1,
                96
            )
            .is_none()
        );
        assert_eq!(reading(f64::NAN), 0);
        assert_eq!(reading(239.8), 240);
    }
}
