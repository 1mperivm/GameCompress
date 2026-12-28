# Building and testing GameCompress

[English](#en) · [Русский](#ru) · [Architecture](INTERNALS.md)

<a id="en"></a>
## English

Use a Windows x64 machine with stable Rust supporting edition 2024, Cargo, a compatible Windows linker and SDK, and PowerShell 7. A normal Rust MSVC installation can use Visual Studio Build Tools with Desktop development with C++. The published binaries were built with Rust 1.101.0 for x86_64-pc-windows-gnu, rust-lld and Zig 0.14.1 as a toolchain helper. The installer used NSIS 3.13. These build tools are not runtime requirements.

There are three Cargo manifests, each with a separate lockfile. The root must remain next to pack and vault because the tools share source modules. Run the following in a fresh checkout. The shared target directory places all three binaries together.

~~~powershell
$env:CARGO_TARGET_DIR = Join-Path $PWD 'target'
cargo build --locked --release
cargo build --locked --release --manifest-path vault/Cargo.toml
cargo build --locked --release --manifest-path pack/Cargo.toml
cargo test --locked --release
cargo test --locked --release --manifest-path vault/Cargo.toml
cargo test --locked --release --manifest-path pack/Cargo.toml
~~~

The main launcher links the Windows resource in installer/GameCompress.res. The ICO generator and resource definition are provided. To refresh after changing the icon or version, run these commands from a Visual Studio developer PowerShell with the Windows SDK on PATH.

~~~powershell
Push-Location installer
.\icon.ps1
rc.exe /fo GameCompress.res game.rc
Pop-Location
~~~

The screenshot test uses synthetic entries and a private temporary profile. It writes docs/launcher.png on a Windows desktop. Do not run every ignored test together. Other ignored tests require specific local installations, a disposable fixture, optional system components or a real Steam launch.

~~~powershell
cargo test --release --locked ui::preview -- --ignored --exact
~~~

### Packaging

In PowerShell 7, run the script below from a checkout without an existing dist directory. It copies the three programs, downloads the pinned PresentMon 2.6.1 x64 asset from the project's GitHub release, checks SHA-256, gathers notices and produces a ZIP and SHA256SUMS.txt. Supply -PresentMon with a local path to use a verified offline copy. Supply -BinDir to point to a different directory containing the three executables. Supply -MakeNSIS with the path to makensis.exe to build the installer too. Use one of these alternatives per checkout.

~~~powershell
.\scripts\package.ps1
# Or with NSIS on PATH
.\scripts\package.ps1 -MakeNSIS (Get-Command makensis.exe).Source
~~~

For redistributable builds, set Rust path remapping for the build directory, Cargo registry and user profile and inspect output for local paths. Different toolchains and timestamps can produce different binary hashes. Compare the release downloads against the SHA256SUMS.txt of that same release.

### Command-line examples

Run from the extracted portable directory, with a disposable directory named **Input** next to the executable and **sample.bin** inside it. Use new names for all outputs. These commands do not connect an archive to a live game.

~~~powershell
.\GameVault.exe pack .\Input .\Sample.gva
.\GameVault.exe verify .\Sample.gva
.\GameVault.exe compare-install .\Sample.gva .\Input
.\GameVault.exe read .\Sample.gva sample.bin 0 4096 .\first.bin
.\GameVault.exe report .\Sample.gva .\index.json
.\GameVault.exe unpack .\Sample.gva .\Restored
.\GamePack.exe bench .\Input\sample.bin
.\GamePack.exe pack .\Input\sample.bin .\Sample.gpk
.\GamePack.exe verify .\Sample.gpk
.\GamePack.exe unpack .\Sample.gpk .\restored.bin
~~~

To select dense mode, set `$env:GAMEVAULT_DENSE = '1'` before packing and remove it with `Remove-Item Env:GAMEVAULT_DENSE` afterwards. The launcher passes profile and usage hints through GAMEVAULT_PROFILE, GAMEVAULT_HEAT and GAMEVAULT_COVERED. Do not share those values or the generated archive index without checking for personal information.

<a id="ru"></a>
## Русский

Сборка рассчитана на Windows x64, актуальную стабильную версию Rust с поддержкой редакции 2024, Cargo, совместимый компоновщик, Windows SDK и PowerShell 7. Для MSVC подойдут Visual Studio Build Tools с компонентами C++. Для опубликованных файлов использовались Rust 1.101.0 с целью x86_64-pc-windows-gnu, rust-lld и вспомогательные средства Zig 0.14.1. Установщик собран в NSIS 3.13. Пользователю готовой программы эти инструменты не нужны.

1. Сохраните структуру каталогов. У главного приложения, vault и pack отдельные манифесты и Cargo.lock. Утилиты используют общие модули из основного проекта.
2. Выполните первый блок команд на этой странице из корня репозитория. Переменная CARGO_TARGET_DIR помещает все три EXE в target/release.
3. При изменении иконки или номера версии обновите GameCompress.res вторым блоком команд из консоли разработчика Visual Studio. При обычной сборке готовый ресурс уже есть.
4. Для снимка интерфейса выполните отдельную команду ui::preview. Она использует временный профиль с вымышленными данными и записывает docs/launcher.png. Не запускайте все пропущенные тесты разом. Часть предназначена для локальных установок, Steam или отдельных компонентов Windows.
5. Скрипт scripts/package.ps1 формирует переносной ZIP и контрольные суммы в чистом каталоге dist. Он загружает PresentMon 2.6.1 x64 и проверяет SHA-256. Параметр -PresentMon позволяет указать локальный файл, -BinDir — папку с программами, -MakeNSIS — путь к makensis.exe для сборки установщика. Выполняйте только один из двух вариантов упаковки.
6. Перед публикацией настройте замену локальных путей при компиляции и проверьте готовые файлы. Сверяйте загрузки с SHA256SUMS.txt именно вашего выпуска.

Примеры выше работают из распакованной папки с тестовым каталогом Input и файлом sample.bin. GameVault упаковывает каталог, сверяет архив с установкой, читает диапазон и распаковывает в новую папку. GamePack работает с одним файлом. Для максимальной плотности установите `$env:GAMEVAULT_DENSE = '1'` до упаковки и выполните `Remove-Item Env:GAMEVAULT_DENSE` после. Не публикуйте локальные профили, переменные истории и индекс архива без проверки путей.
