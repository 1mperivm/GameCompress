//! Local checks use read-only Win32 APIs. Network requests and installation
//! are reachable only through the explicit actions in Settings.
#[path = "updater.rs"]
mod updater;
pub use updater::{check_launcher, update_launcher};

use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::File,
    io::{self, Read},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{ERROR_SERVICE_DOES_NOT_EXIST, GetLastError},
    Storage::FileSystem::{
        FILE_SHARE_READ, GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO,
        VerQueryValueW,
    },
    System::{Services::*, Threading::CREATE_NO_WINDOW},
};

type Version = [u64; 4];
const PINNED: Version = [2, 3, 1, 1000];
const HASH: &str = "69ff8cb37bfec3a75921c85ffd1c6370b50a9ec4ecef2cf3a009d488dcbf5465";
const MSI: &str = "Dokan_x64.msi";
const MAX_MSI: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub installed: Option<String>,
    pub running: bool,
    pub available: Option<String>,
    pub can_install: bool,
    pub message: String,
}

fn text([a, b, c, d]: Version) -> String {
    format!("{a}.{b}.{c}.{d}")
}

fn file_version(path: &Path) -> Result<Option<Version>> {
    if !path.try_exists().context("Нет доступа к файлу Dokan")? {
        return Ok(None);
    }
    let wide = crate::wide(path);
    // SAFETY: the path is terminated and the output buffer is sized by
    // Windows. The queried root value is copied before the buffer is dropped.
    unsafe {
        let size = GetFileVersionInfoSizeW(wide.as_ptr(), null_mut());
        ensure!(
            (size_of::<VS_FIXEDFILEINFO>()..=4_194_304).contains(&(size as usize)),
            "Не удалось прочитать версию Dokan"
        );
        let mut buf = vec![0u8; size as usize];
        ensure!(
            GetFileVersionInfoW(wide.as_ptr(), 0, size, buf.as_mut_ptr().cast()) != 0,
            "Windows не вернула сведения о версии Dokan"
        );
        let mut value = null_mut();
        let mut count = 0;
        let root = [b'\\' as u16, 0];
        ensure!(
            VerQueryValueW(buf.as_ptr().cast(), root.as_ptr(), &mut value, &mut count) != 0
                && !value.is_null()
                && count as usize >= size_of::<VS_FIXEDFILEINFO>()
                && (value as usize).wrapping_sub(buf.as_ptr() as usize)
                    <= buf.len().saturating_sub(size_of::<VS_FIXEDFILEINFO>()),
            "Неизвестный формат версии Dokan"
        );
        let info = value.cast::<VS_FIXEDFILEINFO>().read_unaligned();
        ensure!(
            info.dwSignature == 0xfeef04bd,
            "Повреждены сведения о версии Dokan"
        );
        let hi = info.dwFileVersionMS;
        let lo = info.dwFileVersionLS;
        Ok(Some([
            (hi >> 16) as u64,
            (hi & 0xffff) as u64,
            (lo >> 16) as u64,
            (lo & 0xffff) as u64,
        ]))
    }
}

fn service() -> Result<Option<bool>> {
    let name = crate::wide("Dokan2");
    // SAFETY: both handles are opened for local queries only and closed once.
    unsafe {
        let scm = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        ensure!(!scm.is_null(), "Нет доступа к службам Windows");
        let handle = OpenServiceW(scm, name.as_ptr(), SERVICE_QUERY_STATUS);
        let error = GetLastError();
        CloseServiceHandle(scm);
        if handle.is_null() && error == ERROR_SERVICE_DOES_NOT_EXIST {
            return Ok(None);
        }
        ensure!(!handle.is_null(), "Служба Dokan недоступна для проверки");
        let mut status = SERVICE_STATUS::default();
        let ok = QueryServiceStatus(handle, &mut status);
        CloseServiceHandle(handle);
        ensure!(ok != 0, "Не удалось проверить состояние службы Dokan");
        Ok(Some(status.dwCurrentState == SERVICE_RUNNING))
    }
}

struct Local {
    dll: Option<Version>,
    driver: Option<Version>,
    service: Option<bool>,
}

impl Local {
    fn inspect() -> Result<Self> {
        ensure!(
            cfg!(target_arch = "x86_64"),
            "Для Dokan нужна версия Windows x64"
        );
        let system = updater::system_dir()?;
        let local = Self {
            dll: file_version(&system.join("dokan2.dll"))?,
            driver: file_version(&system.join(r"drivers\dokan2.sys"))?,
            service: service()?,
        };
        ensure!(
            local.version().is_some() || local.service.is_none(),
            "Служба Dokan зарегистрирована без файлов. Восстановите Dokan в настройках Windows"
        );
        Ok(local)
    }

    fn version(&self) -> Option<Version> {
        // Never replace a newer component when the DLL and driver differ.
        self.dll.max(self.driver)
    }

    fn compatible(&self) -> bool {
        self.dll.into_iter().chain(self.driver).all(|v| v[0] == 2)
    }

    fn ready(&self) -> bool {
        self.compatible()
            && self.dll == self.driver
            && self.dll.is_some_and(|v| v >= PINNED)
            && self.service == Some(true)
    }

    fn status(&self, latest: Option<Version>) -> Status {
        let installed = self.version();
        let offered = if installed < Some(PINNED) {
            Some(PINNED)
        } else {
            latest.filter(|&v| Some(v) > installed)
        };
        let available = offered.filter(|_| self.compatible()).map(text);
        let message = if !self.compatible() {
            "Версия Dokan несовместима с GameCompress. Автоматическая замена отключена.".into()
        } else if let Some(v) = &available {
            format!("Доступен Dokan {v} x64. Для установки Windows запросит подтверждение.")
        } else if !self.ready() {
            "Компоненты Dokan не совпадают или служба остановлена. Перезагрузите компьютер и проверьте снова.".into()
        } else if latest.is_some() {
            "Dokan работает. Более новой совместимой версии на GitHub нет.".into()
        } else {
            "Dokan работает. Можно проверить чтение архива без запуска игры.".into()
        };
        Status {
            installed: installed.map(text),
            running: self.service == Some(true),
            can_install: available.is_some(),
            available,
            message,
        }
    }
}

pub fn status() -> Status {
    match Local::inspect() {
        Ok(local) => local.status(None),
        Err(e) => Status {
            message: e.to_string(),
            ..Status::default()
        },
    }
}

pub fn require() -> Result<()> {
    let local = Local::inspect().context("Откройте «Настройки» и проверьте состояние Dokan")?;
    ensure!(
        local.ready(),
        "Откройте «Настройки» и проверьте Dokan. Для чтения GVA нужен работающий Dokan 2.x x64 от {}. {}",
        text(PINNED),
        local.status(None).message
    );
    Ok(())
}

struct Package {
    tag: String,
    version: Version,
    size: u64,
    hash: String,
}

impl Package {
    fn pinned() -> Self {
        Self {
            tag: format!("v{}", text(PINNED)),
            version: PINNED,
            size: 0,
            hash: HASH.into(),
        }
    }

    fn from_release(release: updater::Release) -> Result<Self> {
        let tag = release.tag_name;
        let version = updater::version::<4>(&tag).context("Неизвестный формат версии Dokan")?;
        ensure!(
            !release.draft
                && !release.prerelease
                && version[0] == 2
                && version >= PINNED
                && version.iter().all(|&n| n <= u16::MAX as u64)
                && tag == format!("v{}", text(version))
                && release.html_url == format!("{}/tag/{tag}", updater::DOKAN_RELEASES),
            "Для обновления нужен стабильный релиз Dokan 2.x x64 с GitHub"
        );
        let mut assets = release.assets.into_iter().filter(|a| a.name == MSI);
        let file = assets
            .next()
            .context("В релизе отсутствует Dokan_x64.msi")?;
        ensure!(
            assets.next().is_none()
                && file.state == "uploaded"
                && file.browser_download_url
                    == format!("{}/download/{tag}/{MSI}", updater::DOKAN_RELEASES)
                && (1..=MAX_MSI).contains(&file.size),
            "Не удалось подтвердить адрес или размер установщика Dokan"
        );
        let hash = match file.digest {
            None if version == PINNED => HASH.to_owned(),
            Some(digest) => digest
                .strip_prefix("sha256:")
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .context("Неверная контрольная сумма Dokan в GitHub")?
                .to_owned(),
            None => bail!("На GitHub не опубликована контрольная сумма SHA-256 для Dokan"),
        };
        ensure!(
            version != PINNED || HASH.eq_ignore_ascii_case(&hash),
            "Контрольная сумма Dokan отличается от закреплённой в GameCompress"
        );
        Ok(Self {
            tag,
            version,
            size: file.size,
            hash,
        })
    }

    fn latest() -> Result<Self> {
        Self::from_release(updater::dokan_release()?)
    }
}

pub fn check() -> Result<Status> {
    let local = Local::inspect()?;
    let latest = Package::latest()?;
    Ok(local.status(Some(latest.version)))
}

// Only the Windows Installer executable receives elevation. Verification and
// all network activity run as the current user, using fixed command text.
const INSTALL: &str = r#"
$ErrorActionPreference = 'Stop'
$file = $env:GC_MSI
if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $env:GC_HASH) { exit 51 }
$sig = Get-AuthenticodeSignature -LiteralPath $file
if ($sig.Status -ne 'Valid' -or !$sig.SignerCertificate) { exit 52 }
$cert = $sig.SignerCertificate
if ($cert.Subject -cnotmatch '(^|,\s*)CN=LEOSAC(,|$)' -or
    $cert.GetNameInfo([Security.Cryptography.X509Certificates.X509NameType]::SimpleName, $false) -cne 'LEOSAC') { exit 53 }
if ($env:GC_FUTURE -eq '1') {
    # Check the architecture and DLL version inside any new signed MSI as well.
    # A tag alone does not establish the version of the package contents.
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $db = $installer.OpenDatabase($file, 0)
    if ($db.SummaryInformation(0).Property(7) -notmatch '^x64;') { exit 54 }
    $view = $db.OpenView(('SELECT {0}FileName{0}, {0}Version{0} FROM {0}File{0}' -f [char]96))
    $view.Execute()
    $matched = $false
    while ($row = $view.Fetch()) {
        if (($row.StringData(1) -split '\|')[-1] -eq 'dokan2.dll') {
            if ($row.StringData(2) -ne $env:GC_EXPECTED) { exit 54 }
            $matched = $true
        }
    }
    $view.Close()
    if (!$matched) { exit 54 }
}
$arguments = '/i ' + [char]34 + $file + [char]34 + ' /qn /norestart'
try {
    $process = Start-Process -FilePath $env:GC_MSIEXEC -ArgumentList $arguments -Verb RunAs -WindowStyle Hidden -Wait -PassThru
    exit $process.ExitCode
} catch { exit 1223 }
"#;

fn stage(package: &Package, path: &Path) -> Result<()> {
    if package.version == PINNED {
        let bundled = std::env::current_exe()?
            .with_file_name("Optional")
            .join("Dokan")
            .join(MSI);
        if bundled
            .try_exists()
            .context("Не удалось проверить встроенный установщик Dokan")?
        {
            let source =
                File::open(bundled).context("Не удалось открыть встроенный установщик Dokan")?;
            let mut dest = File::create_new(path)?;
            let copied = io::copy(&mut source.take(MAX_MSI + 1), &mut dest)?;
            ensure!(
                (1..=MAX_MSI).contains(&copied),
                "Неверный размер встроенного установщика Dokan"
            );
            dest.sync_all()?;
            return Ok(());
        }
    }
    let digest = updater::download_msi(&package.tag, package.size, path)?;
    ensure!(
        digest.eq_ignore_ascii_case(package.hash.as_bytes()),
        "SHA-256 установщика Dokan не совпадает. Установка отменена"
    );
    Ok(())
}

fn install_package(package: &Package, path: &Path) -> Result<bool> {
    // Keep an open read-only handle denying replacement or modification
    // from signature verification through the end of the MSI transaction.
    let _locked = File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .context("Не удалось защитить установщик Dokan на время проверки")?;
    let current = Local::inspect()?;
    ensure!(
        current.compatible() && current.version() < Some(package.version),
        "Установленная версия Dokan изменилась. Повторите проверку в настройках"
    );
    let result = updater::powershell(INSTALL)?
        .env("GC_MSI", path)
        .env("GC_MSIEXEC", updater::system_dir()?.join("msiexec.exe"))
        .env("GC_HASH", &package.hash)
        .env("GC_EXPECTED", text(package.version))
        .env(
            "GC_FUTURE",
            if package.version == PINNED { "0" } else { "1" },
        )
        .output()
        .context("Не удалось запустить проверку установщика Dokan")?;
    match result.status.code() {
        Some(0) => Ok(false),
        Some(3010) => Ok(true),
        Some(51) => bail!("SHA-256 установщика Dokan не совпадает. Установка отменена"),
        Some(52) => bail!("Windows не подтвердила цифровую подпись установщика Dokan"),
        Some(53) => bail!("Издатель установщика Dokan не совпадает с LEOSAC"),
        Some(54) => bail!("Версия или архитектура внутри пакета Dokan не соответствует релизу"),
        Some(1223 | 1602) => bail!("Установка Dokan отменена или запрос прав Windows не выполнен"),
        Some(n) => bail!("Проверка или установка Dokan не удалась. Код Windows {n}"),
        None => bail!("Проверка Dokan прервана"),
    }
}

pub fn install() -> Result<Status> {
    let local = Local::inspect()?;
    ensure!(
        local.compatible(),
        "Установлена несовместимая версия Dokan. Замена отключена"
    );
    let package = if local.version() < Some(PINNED) {
        Package::pinned()
    } else {
        Package::latest()?
    };
    if local.version() >= Some(package.version) {
        return Ok(local.status(Some(package.version)));
    }
    let scratch = tempfile::Builder::new()
        .prefix("GameCompress-Dokan-")
        .tempdir()
        .context("Не удалось создать временную папку Dokan")?;
    let path = scratch.path().join(MSI);
    stage(&package, &path)?;
    let reboot = install_package(&package, &path)?;
    let mut result = status();
    if reboot {
        result.can_install = false;
        result.available = None;
        result.message = "Dokan установлен. Для завершения перезагрузите компьютер.".into();
    } else {
        let after = Local::inspect()?;
        ensure!(
            after.version() >= Some(package.version),
            "Windows завершила установку, но версия Dokan не подтверждена. Перезагрузите компьютер"
        );
        if after.ready() {
            result.message = "Dokan установлен и запущен. Можно проверить чтение архива.".into();
        }
    }
    Ok(result)
}

fn probe_message(output: &str) -> Result<String> {
    let metric = |name: &str| -> Result<u64> {
        output
            .split_whitespace()
            .filter_map(|s| s.split_once('='))
            .find(|(k, _)| *k == name)
            .and_then(|(_, v)| v.parse().ok())
            .context("Неполный отчёт о проверке Dokan")
    };
    let size = metric("size")?;
    let requested = metric("requested")?;
    ensure!(
        size > 0
            && metric("verified")? == 3
            && requested == 3 * size.min(65541)
            && metric("errors")? == 0
            && metric("cleaned")? == 1,
        "Чтение GVA или отключение временной папки Dokan не подтверждено"
    );
    Ok(format!(
        "Три диапазона совпали с GVA. Файл {} байт, подключение {} мс. При открытии запрошено {} байт. Запрошено {}, передано {}, прочитано из архива {} байт. Ошибок нет. Временная папка удалена.",
        size,
        metric("mount_ms")?,
        metric("on_open")?,
        requested,
        metric("transferred")?,
        metric("archive_bytes")?
    ))
}

pub fn probe(src: &Path) -> Result<String> {
    require()?;
    ensure!(
        src.is_file()
            && src
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("gva")),
        "Выберите существующий архив GVA"
    );
    let output = crate::vault_command()?
        .arg("dokan-probe")
        .arg(src)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .context("Не удалось запустить проверку чтения Dokan")?;
    ensure!(
        output.status.success(),
        "Проверка чтения Dokan не удалась. {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    probe_message(std::str::from_utf8(&output.stdout).context("Некорректный отчёт Dokan")?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(version: Option<Version>) -> Local {
        Local {
            dll: version,
            driver: version,
            service: version.map(|_| true),
        }
    }

    fn release(tag: &str) -> updater::Release {
        updater::Release {
            tag_name: tag.into(),
            html_url: format!("{}/tag/{tag}", updater::DOKAN_RELEASES),
            draft: false,
            prerelease: false,
            assets: vec![updater::Asset {
                name: MSI.into(),
                state: "uploaded".into(),
                browser_download_url: format!("{}/download/{tag}/{MSI}", updater::DOKAN_RELEASES),
                size: 2_000_000,
                digest: Some(format!("sha256:{HASH}")),
            }],
        }
    }

    #[test]
    fn updates_never_downgrade_either_component() {
        let next = [2, 4, 0, 0];
        let absent = local(None);
        assert!(absent.status(None).can_install);
        assert!(!absent.ready());
        let installed = local(Some(PINNED));
        assert!(installed.ready());
        assert!(!installed.status(Some(PINNED)).can_install);
        assert!(installed.status(Some(next)).can_install);
        let mut mixed = local(Some(PINNED));
        mixed.driver = Some(next);
        assert!(!mixed.ready());
        assert!(!mixed.status(Some(PINNED)).can_install);
        assert!(!mixed.status(Some(next)).can_install);
        mixed.driver = Some([3, 0, 0, 0]);
        assert!(!mixed.compatible());
        assert!(!mixed.status(Some(next)).can_install);
        let mut stopped = local(Some(PINNED));
        stopped.service = Some(false);
        assert!(!stopped.ready());
    }

    #[test]
    fn only_a_verified_compatible_dokan_release_is_offered() -> Result<()> {
        let pin = Package::pinned();
        assert_eq!(Package::from_release(release(&pin.tag))?.version, PINNED);
        for tag in [
            "v2.3.1.999",
            "v2.3.1",
            "v3.0.0.0",
            "v2.4.0.0-rc",
            "v2.4.0.0/extra",
        ] {
            assert!(Package::from_release(release(tag)).is_err());
        }
        let mut metadata = release(&pin.tag);
        metadata.assets[0].digest = Some(format!("sha256:{}", "0".repeat(64)));
        assert!(Package::from_release(metadata).is_err());
        let mut metadata = release(&pin.tag);
        metadata.assets[0].digest = None;
        assert_eq!(Package::from_release(metadata)?.hash, HASH);
        let mut future = release("v2.4.0.0");
        assert_eq!(
            Package::from_release(release("v2.4.0.0"))?.version,
            [2, 4, 0, 0]
        );
        future.assets[0].digest = None;
        assert!(Package::from_release(future).is_err());
        let mut future = release("v2.4.0.0");
        future.assets[0].browser_download_url = "https://example.org/Dokan_x64.msi".into();
        assert!(Package::from_release(future).is_err());
        let mut future = release("v2.4.0.0");
        future.prerelease = true;
        assert!(Package::from_release(future).is_err());
        Ok(())
    }

    #[test]
    fn probe_must_confirm_every_read_and_cleanup() {
        let output = "verified=3 size=16777216 mount_ms=123 on_open=0 requested=196623 transferred=221184 archive_bytes=150607 errors=0 cleaned=1";
        assert!(probe_message(output).unwrap().contains("150607"));
        for (from, to) in [
            ("verified=3", "verified=2"),
            ("requested=196623", "requested=0"),
            ("errors=0", "errors=1"),
            ("cleaned=1", "cleaned=0"),
            ("mount_ms=123", ""),
        ] {
            assert!(probe_message(&output.replace(from, to)).is_err());
        }
    }

    #[test]
    #[ignore = "Read-only inspection of the local Windows Dokan installation"]
    fn live() -> Result<()> {
        let local = Local::inspect()?;
        println!("{:?}", local.status(None));
        if local.ready() {
            require()?;
        }
        Ok(())
    }
}
