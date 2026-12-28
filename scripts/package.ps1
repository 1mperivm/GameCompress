# Windows x64, PowerShell 7. Build the three Rust binaries before running this script.
param(
    [string]$BinDir = "$PSScriptRoot\..\target\release",
    [string]$PresentMon,
    [string]$MakeNSIS,
    [ValidateNotNullOrEmpty()][string]$DokanMsi
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..").Path
$version = '0.10.0-dev'
$out = Join-Path $root "dist\$version"
$dist = Join-Path $root 'dist'
if (Test-Path -LiteralPath $out) { throw 'Choose a clean checkout or move the existing distribution first.' }
if ($DokanMsi) {
    # Only accept the upstream x64 release MSI. Never install it during packaging.
    $dokanHash = '69ff8cb37bfec3a75921c85ffd1c6370b50a9ec4ecef2cf3a009d488dcbf5465'
    if ((Get-FileHash -LiteralPath $DokanMsi -Algorithm SHA256).Hash -ne $dokanHash) {
        throw 'Expected the official Dokan 2.3.1.1000 x64 MSI. SHA-256 mismatch.'
    }
    $signature = Get-AuthenticodeSignature -LiteralPath $DokanMsi
    if ($signature.Status -ne 'Valid' -or !$signature.SignerCertificate) {
        throw "Dokan MSI signature check failed ($($signature.Status))."
    }
}
New-Item -ItemType Directory -Path $out | Out-Null
foreach ($name in 'GameCompress','GameVault','GamePack') {
    Copy-Item -LiteralPath (Join-Path $BinDir "$name.exe") -Destination "$out\$name.exe"
}
foreach ($name in 'LICENSE','NOTICE.txt','README.txt','PresentMon-LICENSE.txt') {
    Copy-Item -LiteralPath "$root\$name" -Destination $out
}
$pm = Join-Path $out 'PresentMon.exe'
if ($PresentMon) {
    Copy-Item -LiteralPath $PresentMon -Destination $pm
} else {
    Invoke-WebRequest 'https://github.com/GameTechDev/PresentMon/releases/download/v2.6.1/PresentMon-2.6.1-x64.exe' -OutFile $pm
}
if ((Get-FileHash -LiteralPath $pm).Hash -ne '809C339627136CB618B1C702A330045614D90BED42A9A4C74F0D817D8142845A') {
    throw 'PresentMon checksum mismatch'
}
if ($DokanMsi) {
    $optional = Join-Path $out 'Optional\Dokan'
    New-Item -ItemType Directory -Path $optional | Out-Null
    $licenses = @{
        'license.lgpl.txt' = 'a853c2ffec17057872340eee242ae4d96cbf2b520ae27d903e1b2fef1a5f9d1c'
        'license.mit.txt'  = '7c7007fc460a096242df72182da1158536e62b170dea738d338bb6ebb394b27c'
    }
    foreach ($name in $licenses.Keys) {
        $file = Join-Path $optional $name
        Invoke-WebRequest -Uri "https://raw.githubusercontent.com/dokan-dev/dokany/v2.3.1.1000/$name" -OutFile $file
        if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $licenses[$name]) {
            throw "Dokan license checksum mismatch for $name"
        }
    }
    @'
Dokan 2.3.1.1000 x64

Playing directly from GVA requires this Windows driver. To install it once,
open GameCompress > Настройки > Установить Dokan and approve UAC.
Packing, verifying and restoring files are available without the driver.
Uninstalling GameCompress leaves the shared driver installed.
For public redistribution, provide the complete corresponding source
under LGPLv3 alongside the binaries and retain the license notices.

Для запуска игр из GVA требуется этот драйвер Windows. В GameCompress откройте
«Настройки» и нажмите «Установить Dokan». Подтвердите установку через UAC.
Упаковка, проверка и восстановление доступны без драйвера.
При удалении GameCompress общий драйвер остаётся в системе.
При публичном распространении предоставьте полный соответствующий исходный
код по LGPLv3 вместе с двоичными файлами и сохраните уведомления о лицензиях.

Source / Исходный код
https://github.com/dokan-dev/dokany/tree/v2.3.1.1000
'@ | Set-Content -LiteralPath "$optional\README.txt" -Encoding utf8
    $copy = Join-Path $optional 'Dokan_x64.msi'
    Copy-Item -LiteralPath $DokanMsi -Destination $copy
    if ((Get-FileHash -LiteralPath $copy -Algorithm SHA256).Hash -ne $dokanHash) {
        throw 'Dokan MSI changed during packaging.'
    }
}
$deps = @{}
foreach ($dir in '.', 'vault', 'pack') {
    $meta = cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-gnu --manifest-path "$root\$dir\Cargo.toml"
    if ($LASTEXITCODE) { throw 'cargo metadata failed' }
    foreach ($pkg in ($meta | ConvertFrom-Json).packages) {
        if ($pkg.source) { $deps[$pkg.name + ' ' + $pkg.version] = $pkg }
    }
}
$notices = foreach ($key in ($deps.Keys | Sort-Object)) {
    $pkg = $deps[$key]
    $licenses = Get-ChildItem -LiteralPath (Split-Path -Parent $pkg.manifest_path) -File |
        Where-Object { $_.Name -match '^(LICENSE|LICENCE|COPYING|NOTICE|UNLICENSE)' } | Sort-Object Name
    if (!$licenses) { throw "No license found for $key" }
    "==== $key  ($($pkg.license)) ===="
    "https://crates.io/crates/$($pkg.name)/$($pkg.version)"
    foreach ($file in $licenses) {
        "---- $($file.Name) ----"
        Get-Content -LiteralPath $file.FullName -Raw -Encoding utf8
    }
}
$notices | Set-Content -LiteralPath "$out\THIRD-PARTY.txt" -Encoding utf8
$zip = "$dist\GameCompress-$version-portable.zip"
Compress-Archive -LiteralPath $out -DestinationPath $zip
$assets = @($zip)
if ($MakeNSIS) {
    & $MakeNSIS /V2 "$root\installer\GameCompress.nsi"
    if ($LASTEXITCODE) { throw 'NSIS failed' }
    $setup = "$out\GameCompress-Setup.exe"
    Move-Item -LiteralPath $setup -Destination $dist
    $assets += "$dist\GameCompress-Setup.exe"
}
$assets | ForEach-Object {
    (Get-FileHash -LiteralPath $_).Hash.ToLowerInvariant() + '  ' + (Split-Path -Leaf $_)
} | Set-Content -LiteralPath "$dist\SHA256SUMS.txt" -Encoding ascii
