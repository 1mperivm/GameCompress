<p align="center"><img src="docs/icon.png" width="82" height="82" alt=""></p>
<h1 align="center">GameCompress</h1>
<p align="center"><b>Windows x64 · Rust · MIT</b><br>
English · <a href="README.ru.md">Русский</a> · <a href="https://github.com/1mperivm/GameCompress/releases/tag/v0.10.0-dev">Preview v0.10.0-dev</a></p>

GameCompress estimates how much disk space you could save on an installed game. It can compress eligible files in place, record which assets a game reads, and compare frame times across two play sessions. The launcher runs in the Windows tray and has a Russian interface.

**[0.10.0-dev preview](https://github.com/1mperivm/GameCompress/releases/tag/v0.10.0-dev)** includes the Rust GameVault engine, read-frequency maps and built-in frame measurements. Archive play is experimental. See [changes](CHANGELOG.md#en), [build instructions](docs/BUILD.md#en) and [How to Fish results](docs/BENCHMARKS.md#en).

![GameCompress showing a sample game library, analysis and display selection](docs/launcher.png)

*The launcher rendered this example with fictional titles and sample numbers. Savings and performance depend on the files, hardware and workload.*

[Comparison screen](docs/comparison.png) · [Settings screen](docs/settings.png)

## First run

1. Download the [installer](https://github.com/1mperivm/GameCompress/releases/download/v0.10.0-dev/GameCompress-Setup.exe) or extract the entire [portable ZIP](https://github.com/1mperivm/GameCompress/releases/download/v0.10.0-dev/GameCompress-0.10.0-dev-portable.zip). Start **GameCompress.exe**. Both packages are unsigned.
2. Select **Обновить** to refresh the library. You can also add a game, folder or shortcut using **Игра**, **Папка** or **Ярлык**.
3. Close the game and its updater. Start with **Анализ** to sample files and estimate savings. **Подробности** shows the available methods. **Полный подбор** performs a more extensive comparison.
4. Back up important files and try a small, replaceable installation first. **Сжать папку** applies the plan. **Распаковать** reverses folder compression. Leave enough free space to restore the files.
5. The close button minimizes to the tray. Press **Ctrl+Q** in the window to quit.

## Which mode should I use in 0.10.0-dev?

| Mode | What happens | Limits |
| --- | --- | --- |
| Folder compression | Windows Overlay Filter (WOF) reads XPRESS or LZX files transparently on a local NTFS volume. Rust selects candidates and tracks changes. | The ordinary game path stays in place. No additional driver is needed. |
| GVA archive | GameVault stores independently decodable, checksummed blocks in a separate archive. | A copy takes additional space while the original is retained. Archive-only storage can remove originals after verification. Keep a separate backup. |
| Play from GVA | The GameVault engine written in Rust serves requested ranges through **Dokan 2.x x64 starting at 2.3.1.1000**. Steam launches and the cache experiment require the same driver. | Experimental. No other mount mode is selected if Dokan is unavailable. How to Fish ran through Dokan. Compatibility with other games is unknown. |

Restore archived games before updating them. If a session is interrupted, keep the archive, the original directory and any recovery note until you have verified the restored files. Do not mount anti-cheat components. Detection is incomplete and compatibility varies by game.

## Playing and restoring in 0.10.0-dev

1. For archive play, open **Настройки** and select **Установить Dokan**. Approve the signed driver's one-time installation in Windows (UAC). Packing, verification and extraction work without the driver.
2. **Тест чтения** reads three ranges from a GVA you choose using a temporary read-only mount. It does not start the game. Use **Архивы** to play. Keep enough free space for modified files and a separate backup.
3. Use **Проверить обновления** in the relevant settings panel to check manually. **Обновить Dokan** appears when a supported update is available. **Скачать обновление** downloads and verifies the launcher installer on request. Run it manually from the folder shown in the diagnostic message.

**По частоте чтения** uses the latest saved Dokan read map for the current Steam build, or ETW history if the map is missing. Each 32 KiB page read at least four times becomes a separate block. Prefetches do not count. The rest uses Dense compression with content-defined blocks up to 256 KiB. **Только максимум** uses Dense across the entire game and skips both loading the map and recording a new one through Dokan. [Packing details](docs/INTERNALS.md).

GameVault uses the first 45 seconds of past reads to preload up to 128 distinct GVA blocks within an 8 MiB budget. It skips duplicates and unrelated blocks that share a 64 KiB page. The first write to an archived file copies that file into a separate working directory. A small edit to a large file can therefore require substantial temporary space.

**Keep `Game.gva` and `Game.gva.changes` together.** After the volume stops, GameVault saves and verifies changes in the mounted folder, including deletions, in `Game.gva.changes/session.gva`. The next `dokan-game` session combines both archives. To extract that view into a new folder, run `GameCompress.exe --vault unpack-game Game.gva Restored`. Plain `unpack` extracts only the base. Back up saves stored elsewhere separately.

If `pending.txt` remains in the changes folder after an interruption, preserve that folder and the working directory named in the file. The last session may contain unsaved progress. Keep both until recovery is verified.

## How to Fish results

The 346 original files total **649.26 MiB**. The read-frequency layout produced a **358.48 MiB** archive, saving 44.79%. Keeping the original folder and GVA together requires additional disk space.

| GVA layout | Size | Saved | Tested in game |
| --- | ---: | ---: | --- |
| Earlier 32 KiB cap | 370.15 MiB | 42.99% | Yes |
| Frequently read pages at 32 KiB, other blocks up to 256 KiB | 358.48 MiB | 44.79% | Yes |
| Dense throughout, up to 256 KiB | 357.88 MiB | 44.88% | No |

During the paired 90-second comparison of the two playable layouts, average FPS changed from **481.53 to 480.20** and 1% low from **140.08 to 134.24**. The read-frequency archive was 11.67 MiB smaller. These single runs include loading stalls and do not establish that the layout caused the frame-time differences.

[Full results](docs/BENCHMARKS.md#en) include the separate Steam-folder comparison, the final 25 seconds of the layout comparison, exact byte counts and historical LZX measurements. The frame collector measures successful DirectX Present calls. It cannot measure physical input latency.

## Measuring a change

Enable **Наблюдение** for a selected game to collect file activity. The app looks for at least three recorded sessions and 120 minutes of coverage. Rarely accessed files can receive more compression. Missing observations are not proof that a file is unused.

In 0.10.0-dev, **Rust FPS** is the default. For eligible games launched through GameCompress or marked for observation, it makes one automatic attempt before compression and one after. Recording starts after 15 seconds in focus and runs for 90 seconds. GVA play counts as “after”. You can disable automatic measurement per game under **До и после** or retry manually with **Замер 90 с**.

Rust FPS measures intervals between DirectX Present calls. For available latency metrics, select **PresentMon** under **До и после** and start a manual test. Both modes require Windows ETW permissions. If access is denied, **Настройки → Разрешить UAC для FPS** lets the Rust collector request elevation for a single recording. The game and launcher keep their existing privileges. This option is off by default. Use the same mode, scene and display for both runs.

Optional **Настройки → Счётчик в игре** shows recent FPS and 1% low in a chosen corner during a windowed Rust measurement. It stays hidden in full-screen windows, including borderless windows covering the monitor. For new Rust captures, click **Все 90 секунд** under **До и после** to compare seconds 65–90 when enough frames are available. [Frame CSV export](docs/BUILD.md).

Profiles and traces under `%LOCALAPPDATA%\GameCompress` and temporary data under `%LOCALAPPDATA%\GameVault` may include private paths. Remove identifying information before sharing diagnostics.

## Source guide

| Path | Purpose |
| --- | --- |
| [src](src) | Win32 UI, tray, game discovery and launch tracking |
| [engine.rs](src/engine.rs) · [win.rs](src/win.rs) | Sampling, WOF compression and verification |
| [monitor.rs](src/monitor.rs) · [display.rs](src/display.rs) | Frame statistics, file observations and display selection |
| [storage.rs](src/storage.rs) · [play.rs](src/play.rs) | Archive lifecycle, temporary mounts and recovery |
| [lib.rs](vault/src/lib.rs) · [changes.rs](vault/src/changes.rs) | Shared GameVault engine, session changes, [GVA format](vault/FORMAT.md), [read adapters](vault/DRIVER.md) |
| [driver/core](driver/core) | Shared Rust block-range calculations used by the reader |
| [pack](pack) | GamePack CLI and experimental single-file codec |
| [installer](installer) · [scripts](scripts) | Application resources, NSIS installer and packaging |

Read [How it works](docs/INTERNALS.md), [Build and test](docs/BUILD.md) and [the release notes](CHANGELOG.md). Report bugs with the version, Windows build, storage mode and steps to reproduce. Please keep games, saves and raw logs out of issues.

## Credits and license

OpenAI Codex contributed the Rust implementation, interface, automated tests and documentation. Gameplay measurements were collected in manual sessions.

GameCompress is available under the [MIT License](LICENSE). [Third-party components](NOTICE.txt) retain their own licenses. The preview includes the signed Dokan installer for optional installation. The [Dokan source archive](https://github.com/1mperivm/GameCompress/releases/download/v0.10.0-dev/Dokan-2.3.1.1000-source.zip) is a separate download for developers. This independent project is not affiliated with any game publisher or platform.
