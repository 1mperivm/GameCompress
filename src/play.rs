//! Temporary GVA session. A Steam path is swapped only after full verification,
//! with an explicit confirmation in the UI and a durable recovery note.
use crate::{
    library::{self, Game},
    protection,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::Write,
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

#[derive(Clone, Copy)]
enum Transport {
    Game,
    Cache,
    Ranges,
}
struct Provider {
    child: Child,
    control: PathBuf,
    _dir: tempfile::TempDir,
}
impl Provider {
    fn start(
        archive: &Path,
        root: Option<&Path>,
        profile: &crate::tuning::Profile,
    ) -> Result<(Self, PathBuf)> {
        Self::start_mode(archive, root, profile, Transport::Game)
    }
    fn start_mode(
        archive: &Path,
        root: Option<&Path>,
        profile: &crate::tuning::Profile,
        mode: Transport,
    ) -> Result<(Self, PathBuf)> {
        let dir = tempfile::tempdir()?;
        let control = dir.path().join("mount");
        let p = Command::new(std::env::current_exe()?.with_file_name("GameVault.exe"))
            .env("GAMEVAULT_PROFILE", serde_json::to_string(profile)?)
            .arg(match mode {
                Transport::Game => "stream",
                Transport::Cache => "cache-stream",
                Transport::Ranges => "cache-range",
            })
            .arg(archive)
            .arg(&control)
            .args(root)
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut provider = Provider {
            child: p,
            control,
            _dir: dir,
        };
        loop {
            if provider.child.try_wait()?.is_some() {
                let mut err = String::new();
                if let Some(mut f) = provider.child.stderr.take() {
                    use std::io::Read;
                    let _ = f.read_to_string(&mut err);
                }
                bail!("Не удалось подключить архив. {err}")
            }
            if let Ok(s) = fs::read_to_string(&provider.control) {
                let mount = PathBuf::from(s);
                let base = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LocalAppData")?)
                    .join(r"GameVault\Mounts");
                if mount.is_dir()
                    && mount.parent() == Some(base.as_path())
                    && mount
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .starts_with("gva-")
                {
                    return Ok((provider, mount));
                }
            }
            thread::sleep(Duration::from_millis(150))
        }
    }
    fn stop_and_report(&mut self) -> Result<(bool, String, String)> {
        let _ = fs::remove_file(&self.control);
        let status = self.child.wait()?;
        use std::io::Read;
        let mut log = String::new();
        let mut err = String::new();
        if let Some(mut f) = self.child.stdout.take() {
            f.read_to_string(&mut log)?;
        }
        if let Some(mut f) = self.child.stderr.take() {
            f.read_to_string(&mut err)?;
        }
        Ok((status.success(), log, err))
    }
    fn finish(&mut self) -> Result<String> {
        let (success, log, err) = self.stop_and_report()?;
        ensure!(
            success && err.is_empty(),
            "Проверьте папку GameVault\\Mounts. {err}"
        );
        let line = log.lines().last().unwrap_or_default();
        #[cfg(test)]
        println!("GameVault: {log}");
        let value = |k: &str| {
            line.split_whitespace()
                .find_map(|s| s.strip_prefix(k)?.parse::<u64>().ok())
        };
        ensure!(
            value("cleaned=") == Some(1),
            "Проверьте отключение виртуальной папки"
        );
        ensure!(
            value("errors=") == Some(0),
            "Во время игры возникли ошибки чтения"
        );
        Ok("Игра закрыта · временные файлы удалены".to_owned())
    }
}
impl Drop for Provider {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.control);
        let _ = self.child.wait();
    }
}

struct Swap {
    dir: PathBuf,
    original: PathBuf,
    mount: PathBuf,
}
impl Swap {
    fn link(&self) -> PathBuf {
        self.dir.join("View")
    }
    fn backup(&self) -> PathBuf {
        self.dir.join("Original")
    }
    fn matches(&self, p: &Path) -> bool {
        p.symlink_metadata()
            .is_ok_and(|m| m.file_attributes() & 0x400 != 0)
            && fs::read_link(p).is_ok_and(|v| v == self.mount)
    }
    fn attach(root: &Path, mount: &Path) -> Result<Self> {
        ensure!(
            root.is_absolute()
                && root.is_dir()
                && root.symlink_metadata()?.file_attributes() & 0x400 == 0,
            "Нужна исходная папка игры"
        );
        let parent = root.parent().context("Нет папки")?;
        let dir = tempfile::Builder::new()
            .prefix(".gva-")
            .tempdir_in(parent)?
            .keep();
        let swap = Self {
            dir,
            original: root.to_owned(),
            mount: mount.to_owned(),
        };
        let mut note = fs::File::create_new(swap.dir.join("RECOVERY.txt"))?;
        writeln!(
            note,
            "GameCompress\nGame: {}\nView: {}\nBackup: {}\nAfter closing the game and all launchers, if Original exists, move only the game junction pointing to View aside. Move Original back to Game. Do not overwrite any directory.",
            root.display(),
            mount.display(),
            swap.backup().display()
        )?;
        note.sync_all()?;
        drop(note);
        junction(&swap.link(), mount)?;
        ensure!(!library::running(root), "Игра уже запущена");
        fs::rename(root, swap.backup())?;
        fs::rename(swap.link(), root)?;
        Ok(swap)
    }
    fn restore(&self) -> Result<()> {
        if self.backup().try_exists()? {
            ensure!(
                self.backup().symlink_metadata()?.file_attributes() & 0x400 == 0,
                "Проверьте оригинал"
            );
            if self.matches(&self.original) {
                fs::rename(&self.original, self.link())?
            }
            ensure!(
                self.original.symlink_metadata().is_err(),
                "Путь к игре занят"
            );
            fs::rename(self.backup(), &self.original)?;
        }
        if self.matches(&self.link()) {
            fs::remove_dir(self.link())?
        }
        if self.dir.exists() {
            let _ = fs::remove_file(self.dir.join("RECOVERY.txt"));
            let _ = fs::remove_dir(&self.dir);
        }
        Ok(())
    }
}
impl Drop for Swap {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}
fn junction(link: &Path, target: &Path) -> Result<()> {
    let ps = PathBuf::from(std::env::var_os("SystemRoot").context("Windows")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let status=Command::new(ps).creation_flags(CREATE_NO_WINDOW).env("GC_STAGE",link).env("GC_MOUNT",target)
        .args(["-NoProfile","-NonInteractive","-Command","$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path $env:GC_STAGE -Target $env:GC_MOUNT | Out-Null"]).output()?;
    ensure!(
        status.status.success()
            && link.symlink_metadata()?.file_attributes() & 0x400 != 0
            && fs::read_link(link)? == target,
        "Не удалось проверить точку подключения"
    );
    Ok(())
}

// Keep the updater's writable tree on NTFS. Only the directory containing the
// large resources is served by WinFsp. Retain the session's local changes.
struct CacheView {
    root: PathBuf,
    link: PathBuf,
    target: PathBuf,
    staged: u64,
}
impl CacheView {
    fn stage(mount: &Path, assets: &Path) -> Result<Self> {
        let leaf = assets.file_name().context("Missing resource directory")?;
        let target = mount.join(leaf);
        ensure!(target.is_dir(), "Missing assets");
        let base = mount
            .parent()
            .and_then(Path::parent)
            .context("Mount root")?
            .join("Sessions");
        fs::create_dir_all(&base)?;
        crate::storage::plain(&base)?;
        let root = base.join(mount.file_name().context("Mount name")?);
        fs::create_dir(&root)?;
        let mut staged = 0u64;
        // Never follow another mount or silently expand a second resource tree.
        for item in walkdir::WalkDir::new(mount)
            .follow_root_links(true)
            .follow_links(false)
            .min_depth(1)
            .into_iter()
            .filter_entry(|e| e.path() != target)
        {
            let entry = item?;
            let src = entry.path();
            crate::storage::plain(src)?;
            let dst = root.join(src.strip_prefix(mount)?);
            if entry.file_type().is_dir() {
                fs::create_dir(dst)?;
            } else {
                let size = entry.metadata()?.len();
                staged = staged.checked_add(size).context("Size overflow")?;
                ensure!(
                    entry.file_type().is_file()
                        && size <= 8 << 20
                        && staged <= 64 << 20
                        && !src
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("resource")),
                    "Unexpected content outside resource directory"
                );
                let mut from = fs::File::open(src)?;
                let mut to = fs::File::create_new(dst)?;
                ensure!(
                    std::io::copy(&mut from, &mut to)? == size,
                    "Short settings file"
                );
                to.set_modified(from.metadata()?.modified()?)?;
            }
        }
        let view = Self {
            link: root.join(leaf),
            root,
            target,
            staged,
        };
        junction(&view.link, &view.target)?;
        Ok(view)
    }
    fn disconnect(&self) -> Result<()> {
        match self.link.symlink_metadata() {
            Ok(m) => {
                ensure!(
                    m.file_attributes() & 0x400 != 0 && fs::read_link(&self.link)? == self.target,
                    "Unexpected session path"
                );
                fs::remove_dir(&self.link)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }
}
impl Drop for CacheView {
    fn drop(&mut self) {
        let _ = self.disconnect();
    }
}

pub(crate) fn manifest(root: &Path, id: u32) -> Result<u64> {
    let common = root.parent().context("Steam")?;
    ensure!(
        common.ends_with("common") && common.parent().is_some_and(|p| p.ends_with("steamapps")),
        "Нужна установленная игра Steam"
    );
    let text = fs::read_to_string(
        common
            .parent()
            .unwrap()
            .join(format!("appmanifest_{id}.acf")),
    )?;
    let get = |key: &str| text.lines().find_map(|line| library::field(line, key));
    ensure!(
        get("appid") == Some(id.to_string())
            && get("installdir").as_deref() == root.file_name().and_then(|v| v.to_str())
            && get("StateFlags").as_deref() == Some("4"),
        "Проверьте установку Steam и завершите обновления"
    );
    let build = get("buildid")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .context("Не определена сборка игры Steam")?;
    let target = get("TargetBuildID")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    ensure!(
        target == 0 || target == build,
        "Steam ожидает установки обновления"
    );
    Ok(build)
}
pub fn run(
    game: &Game,
    archive: &Path,
    exe: Option<&Path>,
    progress: &dyn Fn(String),
) -> Result<String> {
    session(game, archive, exe, progress, None)
}
pub(crate) fn managed(
    game: &Game,
    archive: &Path,
    build: u64,
    progress: &dyn Fn(String),
) -> Result<String> {
    session(game, archive, None, progress, Some(build))
}
fn session(
    game: &Game,
    archive: &Path,
    exe: Option<&Path>,
    progress: &dyn Fn(String),
    build: Option<u64>,
) -> Result<String> {
    let root = &game.root;
    ensure!(
        !library::under(archive, root) && !library::running(root) && !protection::checker(),
        "Закройте игру и проверьте расположение архива"
    );
    for entry in walkdir::WalkDir::new(root).follow_links(false) {
        let entry = entry?;
        ensure!(
            entry.path().symlink_metadata()?.file_attributes() & 0x400 == 0
                && protection::marker(&entry.file_name().to_string_lossy()).is_none(),
            "Запуск отключён для ссылок и защищённых игр"
        );
    }
    if let Some(id) = game.steam {
        manifest(root, id)?;
    }
    let mut profile = crate::tuning::Profile::default();
    profile.frame_ms = crate::display::budget(game).0;
    if let Some(t) = &game.before {
        profile.mean_fps = t.avg;
        profile.display_hz = t.screen.hz;
        profile.frame_p99_ms = t.p99;
    }
    let (mut provider, mount) =
        Provider::start(archive, build.is_none().then_some(root), &profile)?;
    progress("Архив подключён · ожидаем запуска игры…".into());
    ensure!(
        !library::running(root) && !protection::checker(),
        "Закройте игру и дождитесь завершения проверок"
    );
    if let Some(id) = game.steam {
        let current = manifest(root, id)?;
        if let Some(expected) = build {
            ensure!(
                current == expected && fs::read_dir(root)?.next().is_none(),
                "Изменения Steam. Сначала восстановите игру для обновления"
            );
        }
        let steam = library::reg(
            winreg::enums::HKEY_CURRENT_USER,
            r"Software\Valve\Steam",
            "SteamExe",
        )
        .context("Не найден Steam")?;
        let swap = Swap::attach(root, &mount)?;
        let result = (|| -> Result<()> {
            if let Some(expected) = build {
                ensure!(
                    manifest(root, id)? == expected
                        && fs::read_dir(swap.backup())?.next().is_none(),
                    "Изменения Steam перед запуском. Проверьте обновления."
                );
            }
            Command::new(steam)
                .args(["-applaunch", &id.to_string()])
                .spawn()?;
            let now = Instant::now();
            let paths = [root.as_path(), mount.as_path()];
            let mut pid = loop {
                if let Some(pid) = library::find_pid(&paths).filter(|p| *p > 0) {
                    break pid;
                }
                ensure!(
                    now.elapsed().as_secs() < 120,
                    "Игра не запустилась за 2 минуты"
                );
                thread::sleep(Duration::from_secs(1));
            };
            progress("Игра запущена из GVA · после выхода отключим архив".into());
            let started = Instant::now();
            loop {
                // Wait on a single process in the steady state. Recheck both
                // locations on exit because a bootstrapper may spawn the game.
                use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::*};
                let h = unsafe {
                    OpenProcess(
                        PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                        0,
                        pid,
                    )
                };
                let mut exit_code = 0;
                if !h.is_null() {
                    if library::image(pid)
                        .is_some_and(|p| paths.iter().any(|r| library::under(&p, r)))
                    {
                        unsafe {
                            WaitForSingleObject(h, INFINITE);
                            GetExitCodeProcess(h, &mut exit_code);
                        }
                    }
                    unsafe {
                        CloseHandle(h);
                    }
                }
                thread::sleep(Duration::from_secs(3));
                match library::find_pid(&paths) {
                    Some(0) => {
                        ensure!(
                            build.is_none() || (exit_code == 0 && started.elapsed().as_secs() >= 9),
                            "Игра быстро закрылась или вернула ошибку (код {exit_code}). Можно повторить запуск через обычную папку."
                        );
                        break;
                    }
                    Some(id) => pid = id,
                    None => continue,
                }
            }
            Ok(())
        })();
        let mut restored = swap.restore();
        for _ in 0..8 {
            if restored.is_ok() {
                break;
            }
            thread::sleep(Duration::from_secs(1));
            restored = swap.restore();
        }
        restored.with_context(|| {
            format!("Проверьте восстановление папки! См. {}", swap.dir.display())
        })?;
        drop(swap);
        result?;
    } else {
        let rel = exe.context("Выберите игру")?.strip_prefix(root)?;
        ensure!(
            rel.components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
                && rel
                    .extension()
                    .is_some_and(|v| v.eq_ignore_ascii_case("exe")),
            "Выберите EXE внутри игры"
        );
        let path = mount.join(rel);
        let mut child = Command::new(&path)
            .current_dir(path.parent().unwrap())
            .spawn()?;
        progress("Игра запущена из GVA · дождитесь выхода".into());
        let status = child.wait()?;
        loop {
            thread::sleep(Duration::from_secs(3));
            if !library::running(&mount) {
                break;
            }
        }
        ensure!(status.success(), "Игра завершилась с кодом {status}")
    }
    provider.finish()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Uses Windows Cloud Files and adjacent GameVault in an isolated folder"]
    fn stream_roundtrip() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("Test game");
        fs::create_dir(&root)?;
        let file = root.join("sample.pak");
        let archive = dir.path().join("scratch.gva");
        let seed = format!("{:?}", Instant::now()).into_bytes().repeat(10000);
        fs::write(&file, &seed)?;
        ensure!(
            Command::new(std::env::current_exe()?.with_file_name("GameVault.exe"))
                .arg("pack")
                .arg(&root)
                .arg(&archive)
                .status()?
                .success(),
            "fixture pack"
        );
        let mut f = fs::File::open(&archive)?;
        use std::io::{Read, Seek, SeekFrom};
        f.seek(SeekFrom::End(-40))?;
        let mut key = [0u8; 32];
        f.read_exact(&mut key)?;
        let history = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
            .join(r"GameVault\History")
            .join(format!("{}.json", blake3::Hash::from(key).to_hex()));
        ensure!(!history.try_exists()?, "unexpected history");
        for i in 0..2 {
            let (mut provider, mount) =
                Provider::start(&archive, Some(&root), &Default::default())?;
            {
                let _guard = Swap::attach(&root, &mount)?;
                assert_eq!(fs::read(&file)?, seed);
            }
            assert_eq!(fs::read(&file)?, seed);
            let result = provider.finish()?;
            println!("{result}");
            ensure!(!mount.exists(), "Volume left mounted");
            let trace = fs::read_to_string(&history)?;
            assert!(trace.contains("blocks"));
            if i == 1 {
                assert!(trace.len() > 90)
            }
        }
        fs::remove_file(history)?;
        Ok(())
    }
    #[test]
    fn restore_on_early_return() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("Test game");
        let mount = dir.path().join("Temporary view");
        fs::create_dir(&root)?;
        fs::create_dir(&mount)?;
        fs::write(root.join("a"), b"before")?;
        fs::write(mount.join("a"), b"during")?;
        {
            let _guard = Swap::attach(&root, &mount)?;
            assert_eq!(fs::read(root.join("a"))?, b"during");
        }
        assert_eq!(fs::read(root.join("a"))?, b"before");
        assert_eq!(fs::read(mount.join("a"))?, b"during");
        Ok(())
    }
}

// Explicit test only. Use an existing verified archive and the cache discovered
// by this launcher. Never mount its executable, the game or a service.
pub(crate) fn cache_trial(
    shortcut: &Path,
    archive: &Path,
    report: &Path,
    ranges: bool,
) -> Result<()> {
    ensure!(
        report.is_absolute() && archive.is_absolute() && archive.is_file(),
        "Invalid test paths"
    );
    let g = crate::chain::add(shortcut.to_owned())?;
    let l = g.link.as_ref().context("Shortcut expected")?;
    ensure!(
        !crate::resources::active(&g),
        "Restore managed assets before this trial"
    );
    ensure!(
        l.target
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("Majestic Launcher.exe")),
        "This test expects the Majestic shortcut"
    );
    let assets = crate::resources::suggest(&l.target).context("No current resource folder")?;
    let root = assets.parent().context("No cache parent")?;
    ensure!(
        root.file_name()
            .is_some_and(|p| p.eq_ignore_ascii_case("cache"))
            && root.parent().and_then(Path::parent).is_some(),
        "Invalid cache name"
    );
    for p in root.ancestors() {
        crate::storage::plain(p)?;
    }
    for p in [archive, report, shortcut, &l.target] {
        ensure!(
            !library::under(p, root),
            "Keep launcher and report outside cache"
        );
    }
    ensure!(
        !crate::resources::busy(l),
        "Close Majestic and GTA before starting"
    );
    fs::create_dir(report)?;
    let mut trace = fs::File::create_new(report.join("trial.log"))?;
    writeln!(trace, "checking={}", root.display())?;
    let mut client = crate::discovery::recording::Client::default();
    client.folder = crate::resources::launcher_data(&l.target)
        .context("Data folder")?
        .join(r"Multiplayer\logs");
    client.read(0, true);
    let mut profile = crate::tuning::Profile::default();
    profile.frame_ms = crate::display::budget(&g).0;
    let mode = if ranges {
        Transport::Ranges
    } else {
        Transport::Cache
    };
    let (mut provider, mount) = Provider::start_mode(archive, Some(root), &profile, mode)?;
    writeln!(trace, "mount={}", mount.display())?;
    ensure!(
        !crate::resources::busy(l),
        "Application started while comparing. No swap."
    );
    let view = if ranges {
        Some(CacheView::stage(&mount, &assets)?)
    } else {
        None
    };
    if let Some(v) = &view {
        writeln!(trace, "settings={} staged={}", v.root.display(), v.staged)?;
    }
    ensure!(!crate::resources::busy(l), "Launcher opened while staging");
    let swap = Swap::attach(root, view.as_ref().map_or(&mount, |v| &v.root))?;
    writeln!(trace, "original={}", swap.backup().display())?;
    trace.sync_all()?;
    ensure!(
        swap.matches(root) && swap.backup().join(assets.file_name().unwrap()).is_dir(),
        "Check the cache paths"
    );
    unsafe {
        windows_sys::Win32::System::Com::CoInitializeEx(std::ptr::null(), 2);
    }
    let launch = crate::chain::Session::start(std::ptr::null_mut(), l)?;
    let start = Instant::now();
    let _ = writeln!(trace, "launcher_pid={}", launch.root_pid);
    let mut last = String::new();
    let mut quiet = None;
    let mut ever = false;
    let mut stages = 0;
    let mut provider_failed = false;
    loop {
        let sec = start.elapsed().as_secs();
        let list = crate::discovery::names();
        let mut current: Vec<_> = list
            .iter()
            .filter(|(_, _, name)| crate::discovery::relevant(name))
            .map(|(_, _, n)| n.as_str())
            .collect();
        current.sort_unstable();
        current.dedup();
        let running = list.is_empty() || !current.is_empty() || crate::resources::busy(l);
        if !current.is_empty() {
            ever = true;
        }
        if running {
            quiet = None;
        }
        if provider.child.try_wait().ok().flatten().is_some() && !provider_failed {
            provider_failed = true;
            let _ = writeln!(trace, "{sec} provider stopped early");
        }
        client.read(start.elapsed().as_millis() as u64, false);
        for (ms, event) in &client.stages[stages..] {
            let _ = writeln!(trace, "{ms}ms {event}");
        }
        stages = client.stages.len();
        let stat = fs::read_to_string(provider.control.with_extension("stats")).unwrap_or_default();
        let state = format!("processes={current:?} {stat}");
        if state != last {
            let _ = writeln!(trace, "{sec}s {state}");
            last = state;
        }
        if !running
            && quiet.get_or_insert_with(Instant::now).elapsed()
                >= Duration::from_secs(if ever { 8 } else { 60 })
        {
            break;
        }
        thread::sleep(Duration::from_secs(1));
    }
    for _ in 0..15 {
        if swap.restore().is_ok() {
            break;
        }
        thread::sleep(Duration::from_secs(1));
    }
    swap.restore()
        .context("Restore the folder using the RECOVERY.txt note")?;
    ensure!(
        root.is_dir() && !swap.backup().try_exists()? && crate::storage::plain(root).is_ok(),
        "Check restored cache"
    );
    let _ = writeln!(trace, "restored={}", root.display());
    if let Some(v) = &view {
        v.disconnect()?;
    }
    let (ok, log, err) = provider.stop_and_report()?;
    let loaded = client.stages.iter().any(|(_, s)| *s == "loaded");
    let connected = client.stages.iter().any(|(_, s)| *s == "connected");
    writeln!(trace, "game_loaded={loaded} server_connected={connected}")?;
    writeln!(trace, "{log}{err}")?;
    trace.sync_all()?;
    ensure!(
        ok && log
            .lines()
            .last()
            .is_some_and(|s| s.starts_with("errors=0 "))
            && !provider_failed,
        "Inspect trial.log for read errors"
    );
    ensure!(
        loaded && connected,
        "Session ended before confirmed server entry"
    );
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore = "Disposable cache projection with ordinary sidecars and changed data"]
fn cache_trial_fixture() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cache = dir.path().join("cache");
    let inner = cache.join("server");
    fs::create_dir_all(&inner)?;
    let a = inner.join("main.resource");
    let c = inner.join("live.metadata");
    let b = inner.join("update.resource");
    let data: Vec<_> = (0..1_200_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(&a, &data)?;
    fs::write(&b, &data)?;
    fs::write(&c, b"old")?;
    let ts = a.metadata()?.last_write_time();
    let arc = dir.path().join("example.gva");
    let status = Command::new(std::env::current_exe()?.with_file_name("GameVault.exe"))
        .creation_flags(CREATE_NO_WINDOW)
        .env("GAMEVAULT_DENSE", "1")
        .arg("pack")
        .arg(&cache)
        .arg(&arc)
        .status()?;
    ensure!(status.success(), "Pack test");
    let (mut provider, mount) =
        Provider::start_mode(&arc, Some(&cache), &Default::default(), Transport::Cache)?;
    {
        let swap = Swap::attach(&cache, &mount)?;
        assert_eq!(a.metadata()?.last_write_time(), ts);
        assert!(swap.matches(&cache));
        assert_eq!(fs::read(&a)?, data);
        assert_eq!(fs::read(&c)?, b"old");
        fs::write(&c, b"new")?;
        fs::write(&b, b"patched")?;
        fs::write(inner.join("new.dat"), b"extra")?;
        swap.restore()?;
    }
    assert_eq!(fs::read(&a)?, data);
    assert_eq!(fs::read(&b)?, data);
    assert_eq!(fs::read(&c)?, b"old");
    let (ok, log, err) = provider.stop_and_report()?;
    println!("{log} {err}");
    ensure!(
        ok && log.contains("errors=0 cleaned=0"),
        "Changed files expected"
    );
    assert_eq!(fs::read(mount.join("server/live.metadata"))?, b"new");
    assert_eq!(fs::read(mount.join("server/update.resource"))?, b"patched");
    assert_eq!(fs::read(mount.join("server/new.dat"))?, b"extra");
    ensure!(
        !mount.join("server/main.resource").exists(),
        "Unchanged file left"
    );
    for f in ["live.metadata", "update.resource", "new.dat"] {
        fs::remove_file(mount.join("server").join(f))?;
    }
    fs::remove_dir(mount.join("server"))?;
    fs::remove_dir(mount)?;
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore = "Disposable cache projection with the optional WinFsp adapter"]
fn range_cache_fixture() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let cache = dir.path().join("cache");
    let inner = cache.join("server");
    fs::create_dir_all(&inner)?;
    let a = inner.join("main.resource");
    let c = inner.join(".local_storage");
    let dat = cache.join("dlccache/test.dat");
    fs::create_dir(cache.join("dlccache"))?;
    fs::write(&dat, b"original")?;
    let data: Vec<_> = (0..1_200_000u32).map(|i| (i % 251) as u8).collect();
    fs::write(&a, &data)?;
    fs::write(&c, b"old")?;
    let ts = a.metadata()?.last_write_time();
    let arc = dir.path().join("example.gva");
    let status = Command::new(std::env::current_exe()?.with_file_name("GameVault.exe"))
        .creation_flags(CREATE_NO_WINDOW)
        .env("GAMEVAULT_DENSE", "1")
        .arg("pack")
        .arg(&cache)
        .arg(&arc)
        .status()?;
    ensure!(status.success(), "Pack test");
    let (mut provider, mount) =
        Provider::start_mode(&arc, Some(&cache), &Default::default(), Transport::Ranges)?;
    let changes = mount
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("Changes")
        .join(mount.file_name().unwrap());
    let view = CacheView::stage(&mount, &inner)?;
    assert_eq!(view.staged, 8);
    {
        let swap = Swap::attach(&cache, &view.root)?;
        assert_eq!(fs::read(&dat)?, b"original");
        fs::remove_file(&dat)?;
        fs::write(&dat, b"new")?;
        fs::rename(&dat, dat.with_extension("tmp"))?;
        assert_eq!(a.metadata()?.last_write_time(), ts);
        assert!(swap.matches(&cache));
        assert_eq!(fs::read(&a)?, data);
        assert_eq!(fs::read(&c)?, b"old");
        fs::write(&c, b"new-value")?;
        assert_eq!(fs::read(&c)?, b"new-value");
        assert!(fs::write(&a, b"should fail").is_err());
        assert_eq!(fs::read(&a)?, data);
        swap.restore()?;
    }
    assert_eq!(fs::read(&a)?, data);
    assert_eq!(fs::read(&c)?, b"old");
    assert_eq!(fs::read(&dat)?, b"original");
    view.disconnect()?;
    let tmp = view.root.join("dlccache/test.tmp");
    assert_eq!(fs::read(&tmp)?, b"new");
    fs::remove_file(tmp)?;
    fs::remove_dir(view.root.join("dlccache"))?;
    fs::remove_dir(&view.root)?;
    let (ok, log, err) = provider.stop_and_report()?;
    println!("{log} {err}");
    ensure!(
        ok && log.contains("errors=0 cleaned=1"),
        "Check provider shutdown"
    );
    assert_eq!(
        fs::read(changes.join("server/.local_storage"))?,
        b"new-value"
    );
    fs::remove_file(changes.join("server/.local_storage"))?;
    fs::remove_dir(changes.join("server"))?;
    fs::remove_dir(changes)?;
    Ok(())
}
