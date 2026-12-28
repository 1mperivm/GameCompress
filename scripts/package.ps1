# Windows x64, PowerShell 7. Build the three Rust binaries before running this script.
param(
    [string]$BinDir = "$PSScriptRoot\..\target\release",
    [string]$PresentMon,
    [string]$MakeNSIS
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..").Path
$version = '0.7.0'
$out = Join-Path $root "dist\$version"
$dist = Join-Path $root 'dist'
if (Test-Path -LiteralPath $out) { throw 'Choose a clean checkout or move the existing distribution first.' }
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
