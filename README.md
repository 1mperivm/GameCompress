<p align="center"><img src="docs/icon.png" width="82" height="82" alt=""></p>
<h1 align="center">GameCompress</h1>
<p align="center"><b>Windows x64 · Rust · MIT</b><br>
English · <a href="README.ru.md">Русский</a> · <a href="https://github.com/1mperivm/GameCompress/releases/tag/v0.7.0">Download v0.7.0</a></p>

GameCompress estimates how much disk space you could save on an installed game. It can compress eligible files in place, record which assets a game reads, and compare frame times across two play sessions. The launcher runs in the Windows tray and has a Russian interface.

![GameCompress showing a sample game library, analysis and display selection](docs/launcher.png)

*The launcher rendered this example with fictional titles and sample numbers. Savings and performance depend on the files, hardware and workload.*

## First run

1. Download the [installer](https://github.com/1mperivm/GameCompress/releases/download/v0.7.0/GameCompress-Setup.exe) or extract the entire [portable ZIP](https://github.com/1mperivm/GameCompress/releases/download/v0.7.0/GameCompress-0.7.0-portable.zip). Start **GameCompress.exe**. Both packages are unsigned.
2. Select **Обновить** to refresh the library. You can also add a game, folder or shortcut using **Игра**, **Папка** or **Ярлык**.
3. Close the game and its updater. Start with **Анализ** to sample files and estimate savings. **Подробности** shows the available methods. **Полный подбор** performs a more extensive comparison.
4. Back up important files and try a small, replaceable installation first. **Сжать папку** applies the plan. **Распаковать** reverses folder compression. Leave enough free space to restore the files.
5. The close button minimizes to the tray. Press **Ctrl+Q** in the window to quit.

## Which mode should I use?

| Mode | What happens | Limits |
| --- | --- | --- |
| Folder compression | Windows Overlay Filter (WOF) reads XPRESS or LZX files transparently on a local NTFS volume. Rust selects candidates and tracks changes. | The ordinary game path stays in place. No WinFsp installation is needed. |
| GVA archive | GameVault stores independently decodable, checksummed blocks in a separate archive. | A copy takes additional space while the original is retained. Archive-only storage can remove originals after verification. Keep a separate backup. |
| Play from GVA | The experimental Steam path uses Windows Cloud Files. A separate cache test can serve ranges through WinFsp 2.2. | Cloud Files can fetch entire assets. A Majestic RP cache test crashed before server entry. Avoid this mode for online games. WinFsp is optional and is not installed by the packages. |

Restore archived games before updating them. If a session is interrupted, keep the archive, the original directory and any recovery note until you have verified the restored files. Do not mount anti-cheat components. Detection is incomplete and compatibility varies by game.

## Selected development measurements

| Data set | Original | GVA Dense | Saved |
| --- | ---: | ---: | ---: |
| How to Fish · 346 files | 649.26 MiB | **361.23 MiB** | 288.03 MiB · **44.36%** |
| Majestic RP · cache only, 4,828 files | 61.80 GB | **47.30 GB** | 14.51 GB · **23.47%** |

For How to Fish, LZX with the reproduced CompactGUI file selection rules produced 390.60 MiB. The dense GVA was **7.52% smaller than that LZX result**. This compares a separate archive with a transparently compressed installation. It is not a head-to-head run of the CompactGUI application.

| How to Fish · gameplay only | Ordinary folder | GVA Dense | Difference |
| --- | ---: | ---: | ---: |
| Average FPS | 482.86 | 476.15 | −1.39% |

We selected the middle 30 seconds of each 60-second run after reviewing the recordings to avoid uneven loading hitches. Neither interval contained a frame longer than 12 ms. These are two manual runs from development, not a prediction for other games. [Method, limitations and exact byte counts](docs/BENCHMARKS.md).

## Measuring a change

Enable **Наблюдение** for a selected game to collect file activity. The app looks for at least three recorded sessions and 120 minutes of coverage. Rarely accessed files can receive more compression. Missing observations are not proof that a file is unused.

Choose your display, then use **Замер 90 с** and **До и после**. Repeat the same scene after compression with the same graphics settings and warm-up. Compare average FPS, 1% lows and frame times. Latency fields require matching PresentMon events. ETW recording may require elevation. No FPS improvement is guaranteed.

Profiles and traces under `%LOCALAPPDATA%\GameCompress` and temporary data under `%LOCALAPPDATA%\GameVault` may include private paths. Remove identifying information before sharing diagnostics.

## Source guide

| Path | Purpose |
| --- | --- |
| [src](src) | Win32 UI, tray, game discovery and launch tracking |
| [engine.rs](src/engine.rs) · [win.rs](src/win.rs) | Sampling, WOF compression and verification |
| [monitor.rs](src/monitor.rs) · [display.rs](src/display.rs) | Frame statistics, file observations and display selection |
| [storage.rs](src/storage.rs) · [play.rs](src/play.rs) | Archive lifecycle, temporary mounts and recovery |
| [vault](vault) | GameVault CLI, [GVA format](vault/FORMAT.md), [read adapters](vault/DRIVER.md) |
| [pack](pack) | GamePack CLI and experimental single-file codec |
| [installer](installer) · [scripts](scripts) | Application resources, NSIS installer and packaging |

Read [How it works](docs/INTERNALS.md), [Build and test](docs/BUILD.md) and [the release notes](CHANGELOG.md). Report bugs with the version, Windows build, storage mode and steps to reproduce. Please keep games, saves and raw logs out of issues.

## Credits and license

The project owner proposed the workflow, set the requirements and ran gameplay tests. OpenAI Codex (model selected in the development chat — GPT-6.3 Astra) implemented the Rust code, interface and automated tests and prepared the documentation. The Windows Codex app used to prepare this release was version 26.1218.6710.0.

GameCompress is available under the [MIT License](LICENSE). [Third-party components](NOTICE.txt) retain their own licenses. This independent project is not affiliated with any game publisher or platform.
