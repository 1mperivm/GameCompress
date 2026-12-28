use crate::library::{Game, reg};
use serde::{Deserialize, Serialize};
use std::fs;
use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::GetForegroundWindow};
use winreg::{RegKey, enums::*};
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Screen {
    pub id: String,
    pub model: String,
    pub width: u32,
    pub height: u32,
    pub hz: f64,
    pub detail: String,
}
impl Screen {
    pub fn label(&self) -> String {
        if self.hz < 2. {
            return "Режим монитора не определён".into();
        }
        format!(
            "{} · {} × {} · {:.0} Гц",
            self.model, self.width, self.height, self.hz
        )
    }
}
fn nul(s: &[u16]) -> String {
    String::from_utf16_lossy(s.split(|n| *n == 0).next().unwrap_or(&[]))
}
fn model(d: &DISPLAY_DEVICEW) -> Option<String> {
    let id = nul(&d.DeviceID);
    let code = id.split('\\').nth(1)?;
    let key = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(format!(r"SYSTEM\CurrentControlSet\Enum\DISPLAY\{code}"))
        .ok()?;
    for child in key.enum_keys().flatten() {
        if let Ok(e) = key
            .open_subkey(format!(r"{child}\Device Parameters"))
            .and_then(|k| k.get_raw_value("EDID"))
        {
            if let Some(desc) = e
                .bytes
                .get(54..126)
                .and_then(|v| v.chunks_exact(18).find(|b| b.starts_with(&[0, 0, 0, 252])))
            {
                let name = String::from_utf8_lossy(&desc[5..])
                    .trim_matches([' ', '\n', '\0', '\r'])
                    .to_owned();
                if !name.is_empty() {
                    return Some(name);
                }
            }
        }
    }
    Some(code.into())
}
fn query(device: &[u16]) -> Screen {
    unsafe {
        let mut mode = DEVMODEW::default();
        mode.dmSize = size_of_val(&mode) as u16;
        if EnumDisplaySettingsW(device.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) == 0 {
            return Screen::default();
        }
        let mut desc = DISPLAY_DEVICEW::default();
        desc.cb = size_of_val(&desc) as u32;
        EnumDisplayDevicesW(device.as_ptr(), 0, &mut desc, 0);
        Screen {
            id: format!("{}|{}", nul(device), nul(&desc.DeviceID)),
            model: model(&desc).unwrap_or_else(|| nul(device)),
            width: mode.dmPelsWidth,
            height: mode.dmPelsHeight,
            hz: mode.dmDisplayFrequency as f64,
            detail: String::new(),
        }
    }
}
pub fn all() -> Vec<Screen> {
    unsafe {
        let mut r = vec![];
        for i in 0..32 {
            let mut a = DISPLAY_DEVICEW::default();
            a.cb = size_of_val(&a) as u32;
            if EnumDisplayDevicesW(std::ptr::null(), i, &mut a, 0) == 0 {
                break;
            }
            if a.StateFlags & 1 != 0 {
                r.push(query(&a.DeviceName));
            }
        }
        r
    }
}
pub fn current() -> Screen {
    unsafe {
        let m = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of_val(&info) as u32;
        if GetMonitorInfoW(m, &mut info.monitorInfo) == 0 {
            return Screen::default();
        }
        query(&info.szDevice)
    }
}
pub fn cs2(g: &Game) -> Option<Screen> {
    if g.steam != Some(730) {
        return None;
    }
    let steam = reg(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath")?;
    let dir = std::path::Path::new(&steam).join("userdata");
    let f = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path().join(r"730\local\cfg\cs2_video.txt"))
        .filter(|p| p.is_file())
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())?;
    let t = fs::read_to_string(f).ok()?;
    let value = |k: &str| {
        t.lines().find_map(|l| {
            let v = l.split('"').collect::<Vec<_>>();
            if *v.get(1)? == k {
                v.get(3)?.parse::<u32>().ok()
            } else {
                None
            }
        })
    };
    let den = value("setting.refreshrate_denominator")?;
    if den == 0 {
        return None;
    }
    Some(Screen {
        id: String::new(),
        model: "CS2".into(),
        width: value("setting.defaultres")?,
        height: value("setting.defaultresheight")?,
        hz: value("setting.refreshrate_numerator")? as f64 / den as f64,
        detail: format!(
            "{} · VSync {}",
            if value("setting.fullscreen") == Some(1) {
                "полный экран"
            } else {
                "окно"
            },
            match value("setting.mat_vsync") {
                Some(0) => "выкл.",
                Some(1) => "вкл.",
                _ => "—",
            }
        ),
    })
}
pub fn budget(g: &Game) -> (f64, f64) {
    let t = g.before.as_ref();
    let hz = g
        .screen_id
        .as_ref()
        .and_then(|id| all().into_iter().find(|s| &s.id == id))
        .map(|s| s.hz)
        .or_else(|| t.map(|a| a.screen.hz))
        .filter(|v| *v > 1.)
        .or_else(|| cs2(g).map(|s| s.hz).filter(|v| *v > 1.))
        .or_else(|| all().first().map(|s| s.hz))
        .unwrap_or(0.);
    let fps = t.map(|a| a.avg).filter(|v| *v > 1.).unwrap_or(hz);
    let base = if hz > 1. && fps > 1. {
        hz.min(fps)
    } else {
        hz.max(fps)
    };
    let budget = if base > 1. { 1000. / base } else { 0. };
    let tail = t.map_or(1., |a| (a.p99 / (1000. / a.avg)).clamp(1., 2.));
    (budget, tail)
}
