use std::path::Path;
use windows_sys::Win32::Storage::FileSystem::*;
pub fn excluded(p: &Path) -> bool {
    let ext = p
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if matches!(
        ext.as_str(),
        "exe"
            | "dll"
            | "sys"
            | "pdb"
            | "msi"
            | "log"
            | "dmp"
            | "sav"
            | "save"
            | "cfg"
            | "ini"
            | "sqlite"
            | "db"
            | "tmp"
            | "vhd"
            | "vhdx"
            | "vmem"
            | "lock"
            | "manifest"
            | "bat"
            | "cmd"
            | "ps1"
            | "json"
            | "xml"
            | "acf"
    ) {
        return true;
    }
    p.components().any(|c| {
        let s = c.as_os_str().to_string_lossy().to_lowercase();
        [
            "anticheat",
            "anti-cheat",
            "battleye",
            "easyanticheat",
            "savegame",
            "shadercache",
            "crashdump",
            "redist",
        ]
        .iter()
        .any(|q| s.contains(q))
            || matches!(
                s.as_str(),
                "saves"
                    | "save"
                    | "saved"
                    | "config"
                    | "logs"
                    | "cache"
                    | "userdata"
                    | "profiles"
                    | "temp"
                    | "patch"
                    | "mods"
                    | "screenshots"
                    | "workshop"
                    | "backup"
                    | "anti_cheat"
            )
    })
}
pub fn safe_attrs(a: u32) -> bool {
    a & (FILE_ATTRIBUTE_REPARSE_POINT
        | FILE_ATTRIBUTE_SPARSE_FILE
        | FILE_ATTRIBUTE_SYSTEM
        | FILE_ATTRIBUTE_ENCRYPTED
        | FILE_ATTRIBUTE_COMPRESSED
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_READONLY
        | FILE_ATTRIBUTE_HIDDEN)
        == 0
}
