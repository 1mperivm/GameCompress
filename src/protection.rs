//! Local compatibility policy. No service interaction or game instrumentation.
use crate::library::Game;
use std::path::Path;
pub fn marker(name: &str) -> Option<&'static str> {
    let s = name.to_ascii_lowercase();
    if s.contains("battleye")
        || matches!(
            s.as_str(),
            "beservice.exe" | "beservice_x64.exe" | "beclient_x64.dll"
        )
        || s.ends_with("_be.exe")
    {
        Some("BattlEye")
    } else if s.contains("easyanticheat")
        || s == "start_protected_game.exe"
        || s.ends_with("_eac.exe")
    {
        Some("Easy Anti-Cheat")
    } else if matches!(s.as_str(), "cs2.exe" | "csgo.exe" | "vac.dll") {
        Some("VAC")
    } else if matches!(
        s.as_str(),
        "gta5.exe" | "gta5_enhanced.exe" | "playgtav.exe"
    ) {
        Some("BattlEye")
    } else if s.contains("vanguard") || s.starts_with("valorant") {
        Some("Vanguard")
    } else if [
        "anti-cheat",
        "anticheat",
        "anti_cheat",
        "faceitclient",
        "ricochet",
        "xigncode",
        "nprotect",
        "gameguard",
    ]
    .iter()
    .any(|t| s.contains(t))
    {
        Some("Античит")
    } else {
        None
    }
}
pub fn detected(g: &Game) -> Option<&'static str> {
    let name = format!("{} {}", g.name, g.root.display()).to_lowercase();
    if g.steam == Some(730)
        || name.contains("counter-strike 2")
        || name.contains("counter-strike global offensive")
    {
        return Some("VAC");
    }
    if matches!(g.steam, Some(271590 | 3240220))
        || name.contains("grand theft auto v")
        || name.contains("gta v")
        || name.contains("gta 5")
    {
        return Some("BattlEye");
    }
    if name.contains("valorant") || name.contains("league of legends") {
        return Some("Vanguard");
    }
    if name.contains("fortnite")
        || name.contains("apex legends")
        || name.contains("rainbow six siege")
        || name.contains("call of duty")
        || name.contains("destiny 2")
        || name.contains("pubg")
    {
        return Some("Античит");
    }
    for p in std::iter::once(g.root.as_path()) {
        if let Some(tag) = marker(&p.file_name().unwrap_or_default().to_string_lossy()) {
            return Some(tag);
        }
        for path in [
            "BattlEye",
            "EasyAntiCheat",
            "EasyAntiCheat_EOS",
            "start_protected_game.exe",
            "GTA5.exe",
            "GTA5_Enhanced.exe",
            r"game\bin\win64\cs2.exe",
            "EAAntiCheat.GameServiceLauncher.exe",
        ] {
            if p.join(path).is_file() || p.join(path).is_dir() {
                return marker(path).or(Some("Античит"));
            }
        }
    }
    None
}
pub fn scan(root: &Path) -> Option<&'static str> {
    use std::os::windows::fs::MetadataExt;
    for entry in walkdir::WalkDir::new(root)
        .max_depth(5)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            !e.file_type().is_dir()
                || e.path()
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_attributes() & 0x400 == 0)
        })
        .take(2500)
        .flatten()
    {
        if let Some(reason) = marker(&entry.file_name().to_string_lossy()) {
            return Some(reason);
        }
    }
    None
}
impl Game {
    pub fn refresh_guard(&mut self) {
        if let Some(tag) = detected(self).or_else(|| {
            if self.guard.is_none() {
                scan(&self.root)
            } else {
                None
            }
        }) {
            self.guard = Some(tag.to_owned());
        }
        if self.protection().is_some() {
            self.watch = false
        }
    }
    pub fn protection(&self) -> Option<&str> {
        if self.fault.is_some() {
            Some("Сбой")
        } else {
            self.cautious.then_some("Вручную")
        }
    }
}
pub fn guarded(g: &Game) -> bool {
    g.protection().is_some()
}
pub const NOTICE: &str =
    "В этом профиле наблюдение и новое сжатие приостановлены. Проверьте причину в карточке игры.";
// Check executable names in the Windows process snapshot, without opening the
// checker, reading its memory or controlling its service.
pub fn is_checker(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "beservice.exe"
            | "beservice_x64.exe"
            | "beservice64.exe"
            | "easyanticheat.exe"
            | "easyanticheat_eos.exe"
            | "vgc.exe"
            | "faceitclient.exe"
            | "eaanticheat.gameservice.exe"
            | "eaanticheat.gameservicelauncher.exe"
            | "start_protected_game.exe"
            | "verifygamefiles.exe"
            | "sfc.exe"
    ) || n.starts_with("easyanticheat_")
}
pub fn checker() -> bool {
    use windows_sys::Win32::{Foundation::*, System::Diagnostics::ToolHelp::*};
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return true;
        }
        let mut row = PROCESSENTRY32W::default();
        row.dwSize = size_of_val(&row) as u32;
        let mut ok = Process32FirstW(snap, &mut row);
        let mut stop = ok == 0;
        while ok != 0 {
            let end = row
                .szExeFile
                .iter()
                .position(|&x| x == 0)
                .unwrap_or(row.szExeFile.len());
            if is_checker(&String::from_utf16_lossy(&row.szExeFile[..end])) {
                stop = true;
                break;
            }
            ok = Process32NextW(snap, &mut row);
        }
        CloseHandle(snap);
        stop
    }
}
// Keep a limited-query handle only for games selected for observation. Never
// interpret a normal exit, a generic return code or missing ETW as a cheat ban.
pub struct Session {
    pub pid: u32,
    pub root: std::path::PathBuf,
    handle: windows_sys::Win32::Foundation::HANDLE,
}
impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}
impl Session {
    pub fn start(g: &Game, pid: u32) -> Option<Self> {
        use windows_sys::Win32::System::Threading::*;
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        Some(Self {
            pid,
            root: g.root.clone(),
            handle,
        })
    }
    pub fn ended(&self) -> Option<u32> {
        let mut code = 0;
        if unsafe {
            windows_sys::Win32::System::Threading::GetExitCodeProcess(self.handle, &mut code)
        } == 0
        {
            return Some(0);
        }
        (code != 259).then_some(code)
    }
}
pub fn crash(code: u32) -> bool {
    matches!(
        code,
        0xc0000005
            | 0xc000001d
            | 0xc0000094
            | 0xc00000fd
            | 0xc0000374
            | 0xc0000409
            | 0xc0000602
            | 0xe06d7363
            | 0xe0434352
    )
}
