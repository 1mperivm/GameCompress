# Building and testing GameCompress

[English](#en) · [Русский](#ru) · [Architecture](INTERNALS.md)

<a id="en"></a>
## English

Use a Windows x64 machine with stable Rust supporting edition 2024, Cargo, a compatible Windows linker and SDK, and PowerShell 7. A normal Rust MSVC installation can use Visual Studio Build Tools with Desktop development with C++. The published binaries were built with Rust 1.101.0 for x86_64-pc-windows-gnu, rust-lld and Zig 0.14.1 as a toolchain helper. The installer used NSIS 3.13. These build tools are not runtime requirements.

The launcher, vault, pack and driver/core have separate Cargo manifests and lockfiles. Keep these directories together. The driver/core crate is a Rust library for block ranges. It does not install a Windows driver. Run the following in a fresh checkout. The shared target directory places all three binaries together.

In 0.10.0-dev, `GameCompress.exe --vault` runs the integrated Rust GameVault engine. The separate `GameVault.exe` exposes the same commands. Building and running the archive examples below does not require installing a driver. **Playing from GVA, including Steam and the cache experiment, requires Dokan 2.x x64 starting at 2.3.1.1000.** The launcher has no fallback provider.

~~~powershell
$env:CARGO_TARGET_DIR = Join-Path $PWD 'target'
cargo build --locked --release
cargo build --locked --release --manifest-path vault/Cargo.toml
cargo build --locked --release --manifest-path pack/Cargo.toml
cargo test --locked --release
cargo test --locked --release --manifest-path vault/Cargo.toml
cargo test --locked --release --manifest-path pack/Cargo.toml
cargo test --locked --release --manifest-path driver/core/Cargo.toml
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

The 0.10.0-dev preview packages include the optional unmodified Dokan x64 MSI. The corresponding source archive contains the upstream tag `v2.3.1.1000` at `f1d5de68ff459af94e309cfdd171e4b8ca2af4dd` with the spdlog sample submodule at `f355b3d58f7067eee1706ff3c801c2361011f3d5`. For the published GNU binaries, compilation used path remapping and the release binaries were stripped with `rust-objcopy --strip-all`. Put more specific path prefixes **last** when using overlapping `--remap-path-prefix` rules.

### Optional integration test

To try a read-only mount, install Dokan once from **Настройки → Установить Dokan** and approve the Windows UAC prompt. Use **Тест чтения** with a disposable GVA containing a nonempty file. The probe compares three ranges against the Rust reader, then checks that the temporary mount was removed. It does not launch a game or test writes. See [the separate How to Fish runs](BENCHMARKS.md#en) for the experimental game path. See [Windows integration and recovery](../vault/DRIVER.md).

Driver and launcher update checks run on request. **Обновить Dokan** installs a supported driver update. **Скачать обновление** downloads the launcher installer for manual execution.

### Packaging

In PowerShell 7, run the script below from a checkout without an existing dist directory. It copies the three programs, downloads the pinned PresentMon 2.6.1 x64 asset from the project's GitHub release, checks SHA-256, gathers notices and produces a ZIP and SHA256SUMS.txt. Supply -PresentMon with a local path to use a verified offline copy. Supply -BinDir to point to a different directory containing the three executables. Supply -MakeNSIS with the path to makensis.exe to build the installer too. Use one of these alternatives per checkout.

~~~powershell
.\scripts\package.ps1
# Or with NSIS on PATH
.\scripts\package.ps1 -MakeNSIS (Get-Command makensis.exe).Source
~~~

To include the signed installer in the package, add `-DokanMsi .\Dokan_x64.msi` with the official [2.3.1.1000 x64 release](https://github.com/dokan-dev/dokany/releases/tag/v2.3.1.1000). The script checks the MSI's SHA-256 and Authenticode signature and downloads the matching license files. Packaging does not run the MSI. For public builds that redistribute Dokan, include the license notices and provide the complete [corresponding source](https://github.com/dokan-dev/dokany/tree/v2.3.1.1000) under LGPLv3.

For redistributable builds, set Rust path remapping for the build directory, Cargo registry and user profile and inspect output for local paths. Different toolchains and timestamps can produce different binary hashes. Compare the release downloads against the SHA256SUMS.txt of that same release.

### Command-line examples

Run from the extracted portable directory, with a disposable directory named **Input** next to the executable and **sample.bin** inside it. Use new names for all outputs. These examples use the console executable to wait for each operation and display its output. They do not connect an archive to a live game.

~~~powershell
.\GameVault.exe pack .\Input .\Sample.gva
.\GameVault.exe verify .\Sample.gva
.\GameVault.exe compare-install .\Sample.gva .\Input
.\GameVault.exe read .\Sample.gva sample.bin 0 4096 .\first.bin
.\GameVault.exe report .\Sample.gva .\index.json
.\GameVault.exe unpack .\Sample.gva .\Restored
.\GameVault.exe unpack-game .\Sample.gva .\RestoredWithChanges
.\GamePack.exe bench .\Input\sample.bin
.\GamePack.exe pack .\Input\sample.bin .\Sample.gpk
.\GamePack.exe verify .\Sample.gpk
.\GamePack.exe unpack .\Sample.gpk .\restored.bin
~~~

The launcher uses Dense in both GVA modes. **По частоте чтения** supplies the selected map through `GAMEVAULT_HEAT`. **Только максимум** omits it. Keep profiles and indexes private.

For a new Rust FPS test, close GameCompress from the tray, then run this in the program directory. Choose an absolute path to a new file. The logger refuses to overwrite an existing CSV. Run one measurement and close the launcher.

~~~powershell
$env:GAMECOMPRESS_FRAME_LOG = Join-Path $env:TEMP 'GameCompress-frames-01.csv'
Start-Process .\GameCompress.exe -Wait
Remove-Item Env:GAMECOMPRESS_FRAME_LOG
~~~

The log contains one row per interval, start and end ticks of 100 ns from the first Present, duration in milliseconds and a `from_65` flag. **Все 90 секунд** switches to the 65–90 s comparison when enough intervals are available.

<a id="ru"></a>
## Русский

Сборка рассчитана на Windows x64, актуальную стабильную версию Rust с поддержкой редакции 2024, Cargo, совместимый компоновщик, Windows SDK и PowerShell 7. Для MSVC подойдут Visual Studio Build Tools с компонентами C++. Для опубликованных файлов использовались Rust 1.101.0 с целью x86_64-pc-windows-gnu, rust-lld и вспомогательные средства Zig 0.14.1. Установщик собран в NSIS 3.13. Пользователю готовой программы эти инструменты не нужны.

1. Сохраните структуру каталогов. У главного приложения, vault, pack и driver/core отдельные манифесты и Cargo.lock. Библиотека driver/core на Rust рассчитывает диапазоны блоков и не устанавливает драйвер Windows. Утилиты используют общие модули из основного проекта.
2. Выполните первый блок команд на этой странице из корня репозитория. Переменная CARGO_TARGET_DIR помещает все три EXE в target/release.
3. При изменении иконки или номера версии обновите GameCompress.res вторым блоком команд из консоли разработчика Visual Studio. При обычной сборке готовый ресурс уже есть.
4. Для снимка интерфейса выполните отдельную команду ui::preview. Она использует временный профиль с вымышленными данными и записывает docs/launcher.png. Не запускайте все пропущенные тесты разом. Часть предназначена для локальных установок, Steam или отдельных компонентов Windows.
5. Скрипт scripts/package.ps1 формирует переносной ZIP и контрольные суммы в чистом каталоге dist. Он загружает PresentMon 2.6.1 x64 и проверяет SHA-256. Параметр -PresentMon позволяет указать локальный файл, -BinDir — папку с программами, -MakeNSIS — путь к makensis.exe для сборки установщика. Выполняйте только один из двух вариантов упаковки.
6. Перед публикацией настройте замену локальных путей при компиляции и проверьте готовые файлы. Сверяйте загрузки с SHA256SUMS.txt именно вашего выпуска.

В 0.10.0-dev движок GameVault на Rust встроен в `GameCompress.exe --vault`. Консольная утилита `GameVault.exe` поддерживает те же команды. Сборка и приведённые выше примеры работы с архивом обходятся без драйвера. **Для запуска игр из GVA, в том числе через Steam, и теста кэша требуется Dokan 2.x x64 начиная с 2.3.1.1000.** Запасного способа подключения в лаунчере нет.

Чтобы включить в дистрибутив подписанный установщик, добавьте `-DokanMsi .\Dokan_x64.msi` с путём к [официальному MSI](https://github.com/dokan-dev/dokany/releases/tag/v2.3.1.1000). Скрипт проверит SHA-256 и подпись Authenticode, загрузит тексты лицензий и скопирует MSI без запуска. При публичном распространении Dokan сохраните уведомления о лицензиях и предоставьте полные [исходники соответствующей версии](https://github.com/dokan-dev/dokany/tree/v2.3.1.1000) по LGPLv3.

Для проверки подключения выберите **Настройки → Установить Dokan** и подтвердите однократную установку в Windows (UAC). Нажмите **Тест чтения** и укажите тестовый GVA с непустым файлом. Программа сравнит три диапазона с данными, прочитанными напрямую из архива, и проверит удаление временной точки подключения. Этот тест работает только на чтение и не запускает игру. Запуск How to Fish проверяли [отдельно](BENCHMARKS.md#ru). [Подключение и восстановление](../vault/DRIVER.md#ru).

Проверка обновлений выполняется по команде пользователя. **Обновить Dokan** устанавливает доступное обновление драйвера. **Скачать обновление** загружает установщик лаунчера для ручного запуска.

Примеры выше работают из распакованной папки с тестовым каталогом Input и файлом sample.bin. GameVault упаковывает каталог, сверяет архив с установкой и читает диапазон. Команда `unpack` извлекает базовый архив, `unpack-game` добавляет сохранённые изменения, если они есть. Для каждой команды распаковки нужен новый каталог. GamePack работает с одним файлом. Оба режима GVA используют Dense. «По частоте чтения» передаёт карту через `GAMEVAULT_HEAT`, «Только максимум» отключает её.

Для экспорта нового замера Rust FPS закройте GameCompress через трей и выполните последний блок PowerShell выше из папки программы. Укажите в `GAMECOMPRESS_FRAME_LOG` абсолютный путь к новому файлу. Существующий CSV не перезаписывается. Выполните один замер и закройте лаунчер. Каждая строка содержит номер интервала, начало и конец в тиках по 100 нс от первого Present, длительность в миллисекундах и признак `from_65`. Кнопка «Все 90 секунд» переключает сравнение на отрезок 65–90 секунд при наличии достаточных данных.
