use crate::{engine::Plan, monitor::Stats};
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Diagnostics::ToolHelp::*, Threading::*},
    UI::WindowsAndMessaging::*,
};
use winreg::{HKEY, RegKey, enums::*};
#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Game {
    pub link: Option<crate::chain::Link>,
    pub name: String,
    pub root: PathBuf,
    pub source: String,
    pub steam: Option<u32>,
    pub watch: bool,
    pub fps_presentmon: bool,
    pub fps_auto_off: bool,
    pub fps_attempted: [bool; 2],
    pub cautious: bool,
    pub guard: Option<String>,
    pub fault: Option<String>,
    pub coverage: u64,
    pub passes: u32,
    pub first_seen: u64,
    pub last_pid: u32,
    pub workshop_owner: Option<PathBuf>,
    pub include_used: bool,
    pub dense: bool,
    pub cold_only: bool,
    pub limited: bool,
    pub seconds: u64,
    pub sessions: usize,
    pub before: Option<Stats>,
    pub after: Option<Stats>,
    pub plan: Option<Plan>,
    pub size_before: Option<u64>,
    pub size_after: Option<u64>,
    pub screen_id: Option<String>,
    pub observed: usize,
    pub traces: u32,
    pub reads: u64,
    pub writes: u64,
}
impl Game {
    pub fn first_measurement(&self, after: bool) -> bool {
        !self.fps_auto_off
            && !self.fps_presentmon
            && self.link.is_none()
            && self.guard.is_none()
            && self.protection().is_none()
            && self.workshop_owner.is_none()
            && !self.fps_attempted[after as usize]
            && if after {
                self.after.is_none()
            } else {
                self.before.is_none()
            }
    }
    pub fn workshop(&self) -> Option<Self> {
        Some(Self {
            root: self.maps()?,
            name: format!("{} · Workshop", self.name),
            source: "Мастерская".into(),
            workshop_owner: Some(self.root.clone()),
            guard: self.guard.clone(),
            ..Self::default()
        })
    }
    pub fn maps(&self) -> Option<PathBuf> {
        let id = self.steam?;
        let steam = self.root.parent()?.parent()?;
        if !steam.ends_with("steamapps") {
            return None;
        }
        let dir = steam.join(r"workshop\content").join(id.to_string());
        dir.is_dir().then_some(dir)
    }
    pub fn cold(&self) -> bool {
        self.cold_only
            || (!self.include_used && (self.guard.is_some() || self.workshop_owner.is_some()))
    }
    pub fn enough(&self) -> bool {
        self.coverage >= 7200 && self.passes >= 3 && !self.limited && self.first_seen > 0
    }
    pub fn play_root(&self) -> &Path {
        self.workshop_owner.as_deref().unwrap_or(&self.root)
    }
    pub fn key(&self) -> String {
        blake3::hash(
            self.link
                .as_ref()
                .map(|l| &l.shortcut)
                .unwrap_or(&self.root)
                .to_string_lossy()
                .to_lowercase()
                .as_bytes(),
        )
        .to_hex()[..20]
            .to_owned()
    }
    pub fn file(&self, ext: &str) -> PathBuf {
        home().join(format!("{}.{ext}", self.key()))
    }
    pub fn changed(&self) -> bool {
        self.file("journal").is_file()
    }
}
#[cfg(test)]
thread_local! {static TEST_HOME:tempfile::TempDir=tempfile::tempdir().unwrap();}
pub fn home() -> PathBuf {
    #[cfg(test)]
    {
        TEST_HOME.with(|d| d.path().to_owned())
    }
    #[cfg(not(test))]
    PathBuf::from(env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA"))
        .join("GameCompress")
        .join("profiles")
}
pub fn save(path: &Path, obj: &impl Serialize) -> Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    tmp.write_all(&serde_json::to_vec(obj)?)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}
pub fn load() -> Result<Vec<Game>> {
    let path = home().join("games.json");
    if !path.exists() {
        return Ok(vec![]);
    }
    let mut games: Vec<Game> = serde_json::from_slice(&fs::read(path)?)?;
    for g in &mut games {
        if g.watch {
            g.refresh_guard()
        } else if let Some(tag) = crate::protection::detected(g) {
            g.guard = Some(tag.into());
        }
    }
    Ok(games)
}
pub fn reg(hive: HKEY, k: &str, n: &str) -> Option<String> {
    RegKey::predef(hive).open_subkey(k).ok()?.get_value(n).ok()
}
pub fn field(line: &str, k: &str) -> Option<String> {
    let mut i = line.split('"');
    i.next()?;
    if i.next()? != k {
        return None;
    }
    i.next()?;
    Some(i.next()?.replace(r"\\", r"\"))
}
fn add(list: &mut Vec<Game>, path: PathBuf, name: String, source: &str, steam: Option<u32>) {
    if !path.is_absolute() || !path.is_dir() || name.trim().is_empty() {
        return;
    }
    let lower = path.to_string_lossy().replace('/', r"\").to_lowercase();
    if let Some(g) = list.iter_mut().find(|g| {
        g.link.is_none() && g.root.to_string_lossy().replace('/', r"\").to_lowercase() == lower
    }) {
        if steam.is_some() {
            g.steam = steam;
            g.source = source.into();
            g.name = name;
        }
        return;
    }
    list.push(Game {
        root: PathBuf::from(path.to_string_lossy().replace('/', r"\")),
        name,
        source: source.into(),
        steam,
        ..Game::default()
    })
}
fn children(p: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
}
fn steam(g: &mut Vec<Game>, lib: &Path) {
    let apps = lib.join("steamapps");
    for p in children(&apps).filter(|p| p.extension().is_some_and(|s| s == "acf")) {
        let Ok(s) = fs::read_to_string(p) else {
            continue;
        };
        let get = |k| s.lines().find_map(|l| field(l, k));
        if let (Some(n), Some(d), Some(id)) = (
            get("name"),
            get("installdir"),
            get("appid").and_then(|s| s.parse::<u32>().ok()),
        ) {
            if id != 228980 && d.len() > 1 && Path::new(&d).components().count() == 1 && d != ".." {
                add(g, apps.join("common").join(d), n, "Steam", Some(id));
            }
        }
    }
}
fn regular(p: &Path) -> bool {
    p.symlink_metadata()
        .is_ok_and(|m| m.file_attributes() & 0x400 == 0)
}
fn likely(p: &Path, depth: usize) -> bool {
    if !regular(p) {
        return false;
    }
    walkdir::WalkDir::new(p)
        .max_depth(depth)
        .into_iter()
        .filter_entry(|e| regular(e.path()))
        .take(3000)
        .flatten()
        .any(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            name.ends_with(".exe")
                && ![
                    "unins",
                    "setup",
                    "redist",
                    "crash",
                    "helper",
                    "vc_red",
                    "uninstall",
                ]
                .iter()
                .any(|s| name.contains(s))
        })
}
pub fn manual(g: &mut Vec<Game>, p: &Path, single: bool) -> Result<()> {
    if !p.is_dir() || p.parent().is_none() || !regular(p) {
        bail!("Выберите локальную папку без ссылок")
    }
    let mut found = false;
    if single {
        if !likely(p, 8) {
            bail!("В этой папке не найден EXE игры")
        }
        add(
            g,
            p.to_owned(),
            p.file_name().unwrap().to_string_lossy().into(),
            "Вручную",
            None,
        );
    } else {
        steam(g, p);
        for dir in children(p).filter(|d| d.is_dir() && likely(d, 6)) {
            found = true;
            add(
                g,
                dir.clone(),
                dir.file_name().unwrap().to_string_lossy().into(),
                "Папка",
                None,
            );
        }
        if !found && !p.join("steamapps").is_dir() {
            bail!("Игры в подпапках не найдены. Для одной игры выберите «+ Игра».")
        }
    }
    for game in g {
        game.refresh_guard()
    }
    Ok(())
}
pub fn discover(mut g: Vec<Game>) -> Vec<Game> {
    let mut libs = vec![];
    for (h, k, v) in [
        (HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath"),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Valve\Steam",
            "InstallPath",
        ),
    ] {
        if let Some(base) = reg(h, k, v) {
            let base = PathBuf::from(base);
            if let Ok(text) = fs::read_to_string(base.join(r"steamapps\libraryfolders.vdf")) {
                libs.extend(
                    text.lines()
                        .filter_map(|l| field(l, "path"))
                        .map(PathBuf::from),
                )
            }
            libs.push(base)
        }
    }
    libs.sort();
    libs.dedup();
    for lib in libs {
        steam(&mut g, &lib)
    }
    if let Some(base) = env::var_os("ProgramData") {
        for item in children(&PathBuf::from(base).join(r"Epic\EpicGamesLauncher\Data\Manifests"))
            .filter(|p| p.extension().is_some_and(|e| e == "item"))
        {
            if let Ok(x) =
                serde_json::from_slice::<serde_json::Value>(&fs::read(item).unwrap_or_default())
            {
                if let (Some(path), Some(name)) =
                    (x["InstallLocation"].as_str(), x["DisplayName"].as_str())
                {
                    if x["bIsIncompleteInstall"] != true
                        && !x["LaunchExecutable"].as_str().unwrap_or("").is_empty()
                    {
                        add(&mut g, path.into(), name.into(), "Epic", None)
                    }
                }
            }
        }
    }
    for (k, v, title) in [
        (r"SOFTWARE\WOW6432Node\GOG.com\Games", "path", "GOG"),
        (
            r"SOFTWARE\WOW6432Node\Ubisoft\Launcher\Installs",
            "InstallDir",
            "Ubisoft",
        ),
        (r"SOFTWARE\WOW6432Node\EA Games", "Install Dir", "EA"),
        (
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
            "InstallLocation",
            "Steam",
        ),
    ] {
        if let Ok(key) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(k) {
            for id in key.enum_keys().flatten() {
                let appid = id
                    .strip_prefix("Steam App ")
                    .and_then(|s| s.parse::<u32>().ok());
                if title == "Steam" && (appid.is_none() || appid == Some(228980)) {
                    continue;
                }
                let Ok(sub) = key.open_subkey(&id) else {
                    continue;
                };
                if let Ok(p) = sub.get_value::<String, _>(v) {
                    let p = PathBuf::from(p.trim_end_matches(['\\', '/']));
                    let n = sub
                        .get_value("DisplayName")
                        .or_else(|_| sub.get_value("gameName"))
                        .unwrap_or_else(|_| {
                            p.file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned()
                        });
                    add(&mut g, p, n, title, appid)
                }
            }
        }
    }
    for d in 'C'..='Z' {
        let root = format!("{d}:\\");
        if unsafe {
            windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(crate::wide(&root).as_ptr())
        } != 3
        {
            continue;
        }
        for p in children(&PathBuf::from(root).join("XboxGames")) {
            if p.join("Content").is_dir() {
                add(
                    &mut g,
                    p.join("Content"),
                    p.file_name().unwrap().to_string_lossy().into(),
                    "Xbox",
                    None,
                )
            }
        }
    }
    for game in &mut g {
        game.refresh_guard()
    }
    g.sort_by_key(|v| v.name.to_lowercase());
    g
}
pub fn image(pid: u32) -> Option<PathBuf> {
    if pid == 0 || pid == 4 {
        return None; // Idle and System cannot be a launched game.
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 2048];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        (ok != 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    }
}

fn volume_path(path: &Path) -> bool {
    const PREFIX: &[u8] = br"\Device\Volume{";
    path.as_os_str()
        .as_encoded_bytes()
        .get(..PREFIX.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(PREFIX))
}

// QueryFullProcessImageNameW can succeed with an NT device path on a
// letterless Dokan volume. Resolve only our mount directory, never the EXE.
fn mount_device(root: &Path) -> Option<PathBuf> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_NAME_OPENED, FILE_READ_ATTRIBUTES,
        GetFinalPathNameByHandleW, VOLUME_NAME_NT,
    };
    if !root.file_name()?.to_str()?.starts_with("gva-")
        || root.parent()? != PathBuf::from(env::var_os("LOCALAPPDATA")?).join(r"GameVault\Mounts")
    {
        return None;
    }
    let dir = fs::File::options()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(root)
        .ok()?;
    let mut buf = [0u16; 1024];
    let len = unsafe {
        GetFinalPathNameByHandleW(
            dir.as_raw_handle(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            VOLUME_NAME_NT | FILE_NAME_OPENED,
        )
    } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let device = PathBuf::from(String::from_utf16(&buf[..len]).ok()?);
    volume_path(&device).then_some(device)
}

fn below(p: &Path, root: &Path) -> bool {
    p.to_string_lossy()
        .to_lowercase()
        .starts_with(&(root.to_string_lossy().trim_end_matches('\\').to_lowercase() + r"\"))
}
pub fn under(p: &Path, root: &Path) -> bool {
    below(p, root) || (volume_path(p) && mount_device(root).is_some_and(|dev| below(p, &dev)))
}
pub fn foreground() -> Option<(u32, PathBuf)> {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
        Some((pid, image(pid)?))
    }
}
pub fn running(root: &Path) -> bool {
    find_pid(&[root]).is_none_or(|pid| pid != 0)
}
// None means the snapshot failed. Zero means no matching process.
pub fn find_pid(roots: &[&Path]) -> Option<u32> {
    unsafe {
        let h = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry = PROCESSENTRY32W::default();
        entry.dwSize = size_of_val(&entry) as u32;
        let mut status = Process32FirstW(h, &mut entry);
        let mut found = (status != 0).then_some(0);
        while status != 0 {
            if image(entry.th32ProcessID).is_some_and(|p| roots.iter().any(|root| under(&p, root)))
            {
                found = Some(entry.th32ProcessID);
                break;
            }
            status = Process32NextW(h, &mut entry);
        }
        CloseHandle(h);
        found
    }
}
#[test]
fn dokan_native_image_matches_only_its_volume() {
    let volume = Path::new(r"\Device\Volume{123}\");
    let image = Path::new(r"\DEVICE\Volume{123}\bin\game.exe");
    assert!(volume_path(image));
    assert!(!volume_path(Path::new(r"\Device\HarddiskVolume2\game.exe")));
    assert!(!volume_path(Path::new(r"C:\games\game.exe")));
    assert!(below(image, volume));
    assert!(!below(
        Path::new(r"\Device\Volume{123}-other\game.exe"),
        volume
    ));
    assert!(!below(Path::new(r"\Device\Volume{124}\game.exe"), volume));
}
pub fn hardware() -> Result<Vec<(String, String)>> {
    let ps = PathBuf::from(env::var_os("SystemRoot").unwrap())
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let s = r#"[Console]::OutputEncoding=[Text.Encoding]::UTF8
$c=Get-CimInstance Win32_Processor | Select-Object -First 1
$o=Get-CimInstance Win32_OperatingSystem
$r=@(Get-CimInstance Win32_PhysicalMemory)
$rows=[ordered]@{}
$rows['Система']="$($o.Caption)  ·  $($o.Version)"
$rows['Процессор']=$c.Name.Trim()
$rows['Ядра и потоки']="$($c.NumberOfCores) / $($c.NumberOfLogicalProcessors)"
$rows['Кэш L2 / L3']="$($c.L2CacheSize/1024) / $($c.L3CacheSize/1024) МиБ"
$rows['Видеокарта']=((Get-CimInstance Win32_VideoController).Name -join ', ')
$rows['Оперативная память']="$((($r | Measure-Object Capacity -Sum).Sum)/1GB) ГиБ · $($r.Count) мод."
$rows['Модули']= (($r | ForEach-Object {"$($_.Manufacturer) $($_.PartNumber)".Trim()} | Select-Object -Unique) -join ', ')
$rows['Тип и скорость']=(($r | ForEach-Object { $type = switch($_.SMBIOSMemoryType){26{'DDR4'}34{'DDR5'}24{'DDR3'}30{'LPDDR4'}35{'LPDDR5'}default{'RAM'}}; "$type  ·  $($_.ConfiguredClockSpeed) МТ/с" } | Select-Object -Unique) -join ', ')
$rows['Тайминги RAM']='Недоступны через WMI'
Get-Disk | ForEach-Object {$rows["Диск $($_.Number)"]="$($_.FriendlyName)  ·  $($_.BusType)  ·  $([math]::Round($_.Size/1GB)) ГиБ"}
$rows|ConvertTo-Json -Compress"#;
    let out = Command::new(ps)
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", s])
        .output()?;
    let mut rows: BTreeMap<String, String> = serde_json::from_slice(&out.stdout)?;
    let mut result = vec![];
    for key in [
        "Система",
        "Процессор",
        "Ядра и потоки",
        "Кэш L2 / L3",
        "Видеокарта",
        "Оперативная память",
        "Модули",
        "Тип и скорость",
        "Тайминги RAM",
    ] {
        if let Some(v) = rows.remove(key) {
            result.push((key.into(), v))
        }
    }
    result.extend(rows);
    Ok(result)
}

#[test]
fn obsolete_launch_mode_is_ignored_when_loading_old_profiles() -> Result<()> {
    let games: Vec<Game> =
        serde_json::from_str(r#"[{"dense":true,"local_view":true},{"local_view":false}]"#)?;
    assert!(games[0].dense && !games[1].dense);
    let stored = serde_json::to_value(&games)?;
    assert!(stored[0].get("local_view").is_none());
    assert!(stored[1].get("local_view").is_none());
    Ok(())
}

#[test]
fn fps_trials_are_once_per_side_and_survive_restart() -> Result<()> {
    let mut g: Game = serde_json::from_str("{}")?;
    assert!(g.first_measurement(false));
    g.fps_attempted[0] = true;
    let mut g: Game = serde_json::from_slice(&serde_json::to_vec(&g)?)?;
    assert!(!g.first_measurement(false) && g.first_measurement(true));
    g.fps_auto_off = true;
    assert!(!g.first_measurement(true));
    g.fps_auto_off = false;
    g.fps_presentmon = true;
    assert!(!g.first_measurement(true));
    g.fps_presentmon = false;
    g.after = Some(Default::default());
    assert!(!g.first_measurement(true));
    g.after = None;
    g.guard = Some("protected".into());
    assert!(!g.first_measurement(true));
    Ok(())
}
