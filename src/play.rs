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
        Self::open(archive, root, profile, false)
    }
    fn open(
        archive: &Path,
        root: Option<&Path>,
        profile: &crate::tuning::Profile,
        record: bool,
    ) -> Result<(Self, PathBuf)> {
        crate::drivers::require()?;
        let dir = tempfile::tempdir()?;
        let control = dir.path().join("mount");
        let mut cmd = crate::vault_command()?;
        cmd.env_remove("GAMEVAULT_RECORD_HEAT");
        if record {
            cmd.env("GAMEVAULT_RECORD_HEAT", dir.path().join("ranges.json"));
        }
        let p = cmd
            .env("GAMEVAULT_PROFILE", serde_json::to_string(profile)?)
            .arg("dokan-game")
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
        // Keep only aggregate counters for the latest session, never game paths.
        if let Some(base) = std::env::var_os("LOCALAPPDATA") {
            let dir = PathBuf::from(base).join("GameVault");
            if let Ok(mut f) = tempfile::NamedTempFile::new_in(&dir) {
                let _ = writeln!(f, "exit={}\n{}", status.code().unwrap_or(-1), log);
                let _ = f.persist(dir.join("last-dokan.log"));
            }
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
        Ok(if value("changes=").unwrap_or_default() > 0 {
            "Игра закрыта · изменения сохранены рядом с GVA".to_owned()
        } else {
            "Игра закрыта · временные файлы удалены".to_owned()
        })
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
    trial: Option<&crate::fps::Trial>,
) -> Result<String> {
    session(game, archive, exe, progress, trial, None)
}

/// Opt-in local QA. Uses the same verification, Steam swap, process detection,
/// ETW worker and rollback as the launcher. No access to other UI instances.
#[cfg(feature = "qa-steam")]
pub(crate) fn benchmark() -> Result<()> {
    let mut args = std::env::args_os().skip(2);
    let id = args
        .next()
        .and_then(|v| v.to_str()?.parse::<u32>().ok())
        .context("Steam app ID")?;
    let archive = PathBuf::from(args.next().context("External GVA")?);
    ensure!(
        args.next().is_none()
            && archive.is_absolute()
            && archive.is_file()
            && archive
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("gva")),
        "Expected an absolute local GVA"
    );
    let mut games = library::load()?;
    ensure!(
        games.len() == 1 && games[0].steam == Some(id),
        "Use a separate, single-game test profile"
    );
    let mut game = games.remove(0);
    game.refresh_guard();
    ensure!(
        game.link.is_none()
            && game.workshop_owner.is_none()
            && game.guard.is_none()
            && game.protection().is_none()
            && !crate::storage::exists(&game)
            && !game.changed()
            && !game.watch
            && game.first_measurement(true),
        "Not eligible for Steam test"
    );
    manifest(&game.root, id)?;
    let trial = crate::fps::Trial::new(&game);
    let msg = run(
        &game,
        &archive,
        None,
        &|line| println!("{line}"),
        Some(&trial),
    )?;
    println!("{msg}");
    let mut result = trial.result()?;
    result.trial_bytes = archive
        .metadata()?
        .len()
        .checked_add(gamevault::changes_bytes(&archive)?);
    game.after = Some(result);
    game.fps_attempted[1] = true;
    library::save(&library::home().join("games.json"), &vec![game])?;
    Ok(())
}
pub(crate) fn managed(
    game: &Game,
    archive: &Path,
    build: u64,
    progress: &dyn Fn(String),
    trial: Option<&crate::fps::Trial>,
) -> Result<String> {
    session(game, archive, None, progress, trial, Some(build))
}
fn session(
    game: &Game,
    archive: &Path,
    exe: Option<&Path>,
    progress: &dyn Fn(String),
    trial: Option<&crate::fps::Trial>,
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
    let original = build.is_none().then_some(root.as_path());
    progress("Подключаем GVA через Dokan…".into());
    let history = crate::ranges::session_path(game);
    let (mut provider, mount) = Provider::open(archive, original, &profile, history.is_some())?;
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
                    "За 2 минуты не удалось определить процесс игры Steam."
                );
                thread::sleep(Duration::from_secs(1));
            };
            let _capture = trial.map(|t| t.attach(&mount));
            progress(
                if trial.is_some() {
                    "Игра из GVA · замер после 15 с в фокусе"
                } else {
                    "Игра запущена из GVA · после выхода отключим архив"
                }
                .into(),
            );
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
        if let Err(game_error) = result {
            provider
                .finish()
                .with_context(|| format!("{game_error:#}"))?;
            return Err(game_error);
        }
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
        let _capture = trial.map(|t| t.attach(&mount));
        progress(
            if trial.is_some() {
                "Игра из GVA · замер после 15 с в фокусе"
            } else {
                "Игра запущена из GVA · дождитесь выхода"
            }
            .into(),
        );
        let status = child.wait()?;
        loop {
            thread::sleep(Duration::from_secs(3));
            if !library::running(&mount) {
                break;
            }
        }
        if !status.success() {
            provider
                .finish()
                .with_context(|| format!("Игра завершилась с кодом {status}"))?;
            bail!("Игра завершилась с кодом {status}")
        }
    }
    let mut msg = provider.finish()?;
    // A profile is a hint, never a reason to interrupt Steam restoration or
    // report a failed save. Do not mix in failed launches or updated builds.
    if let Some(path) = history {
        let report = provider._dir.path().join("ranges.json");
        if crate::ranges::session_path(game).as_ref() == Some(&path) {
            match crate::ranges::publish(&report, &path) {
                Ok(()) => msg.push_str(" · профиль чтения обновлён"),
                Err(_) => msg.push_str(" · профиль чтения не обновлён"),
            }
        }
    }
    Ok(msg)
}
#[cfg(test)]
#[path = "session_tests.rs"]
mod session_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "Uses Dokan and the built-in worker in an isolated folder"]
    fn stream_roundtrip() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().join("Test game");
        fs::create_dir(&root)?;
        let file = root.join("sample.pak");
        let archive = dir.path().join("scratch.gva");
        let seed = format!("{:?}", Instant::now()).into_bytes().repeat(10000);
        fs::write(&file, &seed)?;
        ensure!(
            crate::vault_command()?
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
pub(crate) fn cache_trial(shortcut: &Path, archive: &Path, report: &Path) -> Result<()> {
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
        "This test expects the supported launcher shortcut"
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
        "Close the launcher and game before starting"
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
    let (mut provider, mount) = Provider::start(archive, Some(root), &profile)?;
    writeln!(trace, "mount={}", mount.display())?;
    ensure!(
        !crate::resources::busy(l),
        "Application started while comparing. No swap."
    );
    let swap = Swap::attach(root, &mount)?;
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
    let status = crate::vault_command()?
        .creation_flags(CREATE_NO_WINDOW)
        .env("GAMEVAULT_DENSE", "1")
        .arg("pack")
        .arg(&cache)
        .arg(&arc)
        .status()?;
    ensure!(status.success(), "Pack test");
    let (mut provider, mount) = Provider::start(&arc, Some(&cache), &Default::default())?;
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
    ensure!(ok && log.contains("errors=0 cleaned=1"), "Save failed");
    ensure!(!mount.try_exists()?, "Volume still present");
    let (mut second, view) = Provider::start(&arc, Some(&cache), &Default::default())?;
    assert_eq!(fs::read(view.join("server/live.metadata"))?, b"new");
    assert_eq!(fs::read(view.join("server/update.resource"))?, b"patched");
    assert_eq!(fs::read(view.join("server/new.dat"))?, b"extra");
    assert_eq!(fs::read(view.join("server/main.resource"))?, data);
    second.finish()?;
    Ok(())
}
