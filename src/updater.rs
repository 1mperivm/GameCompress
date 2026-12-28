//! Manual GitHub release checks. Neither entry point registers a timer or
//! launches downloaded code. Only a verified installer gets an .exe name.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    ffi::OsString,
    fs,
    io::Write,
    os::windows::{ffi::OsStringExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};
use windows_sys::Win32::System::{
    SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW,
};

const CURRENT: &str = env!("CARGO_PKG_VERSION");
const PROJECT_URL: &str = env!("CARGO_PKG_REPOSITORY");
const RELEASES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases");
pub(super) const DOKAN_RELEASES: &str = "https://github.com/dokan-dev/dokany/releases";
const INSTALLER: &str = "GameCompress-Setup.exe";
const MAX_BYTES: u64 = 512 * 1024 * 1024;
const PART: &str = "installer.part";

#[derive(Deserialize)]
pub(super) struct Release {
    pub tag_name: String,
    pub html_url: String,
    pub draft: bool,
    pub prerelease: bool,
    pub assets: Vec<Asset>,
}

#[derive(Deserialize)]
pub(super) struct Asset {
    pub name: String,
    pub state: String,
    pub browser_download_url: String,
    pub size: u64,
    pub digest: Option<String>,
}

struct Update {
    tag: String,
    size: u64,
    sha256: String,
}

// Only canonical numeric stable tags are admitted, with an optional "v".
pub(super) fn version<const N: usize>(text: &str) -> Option<[u64; N]> {
    let mut parts = text.strip_prefix('v').unwrap_or(text).split('.');
    let mut out = [0; N];
    for number in &mut out {
        let part = parts.next()?;
        if part.is_empty()
            || (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

fn select(json: &[u8], current: &str) -> Result<Option<Update>> {
    let release: Release = serde_json::from_slice(json)
        .context("GitHub вернул некорректное описание релиза GameCompress")?;
    let tag = release.tag_name;
    ensure!(
        !release.draft && !release.prerelease,
        "Обновление доступно только для стабильных релизов"
    );
    let target = version::<3>(&tag).context("Не удалось проверить версию релиза GameCompress")?;
    ensure!(
        release.html_url == format!("{RELEASES}/tag/{tag}"),
        "Релиз не принадлежит репозиторию GameCompress"
    );
    let local = current.split('+').next().unwrap_or(current);
    let (base, prerelease) = local
        .split_once('-')
        .map_or((local, false), |(v, _)| (v, true));
    let installed = version::<3>(base).context("Не удалось проверить версию лаунчера")?;
    if target < installed || (target == installed && !prerelease) {
        return Ok(None);
    }

    let mut files = release.assets.into_iter().filter(|a| a.name == INSTALLER);
    let file = files
        .next()
        .context("В новом релизе нет GameCompress-Setup.exe")?;
    ensure!(
        files.next().is_none()
            && file.state == "uploaded"
            && file.browser_download_url == format!("{RELEASES}/download/{tag}/{INSTALLER}")
            && (1..=MAX_BYTES).contains(&file.size),
        "Не удалось подтвердить адрес или размер установщика GameCompress"
    );
    let hash = file
        .digest
        .as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .context("В GitHub отсутствует корректная сумма SHA-256 установщика")?;
    Ok(Some(Update {
        tag,
        size: file.size,
        sha256: hash.to_owned(),
    }))
}

// The command text is constant. The only remote value used to construct
// a URL is a previously validated numeric tag, passed as data. Never follow
// a redirect on the API call. Only GitHub's HTTPS release CDN is accepted.
const FETCH: &str = r#"
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Net.Http
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$download = $env:GC_MODE -eq 'asset'
$repo = $env:GC_REPOSITORY
$fileName = 'GameCompress-Setup.exe'
if ($env:GC_PROJECT -eq 'dokan') {
    $repo = 'dokan-dev/dokany'
    $fileName = 'Dokan_x64.msi'
}
$uri = [Uri]('https://api.github.com/repos/' + $repo + '/releases/latest')
$limit = 2MB
if ($download) {
    $uri = [Uri]('https://github.com/' + $repo + '/releases/download/' + $env:GC_TAG + '/' + $fileName)
    $exact = [long]$env:GC_BYTES
    $limit = if ($exact -eq 0) { 128MB } else { $exact }
}
$handler = [Net.Http.HttpClientHandler]::new()
$handler.AllowAutoRedirect = $false
$handler.UseCookies = $false
$client = [Net.Http.HttpClient]::new($handler)
$client.Timeout = [TimeSpan]::FromSeconds(20)
$client.DefaultRequestHeaders.UserAgent.ParseAdd('GameCompress-Updater')
if (!$download) { $client.DefaultRequestHeaders.Accept.ParseAdd('application/vnd.github+json') }
$clock = [Diagnostics.Stopwatch]::StartNew()
try {
    for ($hop = 0; $hop -le 1; $hop++) {
        $response = $client.GetAsync($uri, [Net.Http.HttpCompletionOption]::ResponseHeadersRead).GetAwaiter().GetResult()
        $status = [int]$response.StatusCode
        if ($status -eq 200) { break }
        if ($status -eq 404) { exit 44 }
        if ($status -in 403,429) { exit 43 }
        if (!$download -or $hop -ne 0 -or $status -notin 301,302,303,307,308) { exit 45 }
        $uri = $response.Headers.Location
        $response.Dispose()
        if (!$uri.IsAbsoluteUri -or $uri.Scheme -ne 'https' -or !$uri.IsDefaultPort -or $uri.UserInfo -or
            $uri.Host -notin 'release-assets.githubusercontent.com','objects.githubusercontent.com','github-releases.githubusercontent.com') { exit 45 }
    }
    if ($response.Content.Headers.ContentLength -gt $limit) { exit 46 }
    $inputStream = $response.Content.ReadAsStreamAsync().GetAwaiter().GetResult()
    if ($download) {
        $sink = [IO.File]::Open($env:GC_PART, [IO.FileMode]::CreateNew, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    } else {
        $sink = [Console]::OpenStandardOutput()
    }
    $buffer = [byte[]]::new(65536)
    $received = 0L
    while ($true) {
        $read = $inputStream.ReadAsync($buffer, 0, $buffer.Length)
        if (!$read.Wait(20000) -or $clock.Elapsed.TotalSeconds -gt 300) { exit 47 }
        $n = $read.Result
        if ($n -eq 0) { break }
        $received += $n
        if ($received -gt $limit) { exit 46 }
        $sink.Write($buffer, 0, $n)
    }
    $sink.Flush()
    if ($download) {
        if ($received -eq 0 -or ($exact -gt 0 -and $received -ne $exact)) { exit 46 }
        $sink.Position = 0
        $sha = [Security.Cryptography.SHA256]::Create()
        [Console]::Write([BitConverter]::ToString($sha.ComputeHash($sink)).Replace('-',''))
    }
} finally {
    if ($sha) { $sha.Dispose() }
    if ($sink) { $sink.Dispose() }
    if ($response) { $response.Dispose() }
    $client.Dispose()
}
"#;

pub(super) fn system_dir() -> Result<PathBuf> {
    let mut buf = [0u16; 1024];
    // SAFETY: the writable buffer has space for the advertised UTF-16 units.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    ensure!(n > 0 && n < buf.len(), "Не найдена системная папка Windows");
    Ok(PathBuf::from(OsString::from_wide(&buf[..n])))
}

pub(super) fn powershell(script: &'static str) -> Result<Command> {
    let system = system_dir()?;
    let ps = system.join(r"WindowsPowerShell\v1.0");
    let mut cmd = Command::new(ps.join("powershell.exe"));
    cmd.current_dir(&system)
        .creation_flags(CREATE_NO_WINDOW)
        .env("PSModulePath", ps.join("Modules"))
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-NoLogo",
            "-Command",
            script,
        ]);
    Ok(cmd)
}

enum Project {
    Launcher,
    Dokan,
}

fn fetch(project: Project, asset: Option<(&str, u64, &Path)>) -> Result<Vec<u8>> {
    let mut cmd = powershell(FETCH)?;
    let name = match project {
        Project::Launcher => "GameCompress",
        Project::Dokan => "Dokan",
    };
    let repository = PROJECT_URL
        .strip_prefix("https://github.com/")
        .context("Ожидался адрес репозитория GitHub")?;
    cmd.env("GC_PROJECT", name).env("GC_REPOSITORY", repository);
    if let Some((tag, size, part)) = asset {
        cmd.env("GC_MODE", "asset")
            .env("GC_TAG", tag)
            .env("GC_BYTES", size.to_string())
            .env("GC_PART", part);
    } else {
        cmd.env("GC_MODE", "metadata");
    }
    let out = cmd
        .output()
        .context("Не удалось запустить системный PowerShell")?;
    match out.status.code() {
        Some(0) => Ok(out.stdout),
        Some(43) => bail!("GitHub ограничил запросы. Повторите проверку позже"),
        Some(44) if asset.is_none() => {
            bail!("На GitHub не найден открытый стабильный релиз {name}")
        }
        Some(44) => bail!("Установщик больше не доступен в релизе GitHub"),
        Some(45) => bail!("GitHub вернул неожиданный ответ или адрес загрузки"),
        Some(46) => bail!("Размер ответа GitHub не прошёл проверку"),
        Some(47) => bail!("Время ожидания ответа GitHub истекло"),
        _ => bail!(
            "Не удалось получить данные {name} с GitHub. Проверьте подключение и доступ к локальной папке"
        ),
    }
}

fn latest() -> Result<Option<Update>> {
    select(&fetch(Project::Launcher, None)?, CURRENT)
}

pub(super) fn dokan_release() -> Result<Release> {
    serde_json::from_slice(&fetch(Project::Dokan, None)?)
        .context("GitHub вернул некорректное описание релиза Dokan")
}

pub(super) fn download_msi(tag: &str, size: u64, path: &Path) -> Result<Vec<u8>> {
    ensure!(
        version::<4>(tag).is_some_and(|v| v[0] == 2),
        "Неподдерживаемая версия Dokan"
    );
    fetch(Project::Dokan, Some((tag, size, path)))
}

fn no_update() -> String {
    format!("GameCompress {CURRENT}. На GitHub нет более новой стабильной версии.")
}

pub fn check_launcher() -> Result<String> {
    let Some(update) = latest()? else {
        return Ok(no_update());
    };
    Ok(format!(
        "Установлена версия {CURRENT}. Доступна GameCompress {} ({:.1} МиБ).",
        update.tag,
        update.size as f64 / 1048576.
    ))
}

fn publish(dir: &Path, update: &Update, actual: &[u8]) -> Result<()> {
    let part = dir.join(PART);
    ensure!(
        actual.eq_ignore_ascii_case(update.sha256.as_bytes())
            && part.symlink_metadata()?.is_file()
            && part.metadata()?.len() == update.size,
        "SHA-256 или размер не совпадает с GitHub. Установщик отклонён"
    );
    // Preserve Windows' Internet zone for the later manual installation.
    fs::File::create_new(dir.join("installer.part:Zone.Identifier"))
        .and_then(|mut f| f.write_all(b"[ZoneTransfer]\r\nZoneId=3\r\n"))
        .context("Не удалось сохранить метку загрузки из Интернета")?;
    tempfile::TempPath::try_from_path(part)?
        .persist_noclobber(dir.join(INSTALLER))
        .context("Не удалось сохранить установщик без замены существующего файла")?;
    Ok(())
}

pub fn update_launcher() -> Result<String> {
    // Always check again on the download button. Do not rely on cached UI state.
    let Some(update) = latest()? else {
        return Ok(no_update());
    };
    let root = PathBuf::from(
        std::env::var_os("LOCALAPPDATA").context("Не найдена локальная папка пользователя")?,
    );
    ensure!(
        root.is_absolute(),
        "Не удалось определить путь для загрузки"
    );
    let base = root.join(r"GameCompress\Updates");
    fs::create_dir_all(&base).context("Не удалось создать папку обновлений")?;
    let staging = tempfile::Builder::new()
        .prefix(&format!("{}-", update.tag))
        .tempdir_in(&base)
        .context("Не удалось создать отдельную папку установщика")?;
    let actual = fetch(
        Project::Launcher,
        Some((&update.tag, update.size, &staging.path().join(PART))),
    )?;
    publish(staging.path(), &update, &actual)?;
    let dir = staging.keep();
    if let Some(windows) = system_dir()?.parent() {
        let _ = Command::new(windows.join("explorer.exe")).arg(&dir).spawn();
    }
    Ok(format!(
        "GameCompress {} загружен. SHA-256 проверена. Запустите {INSTALLER} вручную из папки {}",
        update.tag,
        dir.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const HASH: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn fixture(tag: &str) -> Value {
        json!({
            "tag_name": tag,
            "html_url": format!("{RELEASES}/tag/{tag}"),
            "draft": false,
            "prerelease": false,
            "assets": [{
                "name": INSTALLER,
                "state": "uploaded",
                "browser_download_url": format!("{RELEASES}/download/{tag}/{INSTALLER}"),
                "size": 3,
                "digest": format!("sha256:{HASH}")
            }]
        })
    }

    fn candidate(metadata: &Value, current: &str) -> Result<Option<Update>> {
        select(&serde_json::to_vec(metadata)?, current)
    }

    #[test]
    fn only_a_newer_stable_release() -> Result<()> {
        for (tag, local, newer) in [
            ("v0.9.9", "0.10.0-dev", false),
            ("0.10.0", "0.10.0-dev", true),
            ("v0.10.0", "0.10.0+build-1", false),
            ("v0.10.1", "0.10.0", true),
            ("v1.0.0", "0.99.99", true),
        ] {
            assert_eq!(candidate(&fixture(tag), local)?.is_some(), newer);
        }
        for tag in [
            "v0.11.0-rc",
            "0.12.0.1",
            "0.012.0",
            "1.2.3/../x",
            "1.2.+3",
            "1.2.3 ",
        ] {
            assert!(candidate(&fixture(tag), "0.10.0-dev").is_err());
        }
        Ok(())
    }

    #[test]
    fn reject_other_sources_and_missing_integrity_data() {
        let metadata = fixture("v1.0.0");
        for (path, value) in [
            ("/draft", json!(true)),
            ("/prerelease", json!(true)),
            (
                "/html_url",
                json!("https://github.com/other/project/releases/tag/v1.0.0"),
            ),
            ("/assets/0/name", json!("GameCompress.exe")),
            ("/assets/0/state", json!("open")),
            (
                "/assets/0/browser_download_url",
                json!("https://example.org/GameCompress-Setup.exe"),
            ),
            ("/assets/0/digest", Value::Null),
            ("/assets/0/digest", json!("sha256:abc")),
            ("/assets/0/digest", json!(format!("md5:{HASH}"))),
            ("/assets/0/size", json!(0)),
            ("/assets/0/size", json!(MAX_BYTES + 1)),
        ] {
            let mut bad = metadata.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(candidate(&bad, "0.10.0-dev").is_err(), "{path}");
        }
        let mut duplicate = metadata.clone();
        duplicate["assets"]
            .as_array_mut()
            .unwrap()
            .push(metadata["assets"][0].clone());
        assert!(candidate(&duplicate, "0.10.0-dev").is_err());
    }

    #[test]
    fn failed_verification_and_existing_files_are_preserved() -> Result<()> {
        let update = candidate(&fixture("v1.0.0"), "0.10.0")?.unwrap();
        let dir = tempfile::tempdir()?;
        let target = dir.path().join(INSTALLER);
        let part = dir.path().join(PART);
        fs::write(&part, b"ab")?;
        assert!(publish(dir.path(), &update, HASH.as_bytes()).is_err());
        fs::write(&part, b"abc")?;
        assert!(publish(dir.path(), &update, &[b'0'; 64]).is_err());
        assert!(!target.exists());
        fs::write(&target, b"existing")?;
        assert!(publish(dir.path(), &update, HASH.as_bytes()).is_err());
        assert_eq!(fs::read(&target)?, b"existing");
        let clean = tempfile::tempdir()?;
        fs::write(clean.path().join(PART), b"abc")?;
        publish(clean.path(), &update, HASH.to_uppercase().as_bytes())?;
        assert_eq!(fs::read(clean.path().join(INSTALLER))?, b"abc");
        Ok(())
    }
}
