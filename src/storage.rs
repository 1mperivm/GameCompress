//! Opt-in archive-only storage for Steam. Only dispose of handles to regular
//! files while locked and after an independent full readback of the new GVA.
use crate::{
    engine,
    library::{self, Game},
    play, protection,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io,
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};
use walkdir::WalkDir;
use windows_sys::Win32::{Storage::FileSystem::*, System::Threading::CREATE_NO_WINDOW};

#[derive(Serialize, Deserialize)]
struct Record {
    appid: u32,
    root: PathBuf,
    build: u64,
    hash: String,
    size: u64,
    original: u64,
    service: bool,
}

fn slot(g: &Game) -> Option<PathBuf> {
    let common = g.root.parent()?;
    let apps = common.parent()?;
    (common.ends_with("common") && apps.ends_with("steamapps")).then_some(())?;
    Some(apps.join(format!("GameCompress-{}", g.steam?)))
}
fn metadata(g: &Game) -> Result<PathBuf> {
    Ok(slot(g)
        .context("Нужна библиотека Steam")?
        .join("current.json"))
}
pub fn exists(g: &Game) -> bool {
    metadata(g).is_ok_and(|p| p.is_file())
}
pub fn updating(g: &Game) -> bool {
    load(g).is_ok_and(|r| r.service)
}
pub fn sizes(g: &Game) -> Option<(u64, u64)> {
    let r = load(g).ok()?;
    (!r.service && archive(g, &r).metadata().ok()?.len() == r.size).then_some((r.original, r.size))
}
pub(crate) fn plain(path: &Path) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0,
        "Ссылка или виртуальный путь · {}",
        path.display()
    );
    Ok(())
}
fn load(g: &Game) -> Result<Record> {
    let p = metadata(g)?;
    plain(p.parent().unwrap())?;
    plain(&p)?;
    let r: Record = serde_json::from_slice(&fs::read(&p)?)?;
    ensure!(
        Some(r.appid) == g.steam
            && r.root == g.root
            && r.hash.len() == 64
            && r.hash.bytes().all(|v| v.is_ascii_hexdigit()),
        "Карточка архива не соответствует игре"
    );
    Ok(r)
}
fn archive(g: &Game, r: &Record) -> PathBuf {
    slot(g).unwrap().join(format!("{}.gva", r.hash))
}
pub(crate) fn digest(f: &mut File) -> Result<String> {
    let mut hasher = blake3::Hasher::new();
    io::copy(f, &mut hasher)?;
    Ok(hasher.finalize().to_hex().to_string())
}
pub(crate) fn locked(p: &Path) -> Result<File> {
    plain(p)?;
    Ok(File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(p)?)
}
fn pin(g: &Game, r: &Record) -> Result<File> {
    let mut f = locked(&archive(g, r))?;
    ensure!(
        f.metadata()?.len() == r.size && digest(&mut f)? == r.hash,
        "Архив повреждён или заменён. Файлы оставлены на месте."
    );
    Ok(f)
}
pub(crate) fn vault(cmd: &str, src: &Path, dst: &Path, g: &Game) -> Result<()> {
    let mut c = Command::new(std::env::current_exe()?.with_file_name("GameVault.exe"));
    c.creation_flags(CREATE_NO_WINDOW)
        .arg(cmd)
        .arg(src)
        .args((cmd != "verify").then_some(dst))
        .env_remove("GAMEVAULT_DENSE")
        .env_remove("GAMEVAULT_HEAT")
        .env_remove("GAMEVAULT_COVERED");
    if cmd == "pack" {
        if g.dense {
            c.env("GAMEVAULT_DENSE", "1");
        }
        let heat = g.file("heat");
        if !g.dense && heat.is_file() {
            c.env("GAMEVAULT_HEAT", heat);
            if g.enough() {
                c.env("GAMEVAULT_COVERED", "1");
            }
        }
        let mut profile = crate::tuning::Profile::default();
        profile.frame_ms = crate::display::budget(g).0;
        if let Some(t) = &g.before {
            profile.mean_fps = t.avg;
            profile.frame_p99_ms = t.p99;
            profile.display_hz = t.screen.hz;
        }
        c.env("GAMEVAULT_PROFILE", serde_json::to_string(&profile)?);
    }
    let out = c.output()?;
    ensure!(
        out.status.success(),
        "GameVault · {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(())
}

fn inspect(g: &Game, need_ready: bool) -> Result<u32> {
    let id = g.steam.context("Нужна игра Steam")?;
    let dir = slot(g).context("Проверьте путь Steam")?;
    ensure!(
        g.root.is_absolute()
            && g.root
                .components()
                .all(|part| !matches!(part, std::path::Component::ParentDir)),
        "Некорректный путь"
    );
    for p in g.root.ancestors().skip(1) {
        plain(p)?;
    }
    if !dir.try_exists()? {
        fs::create_dir(&dir)?;
    }
    plain(&dir)?;
    if g.root.try_exists()? {
        plain(&g.root)?;
    }
    ensure!(
        !library::running(&g.root) && !protection::checker(),
        "Закройте игру и дождитесь завершения проверок"
    );
    if need_ready {
        ensure!(
            !dir.join("Retiring").try_exists()?,
            "Прервано освобождение места. Остатки сохранены в {}. Сначала восстановите папку.",
            dir.join("Retiring").display()
        );
        ensure!(
            g.guard.is_none()
                && g.protection().is_none()
                && protection::detected(g).is_none()
                && g.link.is_none()
                && g.workshop_owner.is_none()
                && !g.changed(),
            "Отключено для защищённой игры или активного сжатия Windows"
        );
    }
    Ok(id)
}
fn idle(g: &Game, id: u32) -> Result<()> {
    let apps = g.root.parent().unwrap().parent().unwrap();
    let text = fs::read_to_string(apps.join(format!("appmanifest_{id}.acf")))?;
    let get = |k: &str| text.lines().find_map(|s| library::field(s, k));
    ensure!(
        get("appid") == Some(id.to_string())
            && get("installdir").as_deref() == g.root.file_name().and_then(|n| n.to_str()),
        "Путь к игре изменился"
    );
    let state = get("StateFlags")
        .and_then(|v| v.parse::<u32>().ok())
        .context("Неизвестный статус Steam")?;
    ensure!(
        state & !(2 | 4 | 32 | 512) == 0
            && !apps.join("downloading").join(id.to_string()).try_exists()?,
        "Остановите загрузку и закройте Steam перед восстановлением"
    );
    Ok(())
}
fn ready(g: &Game, id: u32) -> Result<u64> {
    idle(g, id)?;
    play::manifest(&g.root, id)
}
pub(crate) fn dispose(f: &File) -> Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    if unsafe {
        SetFileInformationByHandle(
            f.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&info).cast(),
            size_of_val(&info) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
// Use a handle with DELETE rights and forbid concurrent writes, renames and
// replacement. Never recursively delete a directory, even after verification.
pub(crate) fn lock_file(path: &Path, base: &Path) -> Result<File> {
    let f = File::options()
        .access_mode(FILE_GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let h = f.as_raw_handle();
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    let mut name = vec![0u16; 32768];
    let mut streams = [0u64; 128];
    unsafe {
        ensure!(
            GetFileInformationByHandle(h, &mut i) != 0
                && i.nNumberOfLinks == 1
                && i.dwFileAttributes & !(FILE_ATTRIBUTE_NORMAL | FILE_ATTRIBUTE_ARCHIVE) == 0,
            "Особые атрибуты или жёсткая ссылка · {}",
            path.display()
        );
        let n = GetFinalPathNameByHandleW(h, name.as_mut_ptr(), name.len() as u32, 0) as usize;
        ensure!(
            n > 0
                && n < name.len()
                && Path::new(&String::from_utf16(&name[..n])?).starts_with(base),
            "Файл вышел за пределы папки"
        );
        ensure!(
            GetFileInformationByHandleEx(
                h,
                FileStreamInfo,
                streams.as_mut_ptr().cast(),
                size_of_val(&streams) as u32
            ) != 0,
            "Не удалось проверить потоки файла {}",
            path.display()
        );
        let stream = &*streams.as_ptr().cast::<FILE_STREAM_INFO>();
        ensure!(
            stream.NextEntryOffset == 0
                && stream.StreamNameLength == 14
                && std::slice::from_raw_parts(
                    streams
                        .as_ptr()
                        .cast::<u8>()
                        .add(std::mem::offset_of!(FILE_STREAM_INFO, StreamName))
                        .cast::<u16>(),
                    7
                ) == [58u16, 58, 36, 68, 65, 84, 65],
            "Найдены дополнительные потоки · {}",
            path.display()
        );
    }
    Ok(f)
}
fn forget_archive(g: &Game, r: &Record) -> Result<()> {
    let p = archive(g, r);
    let mut f = lock_file(&p, &slot(g).unwrap().canonicalize()?)?;
    ensure!(
        digest(&mut f)? == r.hash,
        "Предыдущий архив изменён, сохранён отдельно"
    );
    dispose(&f)
}
fn inventory(root: &Path) -> Result<(Vec<PathBuf>, Vec<PathBuf>, u64)> {
    plain(root)?;
    let (mut files, mut dirs, mut total) = (vec![], vec![], 0);
    for e in WalkDir::new(root).contents_first(true).follow_links(false) {
        let e = e?;
        let p = e.path();
        plain(p)?;
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        ensure!(
            protection::marker(&name).is_none()
                && !matches!(
                    name.as_str(),
                    "saves" | "save" | "saved" | "savegames" | "userdata" | "profiles"
                )
                && !name.ends_with(".sav")
                && !name.ends_with(".save"),
            "Античит или пользовательские сохранения в установке · {}",
            p.display()
        );
        if e.file_type().is_dir() {
            ensure!(
                fs::read_dir(p)?.next().is_some(),
                "GVA1 не хранит пустые папки · {}",
                p.display()
            );
            dirs.push(p.to_owned())
        } else {
            ensure!(e.file_type().is_file(), "Специальный файл");
            total += e.metadata()?.len();
            files.push(p.to_owned());
        }
    }
    ensure!(
        !files.is_empty() && files.len() <= 50000,
        "Нужно от 1 до 50 000 файлов для проверяемого переноса"
    );
    Ok((files, dirs, total))
}
fn check_stop(stop: &AtomicBool) -> Result<()> {
    ensure!(
        !stop.load(Ordering::Relaxed),
        "Операция отменена до изменения установки"
    );
    Ok(())
}

pub fn store(g: &Game, stop: &AtomicBool, progress: &dyn Fn(String)) -> Result<String> {
    let id = inspect(g, true)?;
    let dir = slot(g).unwrap();
    let build = ready(g, id)?;
    let old = if exists(g) {
        let r = load(g)?;
        ensure!(r.service, "Архив уже подключён к игре");
        Some(r)
    } else {
        None
    };
    let (source, _, original) = inventory(&g.root)?;
    let base = g.root.canonicalize()?;
    for p in &source {
        check_stop(stop)?;
        drop(
            lock_file(p, &base)
                .with_context(|| format!("Файл нельзя переместить · {}", p.display()))?,
        );
    }
    let work = tempfile::Builder::new()
        .prefix("Packing-")
        .tempdir_in(&dir)?;
    let tmp = work.path().join("new.gva");
    check_stop(stop)?;
    progress("Сжимаем файлы и проверяем каждый блок…".into());
    vault("pack", &g.root, &tmp, g)?;
    let size = tmp.metadata()?.len();
    ensure!(size < original, "Экономии нет, папка сохранена");
    let r = Record {
        appid: id,
        root: g.root.clone(),
        build,
        hash: digest(&mut locked(&tmp)?)?,
        size,
        original,
        service: false,
    };
    let path = archive(g, &r);
    check_stop(stop)?;
    progress("Проверяем соответствие архива установке Steam…".into());
    vault("compare-install", &tmp, &g.root, g)?;
    ensure!(
        ready(g, id)? == build && !library::running(&g.root),
        "Игра или версия изменились"
    );
    let published = !path.try_exists()?;
    if published {
        fs::hard_link(&tmp, &path)?;
        fs::remove_file(&tmp)?;
    }
    let _hold = pin(g, &r)?;
    vault("verify", &path, &g.root, g)?;
    let staging = dir.join("Retiring");
    ensure!(!staging.try_exists()?, "Осталась предыдущая операция");
    let note = dir.join("RECOVERY.txt");
    let mut recovery = tempfile::NamedTempFile::new_in(&dir)?;
    std::io::Write::write_all(&mut recovery,format!(
            "GameCompress Steam {id}\r\nGame: {}\r\nArchive: {}\r\nIf Retiring exists, preserve its files. If current.json is missing and Retiring is intact, move it back to the empty game path. Otherwise extract the verified archive to a NEW directory using GameVault.exe unpack and compare before merging. Never replace changed files.\r\n",
            g.root.display(),
            path.display()
        ).as_bytes())?;
    recovery.as_file().sync_all()?;
    recovery.persist(&note)?;
    check_stop(stop)?;
    fs::rename(&g.root, &staging)?;
    let staged = (|| -> Result<_> {
        fs::create_dir(&g.root)?;
        let (files, dirs, n) = inventory(&staging)?;
        ensure!(n == original, "Изменилась установка");
        let base = staging.canonicalize()?;
        let held = files
            .iter()
            .map(|p| {
                lock_file(p, &base).with_context(|| {
                    format!("Файл занят или имеет особые атрибуты · {}", p.display())
                })
            })
            .collect::<Result<Vec<_>>>()?;
        vault("compare-install", &path, &staging, g)?;
        check_stop(stop)?;
        ensure!(
            ready(g, id)? == build
                && !library::running(&g.root)
                && !library::running(&staging)
                && fs::read_dir(&g.root)?.next().is_none(),
            "Изменения во время упаковки"
        );
        library::save(&metadata(g)?, &r)?;
        Ok((held, dirs))
    })();
    let (held, dirs) = match staged {
        Ok(v) => v,
        Err(e) => {
            if g.root.try_exists()? {
                plain(&g.root)?;
                fs::remove_dir(&g.root).with_context(|| {
                    format!("Steam добавил файлы. Оригинал в {}", staging.display())
                })?;
            }
            fs::rename(&staging, &g.root)
                .with_context(|| format!("Верните папку {}", staging.display()))?;
            drop(_hold);
            if published {
                let _ = forget_archive(g, &r);
            }
            return Err(e);
        }
    };
    for file in held {
        dispose(&file).context("Архив готов, часть оригиналов сохранена в Retiring")?;
    }
    for d in dirs {
        fs::remove_dir(&d).with_context(|| format!("Остались новые файлы · {}", d.display()))?;
    }
    if let Some(prev) = old.filter(|o| o.hash != r.hash) {
        forget_archive(g, &prev)?;
    }
    Ok(format!(
        "Готово · {} → {} · запускайте игру через GameCompress",
        engine::bytes(original),
        engine::bytes(size)
    ))
}

pub fn start(g: &Game, progress: &dyn Fn(String)) -> Result<String> {
    let id = inspect(g, true)?;
    let r = load(g)?;
    ensure!(!r.service, "Игра распакована для обновления");
    ensure!(
        ready(g, id)? == r.build && fs::read_dir(&g.root)?.next().is_none(),
        "Сборка или содержимое папки изменились. Восстановите игру для Steam."
    );
    let _hold = pin(g, &r)?;
    play::managed(g, &archive(g, &r), r.build, progress)
}
pub fn restore(g: &Game, update: bool, stop: &AtomicBool) -> Result<String> {
    let id = inspect(g, false)?;
    idle(g, id)?;
    let mut r = load(g)?;
    ensure!(
        !r.service,
        "Игра уже восстановлена. После обновления можно упаковать её повторно."
    );
    let path = archive(g, &r);
    let hold = pin(g, &r)?;
    let dir = slot(g).unwrap();
    let scratch = tempfile::Builder::new()
        .prefix("Restore-")
        .tempdir_in(&dir)?;
    let new = scratch.path().join("install");
    check_stop(stop)?;
    vault("unpack", &path, &new, g)?;
    vault("compare-install", &path, &new, g)?;
    check_stop(stop)?;
    idle(g, id)?;
    ensure!(!library::running(&g.root), "Закройте игру");
    let mut preserved = None;
    if g.root.try_exists()? {
        plain(&g.root)?;
        let p = dir.join(format!(
            "Pending-{}",
            scratch.path().file_name().unwrap().to_string_lossy()
        ));
        ensure!(!p.try_exists()?, "Нельзя заменить предыдущую копию");
        fs::rename(&g.root, &p)?;
        if fs::remove_dir(&p).is_err() {
            preserved = Some(p);
        }
    }
    if let Err(e) = fs::rename(&new, &g.root) {
        if let Some(p) = &preserved {
            let _ = fs::rename(p, &g.root);
        } else {
            let _ = fs::create_dir(&g.root);
        }
        return Err(e.into());
    }
    r.service = true;
    library::save(&metadata(g)?, &r)?;
    drop(hold);
    let mut message = if update {
        "Папка восстановлена. Завершите обновление в Steam, закройте игру и нажмите «Сжать заново». Старый архив сохранён до проверки нового.".to_string()
    } else {
        vault("compare-install", &path, &g.root, g)?;
        forget_archive(g, &r)?;
        fs::remove_file(metadata(g)?)?;
        "Обычная установка восстановлена и проверена. Запуск доступен через Steam.".to_string()
    };
    if dir.join("Retiring").try_exists()? {
        message.push_str(&format!(
            "\nПроверьте также файлы прерванного переноса в {}",
            dir.join("Retiring").display()
        ));
    }
    if let Some(p) = preserved {
        message.push_str(&format!("\n\nНовые файлы сохранены отдельно в {}. Проверьте их перед запуском. Для завершения обновления запустите проверку целостности в Steam.",p.display()));
    }
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Result<(tempfile::TempDir, Game)> {
        let t = tempfile::tempdir()?;
        let root = t.path().join(r"steamapps\common\TestGame");
        fs::create_dir_all(root.join("Data"))?;
        fs::write(root.join("Data").join("resource.pak"), vec![34u8; 123456])?;
        fs::write(root.join("Empty.bin"), [])?;
        fs::write(root.join("Dummy.exe"), vec![17u8; 20202])?;
        let g = Game {
            root,
            steam: Some(12345),
            name: "TestGame".into(),
            dense: true,
            ..Default::default()
        };
        fake_version(&g, 1)?;
        Ok((t, g))
    }
    fn fake_version(g: &Game, version: u32) -> Result<()> {
        fs::write(
            g.root
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("appmanifest_12345.acf"),
            format!(
                "\"appid\" \"12345\"\n\"installdir\" \"TestGame\"\n\"StateFlags\" \"4\"\n\"buildid\" \"{version}\""
            ),
        )?;
        Ok(())
    }
    #[test]
    #[ignore = "Uses adjacent GameVault on a generated installation"]
    fn lifecycle() -> Result<()> {
        let (_t, g) = fixture()?;
        let stop = AtomicBool::new(false);
        let print = |s| println!("{s}");
        let msg = store(&g, &stop, &print)?;
        println!("{msg}");
        assert!(fs::read_dir(&g.root)?.next().is_none());
        let r = load(&g)?;
        let first = archive(&g, &r);
        assert!(first.is_file());
        fake_version(&g, 2)?;
        assert!(start(&g, &print).is_err());
        fake_version(&g, 1)?;
        fs::write(g.root.join("new.txt"), b"new data")?;
        assert!(start(&g, &print).is_err());
        println!("{}", restore(&g, true, &stop)?);
        assert!(updating(&g));
        assert!(
            WalkDir::new(slot(&g).unwrap())
                .into_iter()
                .flatten()
                .any(|e| e.file_name() == "new.txt" && fs::read(e.path()).unwrap() == b"new data")
        );
        assert_eq!(
            fs::read(g.root.join(r"Data\resource.pak"))?,
            vec![34u8; 123456]
        );
        fake_version(&g, 2)?;
        fs::write(g.root.join("Patch.dat"), vec![12u8; 50000])?;
        println!("{}", store(&g, &stop, &print)?);
        assert!(!first.exists());
        let r = load(&g)?;
        assert_eq!(r.build, 2);
        let second = archive(&g, &r);
        let bytes = fs::read(&second)?;
        fs::write(&second, b"Damaged")?;
        assert!(restore(&g, false, &stop).is_err());
        assert!(fs::read_dir(&g.root)?.next().is_none());
        fs::write(&second, bytes)?;
        println!("{}", restore(&g, false, &stop)?);
        assert_eq!(fs::read(g.root.join("Patch.dat"))?, vec![12u8; 50000]);
        assert!(!second.exists() && !exists(&g));
        Ok(())
    }
    #[test]
    #[ignore = "Requires adjacent GameVault"]
    fn no_data_loss() -> Result<()> {
        let (t, g) = fixture()?;
        let path = g.root.join("Dummy.exe");
        let alias = t.path().join("hardlink");
        fs::hard_link(&path, &alias)?;
        assert!(store(&g, &AtomicBool::new(false), &|_| {}).is_err());
        assert!(path.exists() && !exists(&g));
        fs::remove_file(alias)?;
        fs::write(g.root.join("Dummy.exe:test"), b"side")?;
        assert!(store(&g, &AtomicBool::new(false), &|_| {}).is_err());
        assert_eq!(fs::read(g.root.join("Dummy.exe:test"))?, b"side");
        assert!(!exists(&g));
        Ok(())
    }
}

#[cfg(test)]
#[test]
#[ignore = "Read-only comparison with user's own How to Fish archive, inside a scratch install"]
fn fish_copy() -> Result<()> {
    let t = tempfile::Builder::new()
        .prefix("GameCompress-Lab-")
        .tempdir()?;
    let root = t.path().join(r"steamapps\common\TestGame");
    fs::create_dir_all(root.parent().unwrap())?;
    let g = Game {
        root,
        steam: Some(12345),
        name: "TestGame".into(),
        dense: true,
        ..Default::default()
    };
    fs::write(
        t.path().join("steamapps").join("appmanifest_12345.acf"),
        "\"appid\" \"12345\"\n\"installdir\" \"TestGame\"\n\"StateFlags\" \"4\"\n\"buildid\" \"25604825\"",
    )?;
    let original = std::env::current_dir()?.join(r"archives\How-to-Fish-Dense.gva");
    vault("unpack", &original, &g.root, &g)?;
    let stop = AtomicBool::new(false);
    println!("{}", store(&g, &stop, &|s| println!("{s}"))?);
    let r = load(&g)?;
    println!(
        "files_left={} original={} archive={} hash={}",
        fs::read_dir(&g.root)?.count(),
        r.original,
        r.size,
        r.hash
    );
    assert_eq!(r.hash, digest(&mut locked(&original)?)?);
    assert!(fs::read_dir(&g.root)?.next().is_none());
    println!("{}", restore(&g, false, &stop)?);
    vault("compare-install", &original, &g.root, &g)?;
    Ok(())
}
#[cfg(test)]
#[test]
#[ignore = "Explicit Steam QA session only, requires an empty game path"]
fn steam_qa() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("GC_FISH_EMPTY_ROOT").context("No QA folder")?);
    let g = Game {
        root,
        steam: Some(4001890),
        name: "How to Fish".into(),
        dense: true,
        ..Default::default()
    };
    let p = std::env::current_dir()?.join(r"archives\How-to-Fish-Dense.gva");
    let mut pin = locked(&p)?;
    let hash = digest(&mut pin)?;
    ensure!(
        hash == std::env::var("GC_FISH_VERIFIED_HASH")?,
        "Unexpected archive"
    );
    ensure!(
        g.root.ends_with(r"steamapps\common\How to Fish")
            && fs::read_dir(&g.root)?.next().is_none(),
        "Expected empty folder"
    );
    println!(
        "empty Steam folder, archive={} hash={hash}",
        pin.metadata()?.len()
    );
    println!(
        "{}",
        play::managed(&g, &p, 25604825, &|msg| println!("{msg}"))?
    );
    ensure!(
        fs::read_dir(&g.root)?.next().is_none(),
        "Unexpected Steam changes"
    );
    Ok(())
}
