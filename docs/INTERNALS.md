# How GameCompress works

[Русский](INTERNALS.ru.md) · [Project](../README.md) · [Build](BUILD.md)

The Rust launcher links the [GameVault library](../vault/src/lib.rs). It starts a worker with `GameCompress.exe --vault`. The worker owns the reader and block cache for the session. The separate `GameVault.exe` CLI uses the same library. GamePack, PresentMon and the NSIS installer remain separate.

## From the library to a decision

1. [library.rs](../src/library.rs) builds the game library. An installed game, a Workshop folder and a launcher shortcut have separate entries.
2. [protection.rs](../src/protection.rs) checks for signs of anti-cheat software. [exclusions.rs](../src/exclusions.rs) and [engine.rs](../src/engine.rs) narrow the file set.
3. [monitor.rs](../src/monitor.rs) collects file-use history and calculates frame statistics. File observation and FPS measurement can run independently. Both require the appropriate Windows ETW permissions.
4. [display.rs](../src/display.rs) estimates a frame budget for the chosen display. [tuning.rs](../src/tuning.rs) uses local hardware capabilities and measurements to set limits on memory use and parallel work.

## Launcher handoffs and updates

[chain.rs](../src/chain.rs) resolves the selected shortcut, snapshots running processes and opens the shortcut. It can recognize a handoff through an already running game client. It ranks new game candidates by a previously confirmed executable path, a known installation, repeated foreground observations and process ancestry. On the first match, check the proposed EXE and confirm the association in the shortcut card. Timing alone cannot establish which launcher started a game.

The initial search lasts **five minutes**. While waiting for the game, GameCompress restarts that window when it finds the launcher again at the same path, detects an updater, sees download counters change or notices a change in the tracked files or folder metadata. An idle launcher or a stalled download alone does not extend the search. Once a confirmed game is running, the search timer no longer applies. If the executable path temporarily becomes unavailable, the launcher checks the process list before treating the game as closed.

### Resource caches for third-party launchers

The experimental [resource manager](../src/resources.rs) handles selected, replaceable `.resource` files in a dedicated folder. It samples compression and verifies the archive before removing those files. Launch the shortcut through GameCompress every time. It restores the resources **before** starting the external launcher, so the updater and game work with ordinary files. A conflicting local version stops restoration without overwriting it.

Automatic repacking requires a confirmed game exit followed by **thirty consecutive seconds** without detected game, launcher, updater or verification activity. Changes to monitored files or download progress restart this wait. A pause while one launcher hands off to another cannot start the timer.

[The launcher](../src/app.rs) also checks that no download is pending and that a nonempty inventory covers the selected folder without errors. If the game was never confirmed or the checks fail, the resources stay unpacked. Detection depends on process names, local logs and metadata. A missing signal cannot prove that an update has finished.

### File observation and its limits

With observation enabled, the ordinary ETW probes collect resource folders from file opens by the launcher and confirmed game. For supported launchers, [discovery.rs](../src/discovery.rs) can request separate Windows approval for a helper that records local paths and activity for selected resource containers and metadata. The helper has a fixed limit of **five and a half minutes**, even if download progress extends the game search. GameCompress reads complete records through the final `done` marker, then releases the helper. Ordinary probes can resume if observation remains enabled and Windows permits it. This handoff requires no further elevation. Missing events or a gap between observers can leave an incomplete picture.

The separate [resource recording tool](../src/recording.rs) supports a limited set of processes. It waits up to half an hour for the target game, ends shortly after the game closes and limits the entire recording to an hour and a half. It never packs resources.

## Anti-cheat and manual restrictions

Detection uses known Steam IDs, names, installation paths and a bounded file scan. It can miss a protection system or flag an unrelated name. A detected marker disables automatic FPS recording, managed Steam conversion and play from GVA. Manual FPS measurement and opt-in file observation remain available on the ordinary installation. WOF folder compression defaults to rarely used files for marked games and requires confirmation. Compatibility is still unverified.

Manual protection mode or a recorded fault suspends ordinary game observation, FPS measurement and new compression. A recognized crash during observation can pause monitoring. The exit code alone does not identify the cause. GameCompress does not bypass anti-cheat or change its services. Keep protected games and their services on the normal installation.

## Frame measurements

[app.rs](../src/app.rs) schedules one automatic **Rust FPS** attempt per game on each side of the comparison. The default applies to eligible launches from GameCompress and games marked for observation. [library.rs](../src/library.rs) persists the attempt flags, including unsuccessful attempts. After 15 seconds in focus the collector records for 90 seconds. [GVA measurements](../src/fps.rs) accept the installation or mount path, stop on a detected focus or monitor change and use the “after” column. **До и после** offers a per-game opt-out and manual retries.

[native_fps.rs](../src/native_fps.rs) tracks successful DXGI and Direct3D 9 Present calls for the selected PID. It uses the busiest swap chain and measures CPU-side intervals. Average FPS is the interval count divided by elapsed seconds. The 1% low is 1,000 divided by the mean duration in milliseconds of the slowest 1% of intervals. For supported latency counters select **PresentMon** manually. Compare runs using the same collector.

Rust FPS runs independently of file tracing. If Windows denies ETW access and **Настройки → Разрешить UAC для FPS** is enabled, the launcher asks to elevate only the [FPS helper](../src/fps_helper.rs). Return to the game after approval. Recording starts after a short delay. The helper returns intervals over a local pipe and stops if the launcher disconnects. Rust FPS discards the result if it detects ETW event loss or reaches a capture limit. In PresentMon mode, the launcher processes the selected game's frame stream with GPU tracking disabled.

The optional [HUD](../src/hud.rs) is a click-through Win32 window. **Настройки → Счётчик в игре** selects one of four corners. During Rust capture it shows approximate one-second FPS and 1% low, independently of the final statistics. It hides outside the selected process and in full-screen or monitor-filling borderless windows.

For new Rust recordings, **Все 90 секунд** toggles the 65–90 s view. Starting at the first Present, [monitor.rs](../src/monitor.rs) counts 100 ns ticks. Only whole intervals starting at or after 65 seconds qualify. A minimum of 300 intervals and 20 seconds is required. [CSV export](BUILD.md).

## Folder compression

The ordinary path keeps actual files on a local NTFS volume. A quick scan uses an LZ4 probe from lz4_flex to skip samples whose compressed length is at least 98% of the original. A deeper scan skips this shortcut. Calibration measures candidate methods on temporary data and checks size, CPU cost and read latency. Access history limits the methods offered for frequently read assets. An estimate may differ from actual allocated space.

[win.rs](../src/win.rs) calls WofSetFileDataLocation with the Windows file provider for XPRESS 4K, 8K, 16K or LZX. Windows implements those encoders and transparent decompression. The module also recognizes ordinary NTFS compression and contains LZNT1 test support. The engine tracks changes and hashes file contents for rollback. Keep its local state until restoration. A game update can rewrite a compressed file.

## GVA1 archive

[GameVault](../vault/src/lib.rs) sorts the source tree, checks paths and requires a new destination outside the tree. It verifies a temporary archive before publication. For managed Steam installations, [storage.rs](../src/storage.rs) also compares the archive with the installation before removing originals. Keep a separate backup.

### Packing

- **По частоте чтения** uses [ranges.rs](../src/ranges.rs) to select the last committed Dokan map for this Steam build, falling back to ETW. The next session replaces the map. Prefetches do not count. At four or more reads, a 32 KiB page gets its own block. The packer skips mismatched file sizes and legacy 256 KiB counters.
- Remaining data uses Dense search with content-defined boundaries up to 256 KiB. Without a usable map this applies to the whole game. **Только максимум** always uses this layout, skipping map input and new Dokan map recording. Startup preloading uses separate history.
- A content-dependent boundary can shorten a window after 32 KiB. Scanning starts 64 bytes before that threshold. A rolling gear value shifts left, adds a byte-dependent constant and tests the low 16 bits. End-of-file and smaller windows can yield shorter blocks.
- BLAKE3 identifies reusable blocks across the directory. Rayon encodes batches in parallel. Output is committed in file order. The worker count starts at half the logical processor count, clamped to 1–6, then considers available RAM and L3.
- [select.rs](../vault/src/select.rs) compares raw bytes and direct compression with reversible byte-lane, modular difference and XOR transforms. Normal mode probes up to 8 KiB, tests three candidates on eligible blocks and requires over 16 bytes of extra savings. Dense can try all 17 transforms, then spends extra search time on the best input. The encoder keeps raw data when compression fails to shrink a block.

### Codec and decoding

[codec.rs](../vault/src/codec.rs) compares direct byte coding with LZ matches starting at four bytes. Normal search checks up to 16 previous candidates. Dense adds a search with up to 32 candidates and a one-byte lookahead, plus a bounded dynamic programming pass. The encoder compares the resulting byte counts. Four streams carry commands, literals, distance classes and extra bits. Repeating the previous distance needs no new distance bits.

The entropy coder chooses raw storage, a repeated byte or range asymmetric numeral systems (rANS). The rANS implementation uses four interleaved states and frequencies normalized to 4,096. The decoder expands the streams, bounds-checks lengths and back-references, reconstructs the original order of byte lanes and checks the block hash.

The container begins with GVA1. Its trailing index records relative UTF-8 paths, original sizes and block descriptions. Each 49-byte descriptor has an offset (u64), original and stored lengths (two u32), a transform tag (u8) and a 32-byte BLAKE3 hash. The footer holds the index hash and its u64 byte length. Integers in the container are little-endian. See the [format notes](../vault/FORMAT.md).

**There is no encryption, password protection or digital signature in GVA1 or GPK1.** Hashes detect corruption. Anyone with the archive can read its paths and extract its contents. Use only trusted archives. Empty directories, access rights, timestamps and alternate NTFS streams are outside GVA1's backup scope.

### Reading a range

[reader.rs](../vault/src/reader.rs) locates the requested range in the index. Independent reads can use two to four file handles per reader. Concurrent requests for the same missing block share one decode. The reader releases the cache lock during disk I/O, decoding and hash verification, then places verified blocks in a bounded LRU cache. Bytes fetched, decoded and returned can differ.

On systems with enough CPU and memory, a large request for uncached compressed blocks can split across two workers at a block boundary. Small reads stay on the calling thread.

[stream.rs](../vault/src/stream.rs) tracks actual GVA records read through Dokan for 45 seconds after the first read. Next time it selects up to 128 distinct records, skipping duplicates, replaced or deleted files and unrequested neighbors on the same 64 KiB page. It reads them in archive-offset order. Warmup uses at most a quarter of the LRU cache, capped at 8 MiB of decoded data. Normal reads can request more.

The adaptive packing map covers the entire session. Each successful base archive read counts once per page it touches, including cache hits. Preloading, internal copies for writes and reads from saved changes contribute nothing. When the tracking tables fill, known ranges continue accumulating hits. A missing entry cannot prove that the game never uses that page. The launcher publishes a new map only after a successful session and checks that the Steam build still matches.

### Windows integration

The GameVault engine runs in user space. [Dokan](../vault/DRIVER.md) 2.x x64 supplies the signed Windows driver. [drivers.rs](../src/drivers.rs) checks that the driver and DLL versions match, are at least 2.3.1.1000 and the service is running. Every launcher path that mounts a GVA for play, including Steam and the cache experiment, requires it. There is no automatic switch to another provider. Ordinary WOF compression and GVA packing, checking and restoration do not require Dokan.

**Настройки** shows the local versions. A user can install the driver once with Windows approval (UAC), check manually for a supported update and choose a read-only test on a specific GVA. The test reads three ranges from a fresh temporary mount. [Launcher updates](../src/updater.rs) have separate controls. On request the launcher downloads the installer, checks its SHA-256 and reports its location for manual installation.

### Game sessions and recovery

- To try an existing archive, select the installed game and use **Архивы → GameVault → Играть из GVA**. For Steam, GameCompress checks the external archive against the installation, temporarily moves the original folder aside, puts a junction to the Dokan mount in its place and restores the folder after exit. It recognizes the mounted executable even when Windows reports a device path without a drive letter. Let GameCompress finish before closing it. **Перенести в GVA** is a separate operation that removes the original files after verification.
- For newly managed Steam archives, the launcher records the index hash after full verification. At launch it locks the archive, checks the size and recomputes the index hash against the footer and saved record. Each decoded block is checked on demand. Older records without an index hash still require a full scan. Restoration and removal retain full-archive checks.
- [play.rs](../src/play.rs) starts `GameCompress.exe --vault dokan-game <archive> <signal> [original]` with a session-specific signal path. This internal command combines the base archive with [saved changes](../vault/src/changes.rs). The launcher manages the mount, game process and shutdown.
- Reads use offsets and lengths requested through Dokan. The [writable volume](../vault/src/dokan/writable.rs) starts with previous changes extracted into a working directory under `Game.gva.changes`. On the first write to a base file, GameVault copies that file into the working tree. New files go there too. Allow enough space for the full size of each modified file.
- After the volume stops, the worker stores and verifies new and modified files and deletion records in `Game.gva.changes/session.gva`, tied to the base index. The base archive stays unchanged. External saves need their own backup.
- Keep both archives together. `GameCompress.exe --vault unpack-game Game.gva Restored` extracts the combined view into a new folder. `unpack` and `verify` operate on the base. Steam restoration retains the changes folder as a backup. If repacking produces the same archive, move that backup to a separate location after checking the restored files.
- If `pending.txt` remains after a failure, keep it, the working directory it names, the archives, any originals and `RECOVERY.txt`. A new session or merged restore can be blocked until the interrupted session is resolved. Preserve these files before attempting recovery.

### Scope of testing and older adapters

**How to Fish** launched successfully from GVA through Dokan. The [measurements and test conditions](BENCHMARKS.md#en) apply only to this test. They do not establish compatibility with online play or anti-cheat systems. Restore the ordinary Steam installation before updating it.

The older [Cloud Files and local copy](../vault/src/vfs.rs) and [WinFsp](../vault/src/rangefs.rs) experiments are accessible through legacy CLI commands only. [port.rs](../vault/src/port.rs) accepts binary requests over standard input and output without mounting a volume.

## GPK1 single-file tool

[GamePack](../pack/src/main.rs) samples one file and selects a block size, search depth and thread budget. Its [independent codec](../pack/src/codec.rs) supports raw bytes, LZ-style matches, delta plus matches and constant-byte runs. Each record has a mode and stored length. Unpacking checks output bounds, reconstructs deltas when present and verifies a whole-file BLAKE3 digest. A GPK1 file is not a mountable GVA1 archive.

## Integration tools

Cargo manifests and lockfiles describe the Rust dependency graph. windows-sys provides Win32 and GDI+ bindings. winreg reads registry values. serde and serde_json handle profiles and reports. csv parses frame data. walkdir, tempfile and anyhow support traversal, staging and error reporting. The installer uses NSIS, and PowerShell assembles distributions. [Build instructions and CLI examples](BUILD.md) explain how to run each tool.
