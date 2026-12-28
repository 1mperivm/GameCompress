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
    io::{self, Read, Seek, SeekFrom},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
        process::CommandExt,
    },
    path::{Path, PathBuf},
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    index_hash: Option<String>,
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
    let path = archive(g, &r);
    if r.service || path.metadata().ok()?.len() != r.size {
        return None;
    }
    let changes = gamevault::changes_bytes(&path).ok()?;
    Some((r.original, r.size.checked_add(changes)?))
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
fn require_unused_changes_path(archive: &Path) -> Result<()> {
    let changes = archive.with_extension("gva.changes");
    // A previous restore can leave a backup even after the GVA was removed.
    // Reject every existing entry, including a dangling link.
    match changes.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("Проверьте доступ к {}", changes.display())),
        Ok(_) => anyhow::bail!(
            "Для этой версии игры уже есть резервная копия изменений в {}. Чтобы старые сохранения не применились повторно, переместите копию в другое место и повторите упаковку.",
            changes.display()
        ),
    }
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

// GVA1 stores [index][BLAKE3(index)][little-endian index length]. Stream the
// bounded index so launching the game never needs a second copy in memory.
fn checked_index_hash(f: &mut File) -> Result<String> {
    const INDEX_LIMIT: u64 = 256 * 1024 * 1024;
    f.rewind()?;
    let mut magic = [0; 4];
    f.read_exact(&mut magic)?;
    ensure!(&magic == b"GVA1", "Неизвестный формат архива");
    let end = f.seek(SeekFrom::End(-40))?;
    let mut stored = [0; 32];
    let mut len = [0; 8];
    f.read_exact(&mut stored)?;
    f.read_exact(&mut len)?;
    let len = u64::from_le_bytes(len);
    ensure!(
        len <= INDEX_LIMIT && len + 4 <= end,
        "Некорректная длина индекса GVA"
    );
    f.seek(SeekFrom::Start(end - len))?;
    let mut hasher = blake3::Hasher::new();
    let count = io::copy(&mut f.take(len), &mut hasher)?;
    let computed = hasher.finalize();
    ensure!(
        count == len && computed.as_bytes() == &stored,
        "Повреждён индекс GVA"
    );
    Ok(computed.to_hex().to_string())
}

// Only for play. The reader verifies each decoded block against the index.
// Publication, restoration and removal still require full-archive verification.
fn pin_for_play(g: &Game, r: &Record) -> Result<File> {
    let Some(expected) = &r.index_hash else {
        return pin(g, r);
    };
    let mut f = locked(&archive(g, r))?;
    ensure!(
        f.metadata()?.len() == r.size && checked_index_hash(&mut f)? == *expected,
        "Размер или индекс архива изменился. Файлы оставлены на месте."
    );
    Ok(f)
}

pub(crate) fn vault(cmd: &str, src: &Path, dst: &Path, g: &Game) -> Result<()> {
    let mut c = crate::vault_command()?;
    c.creation_flags(CREATE_NO_WINDOW)
        .arg(cmd)
        .arg(src)
        .args((cmd != "verify").then_some(dst))
        .env_remove("GAMEVAULT_DENSE")
        .env_remove("GAMEVAULT_HEAT")
        .env_remove("GAMEVAULT_COVERED");
    if cmd == "pack" {
        crate::ranges::Packing::for_game(g).configure(&mut c)?;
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
fn file_id(f: &File) -> Result<(u64, [u8; 16])> {
    let mut id = FILE_ID_INFO::default();
    if unsafe {
        GetFileInformationByHandleEx(
            f.as_raw_handle(),
            FileIdInfo,
            std::ptr::from_mut(&mut id).cast(),
            size_of_val(&id) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok((id.VolumeSerialNumber, id.FileId.Identifier))
}
fn forget_archive(g: &Game, r: &Record, created: Option<&File>) -> Result<()> {
    let p = archive(g, r);
    let mut f = lock_file(&p, &slot(g).unwrap().canonicalize()?)?;
    if let Some(source) = created {
        ensure!(file_id(source)? == file_id(&f)?, "Файл архива заменён");
    }
    ensure!(
        digest(&mut f)? == r.hash,
        "Архив изменён, сохранён отдельно"
    );
    dispose(&f)
}

// Only roll back a new publication while the original installation is intact.
// The open source handle keeps the file ID alive even if the name is reused.
fn rollback_publication(
    g: &Game,
    r: &Record,
    created: Option<File>,
    error: anyhow::Error,
) -> anyhow::Error {
    if let Some(source) = created
        && let Err(cleanup) = forget_archive(g, r, Some(&source))
    {
        return error.context(format!(
            "Не удалось убрать новый архив. Проверьте {} · {cleanup:#}",
            archive(g, r).display()
        ));
    }
    error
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

fn publish_and_stage(
    g: &Game,
    r: &Record,
    tmp: &Path,
    staging: &Path,
    stop: &AtomicBool,
    verify: impl FnOnce(&Path) -> Result<()>,
) -> Result<(File, Option<File>)> {
    let path = archive(g, r);
    require_unused_changes_path(&path)?;
    let created = if path.try_exists()? {
        None
    } else {
        // Same-volume move without overwriting an archive published concurrently.
        // File::open shares DELETE on Windows, so the handle survives the move.
        let source = File::open(tmp)?;
        tempfile::TempPath::try_from_path(tmp)?.persist_noclobber(&path)?;
        Some(source)
    };
    let prepared = (|| -> Result<File> {
        let hold = pin(g, r)?;
        verify(&path)?;
        require_unused_changes_path(&path)?;
        ensure!(!staging.try_exists()?, "Осталась предыдущая операция");
        check_stop(stop)?;
        let dir = slot(g).unwrap();
        let note = dir.join("RECOVERY.txt");
        let mut recovery = tempfile::NamedTempFile::new_in(&dir)?;
        let instructions = format!(
            "GameCompress Steam {}\r\nGame: {}\r\nArchive: {}\r\nChanges: {}\r\n\
             If Retiring exists, preserve its files. If current.json is missing and Retiring is intact, move it back to the empty game path.\r\n\
             Otherwise keep the changes folder next to the verified archive and extract both to a NEW directory.\r\n\
             GameCompress.exe --vault unpack-game \"{}\" NEW_DIRECTORY\r\n\
             Compare before merging. Never replace changed files.\r\n",
            r.appid,
            g.root.display(),
            path.display(),
            path.with_extension("gva.changes").display(),
            path.display()
        );
        std::io::Write::write_all(&mut recovery, instructions.as_bytes())?;
        recovery.as_file().sync_all()?;
        recovery.persist(&note)?;
        check_stop(stop)?;
        // No fallible work after this rename until the caller owns recovery.
        fs::rename(&g.root, staging)?;
        Ok(hold)
    })();
    match prepared {
        Ok(hold) => Ok((hold, created)),
        Err(e) => Err(rollback_publication(g, r, created, e)),
    }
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
    let mut r = Record {
        appid: id,
        root: g.root.clone(),
        build,
        hash: digest(&mut locked(&tmp)?)?,
        index_hash: None,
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
    let staging = dir.join("Retiring");
    let (mut hold, created) = publish_and_stage(g, &r, &tmp, &staging, stop, |archive| {
        vault("verify", archive, &g.root, g)
    })?;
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
        r.index_hash = Some(checked_index_hash(&mut hold)?);
        check_stop(stop)?;
        ensure!(
            ready(g, id)? == build
                && !library::running(&g.root)
                && !library::running(&staging)
                && fs::read_dir(&g.root)?.next().is_none(),
            "Изменения во время упаковки"
        );
        require_unused_changes_path(&path)?;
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
            drop(hold);
            return Err(rollback_publication(g, &r, created, e));
        }
    };
    for file in held {
        dispose(&file).context("Архив готов, часть оригиналов сохранена в Retiring")?;
    }
    for d in dirs {
        fs::remove_dir(&d).with_context(|| format!("Остались новые файлы · {}", d.display()))?;
    }
    if let Some(prev) = old.filter(|o| o.hash != r.hash) {
        forget_archive(g, &prev, None)?;
    }
    Ok(format!(
        "Готово · {} → {} · запускайте игру через GameCompress",
        engine::bytes(original),
        engine::bytes(size)
    ))
}

pub fn start(
    g: &Game,
    progress: &dyn Fn(String),
    trial: Option<&crate::fps::Trial>,
) -> Result<String> {
    let id = inspect(g, true)?;
    let r = load(g)?;
    ensure!(!r.service, "Игра распакована для обновления");
    ensure!(
        ready(g, id)? == r.build && fs::read_dir(&g.root)?.next().is_none(),
        "Сборка или содержимое папки изменились. Восстановите игру для Steam."
    );
    let _hold = pin_for_play(g, &r)?;
    play::managed(g, &archive(g, &r), r.build, progress, trial)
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
    let pending = path.with_extension("gva.changes").join("pending.txt");
    ensure!(
        !pending.try_exists()?,
        "Не завершено сохранение изменений. Проверьте рабочую папку из файла {}",
        pending.display()
    );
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
    let changes = path.with_extension("gva.changes");
    let restored_changes = gamevault::restore_changes(&path, &new).with_context(|| {
        format!(
            "Не удалось восстановить изменения игры из {}. Исходная установка сохранена.",
            changes.display()
        )
    })?;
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
        if restored_changes {
            gamevault::verify_changes(&path, &g.root).with_context(|| {
                format!(
                    "Проверка восстановленной игры не завершена. Папка игры и архив сохранены. Резервная копия изменений в {}",
                    changes.display()
                )
            })?;
        } else {
            vault("compare-install", &path, &g.root, g)?;
        }
        forget_archive(g, &r, None)?;
        fs::remove_file(metadata(g)?)?;
        "Обычная установка восстановлена и проверена. Запуск доступен через Steam.".to_string()
    };
    if restored_changes {
        message.push_str(&format!(
            "\n\nИзменения игры восстановлены. Резервная копия сохранена в {}",
            changes.display()
        ));
    }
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
    fn pending(g: &Game) -> Result<(Record, PathBuf, PathBuf)> {
        let dir = slot(g).unwrap();
        let tmp = dir.join(r"Packing-test\new.gva");
        fs::create_dir_all(tmp.parent().unwrap())?;
        fs::write(&tmp, b"test archive")?;
        let r = Record {
            appid: g.steam.unwrap(),
            root: g.root.clone(),
            build: 1,
            hash: digest(&mut locked(&tmp)?)?,
            index_hash: None,
            size: tmp.metadata()?.len(),
            original: 123456,
            service: false,
        };
        Ok((r, tmp, dir.join("Retiring")))
    }

    fn indexed_archive(g: &Game) -> Result<(Record, PathBuf, Vec<u8>)> {
        let (mut r, _, _) = pending(g)?;
        // A single uncompressed byte in file "a".
        let mut bytes = b"GVA1x".to_vec();
        let mut index = 1u32.to_le_bytes().to_vec();
        index.push(b'a');
        index.extend(1u64.to_le_bytes());
        index.extend(4u64.to_le_bytes());
        index.extend(1u32.to_le_bytes());
        index.extend(1u32.to_le_bytes());
        index.push(255);
        index.extend(blake3::hash(b"x").as_bytes());
        let digest = blake3::hash(&index);
        bytes.extend_from_slice(&index);
        bytes.extend(digest.as_bytes());
        bytes.extend((index.len() as u64).to_le_bytes());
        r.hash = blake3::hash(&bytes).to_hex().to_string();
        r.index_hash = Some(digest.to_hex().to_string());
        r.size = bytes.len() as u64;
        let path = archive(g, &r);
        fs::write(&path, &bytes)?;
        Ok((r, path, bytes))
    }

    #[test]
    fn only_play_defers_payload_checks_and_legacy_records_use_full_hash() -> Result<()> {
        let (_t, g) = fixture()?;
        let (mut r, path, mut bytes) = indexed_archive(&g)?;
        let hold = pin_for_play(&g, &r)?;
        assert!(File::options().write(true).open(&path).is_err());
        drop(hold);
        bytes[4] = b'y';
        fs::write(&path, bytes)?;
        // The block reader checks this byte on demand. Destructive operations
        // and legacy metadata must still require the whole archive to match.
        drop(pin_for_play(&g, &r)?);
        assert!(pin(&g, &r).is_err());
        assert!(forget_archive(&g, &r, None).is_err() && path.is_file());
        r.index_hash = None;
        library::save(&metadata(&g)?, &r)?;
        let legacy = load(&g)?;
        assert!(legacy.index_hash.is_none());
        assert!(pin_for_play(&g, &legacy).is_err());
        Ok(())
    }

    #[test]
    fn play_rejects_changed_index_footer_header_or_length() -> Result<()> {
        let (_t, g) = fixture()?;
        let (r, path, bytes) = indexed_archive(&g)?;
        let footer = bytes.len() - 40;
        for offset in [0, 9, footer] {
            let mut changed = bytes.clone();
            changed[offset] ^= 1;
            fs::write(&path, changed)?;
            assert!(pin_for_play(&g, &r).is_err());
        }
        for len in [footer as u64, 256 * 1024 * 1024 + 1, u64::MAX] {
            let mut changed = bytes.clone();
            changed[footer + 32..].copy_from_slice(&len.to_le_bytes());
            fs::write(&path, changed)?;
            assert!(pin_for_play(&g, &r).is_err());
        }
        fs::write(&path, &bytes[..bytes.len() - 1])?;
        assert!(pin_for_play(&g, &r).is_err());
        Ok(())
    }

    #[test]
    fn play_compares_recalculated_index_with_saved_record() -> Result<()> {
        let (_t, g) = fixture()?;
        let (r, path, mut bytes) = indexed_archive(&g)?;
        let footer = bytes.len() - 40;
        bytes[9] = b'b';
        let new_digest = blake3::hash(&bytes[5..footer]);
        bytes[footer..footer + 32].copy_from_slice(new_digest.as_bytes());
        fs::write(&path, bytes)?;
        assert!(pin_for_play(&g, &r).is_err());
        Ok(())
    }

    #[test]
    fn sizes_include_saved_changes_only_for_active_archive() -> Result<()> {
        let (_t, g) = fixture()?;
        let (mut r, tmp, _) = pending(&g)?;
        let path = archive(&g, &r);
        fs::copy(tmp, &path)?;
        library::save(&metadata(&g)?, &r)?;
        assert_eq!(sizes(&g), Some((r.original, r.size)));
        let changes = path.with_extension("gva.changes");
        fs::create_dir(&changes)?;
        fs::write(changes.join("session.gva"), b"changes")?;
        assert_eq!(sizes(&g), Some((r.original, r.size + 7)));
        r.service = true;
        library::save(&metadata(&g)?, &r)?;
        assert_eq!(sizes(&g), None);
        Ok(())
    }
    #[test]
    fn old_changes_block_repacking_even_without_the_original_archive() -> Result<()> {
        for existing in [false, true] {
            let (_t, g) = fixture()?;
            let (r, tmp, staging) = pending(&g)?;
            let path = archive(&g, &r);
            if existing {
                fs::copy(&tmp, &path)?;
            }
            let changes = path.with_extension("gva.changes");
            fs::create_dir(&changes)?;
            let session = changes.join("session.gva");
            fs::write(&session, b"saved progress")?;
            let stop = AtomicBool::new(false);
            let err = publish_and_stage(&g, &r, &tmp, &staging, &stop, |_| {
                panic!("unexpected publication")
            })
            .unwrap_err();
            assert!(err.to_string().contains("gva.changes"), "{err:#}");
            assert_eq!(fs::read(session)?, b"saved progress");
            assert_eq!(path.try_exists()?, existing);
            assert!(tmp.is_file() && g.root.join("Dummy.exe").is_file() && !staging.exists());
        }
        Ok(())
    }
    #[test]
    fn changes_arriving_during_verify_survive_rollback() -> Result<()> {
        let (_t, g) = fixture()?;
        let (r, tmp, staging) = pending(&g)?;
        let path = archive(&g, &r);
        let changes = path.with_extension("gva.changes");
        let stop = AtomicBool::new(false);
        let err = publish_and_stage(&g, &r, &tmp, &staging, &stop, |_| {
            fs::create_dir(&changes)?;
            fs::write(changes.join("session.gva"), b"saved progress")?;
            Ok(())
        })
        .unwrap_err();
        assert!(err.to_string().contains("gva.changes"), "{err:#}");
        assert_eq!(fs::read(changes.join("session.gva"))?, b"saved progress");
        assert!(!path.try_exists()? && g.root.join("Dummy.exe").is_file() && !staging.exists());
        Ok(())
    }
    #[test]
    fn cancel_during_verify_removes_only_new_publication() -> Result<()> {
        for existing in [false, true] {
            let (_t, g) = fixture()?;
            let (r, tmp, staging) = pending(&g)?;
            let path = archive(&g, &r);
            let note = slot(&g).unwrap().join("RECOVERY.txt");
            fs::write(&note, b"previous instruction")?;
            if existing {
                fs::copy(&tmp, &path)?;
            }
            let stop = AtomicBool::new(false);
            let err = publish_and_stage(&g, &r, &tmp, &staging, &stop, |p| {
                assert_eq!(fs::read(p)?, b"test archive");
                stop.store(true, Ordering::Relaxed);
                Ok(())
            })
            .unwrap_err();
            assert!(err.to_string().contains("Операция отменена"), "{err:#}");
            assert_eq!(fs::read(note)?, b"previous instruction");
            assert_eq!(path.try_exists()?, existing);
            if existing {
                assert_eq!(fs::read(path)?, b"test archive");
            }
            assert!(g.root.join("Dummy.exe").is_file() && !staging.exists() && !exists(&g));
        }
        Ok(())
    }
    #[test]
    fn verify_error_removes_new_publication() -> Result<()> {
        let (_t, g) = fixture()?;
        let (r, tmp, staging) = pending(&g)?;
        let stop = AtomicBool::new(false);
        let err = publish_and_stage(&g, &r, &tmp, &staging, &stop, |_| {
            anyhow::bail!("verification failed")
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "verification failed");
        assert!(!archive(&g, &r).try_exists()?);
        assert!(g.root.join("Dummy.exe").is_file() && !staging.exists());
        Ok(())
    }
    #[test]
    fn failed_install_rename_removes_new_publication() -> Result<()> {
        let (_t, g) = fixture()?;
        let (r, tmp, staging) = pending(&g)?;
        // The destination parent does not exist, so only the final rename fails.
        let missing = staging.join("child");
        let stop = AtomicBool::new(false);
        let err = publish_and_stage(&g, &r, &tmp, &missing, &stop, |_| Ok(())).unwrap_err();
        assert_eq!(
            err.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::NotFound)
        );
        assert!(!archive(&g, &r).try_exists()?);
        assert!(g.root.join("Dummy.exe").is_file() && !staging.exists());
        Ok(())
    }
    #[test]
    fn rollback_preserves_replaced_or_modified_archive() -> Result<()> {
        for replace in [false, true] {
            let (_t, g) = fixture()?;
            let (r, tmp, staging) = pending(&g)?;
            let stop = AtomicBool::new(false);
            let (hold, created) = publish_and_stage(&g, &r, &tmp, &staging, &stop, |_| Ok(()))?;
            fs::rename(&staging, &g.root)?;
            drop(hold);
            let path = archive(&g, &r);
            let expected = if replace {
                // A distinct file can have exactly the same digest.
                fs::rename(&path, &tmp)?;
                b"test archive"
            } else {
                b"edited bytes"
            };
            fs::write(&path, expected)?;
            let err = rollback_publication(&g, &r, created, anyhow::anyhow!("cancelled"));
            assert!(err.to_string().contains("Не удалось убрать"), "{err:#}");
            assert_eq!(fs::read(&path)?, expected);
            assert!(g.root.join("Dummy.exe").is_file());
        }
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
        assert!(r.index_hash.is_some());
        drop(pin_for_play(&g, &r)?);
        fake_version(&g, 2)?;
        assert!(start(&g, &print, None).is_err());
        fake_version(&g, 1)?;
        fs::write(g.root.join("new.txt"), b"new data")?;
        assert!(start(&g, &print, None).is_err());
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
        play::managed(&g, &p, 25604825, &|msg| println!("{msg}"), None)?
    );
    ensure!(
        fs::read_dir(&g.root)?.next().is_none(),
        "Unexpected Steam changes"
    );
    Ok(())
}
