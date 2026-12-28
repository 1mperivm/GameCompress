# How GameCompress works

[Русский](INTERNALS.ru.md) · [Project](../README.md) · [Build](BUILD.md)

GameCompress, GameVault and GamePack are Windows executables written in Rust. The project includes the source for both custom codecs. Native Windows services, PresentMon, optional WinFsp and the NSIS installer are separate components.

## From the library to a decision

1. [library.rs](../src/library.rs) builds game entries. [chain.rs](../src/chain.rs) resolves shortcuts, snapshots processes and follows launcher handoffs. A process seen later may be a candidate, particularly if another store was already running. A time match alone can be ambiguous.
2. [protection.rs](../src/protection.rs) checks recognizable markers. [exclusions.rs](../src/exclusions.rs) and [engine.rs](../src/engine.rs) narrow the file set. The launcher can block monitoring or modification. It does not provide an anti-cheat bypass. Avoid virtualizing services and protected games.
3. [monitor.rs](../src/monitor.rs) uses ETW via ferrisetw and a separate PresentMon process. It associates events with a process, builds file-use history and parses CSV frames. FPS is frame count divided by measured seconds. The 1% low is 1,000 divided by the mean duration in milliseconds of the slowest 1% of frames. A latency counter is reported only when supported. It cannot replace an external input-to-display measurement.
4. [display.rs](../src/display.rs) records the display choice and estimates a frame budget. [tuning.rs](../src/tuning.rs) describes the hardware profile shared with the tools. It includes logical processors, physical and available RAM, L3 size, display and frame metrics and measured storage performance. L3 size limits software budgets. No data is pinned to a CPU cache. RAM timing registers are not read.
5. [discovery.rs](../src/discovery.rs), [recording.rs](../src/recording.rs) and [resources.rs](../src/resources.rs) handle launcher-specific resource discovery, process activity, local inventories and update indications. Majestic support is experimental. It does not make every third-party launcher compatible.

## Folder compression

The ordinary path keeps actual files on a local NTFS volume. A quick scan uses an LZ4 probe from lz4_flex to skip samples whose compressed length is at least 98% of the original. A deeper scan skips this shortcut. Calibration measures candidate methods on temporary data and checks size, CPU cost and read latency. Access history limits the methods offered for frequently read assets. An estimate may differ from actual allocated space.

[win.rs](../src/win.rs) calls WofSetFileDataLocation with the Windows file provider for XPRESS 4K, 8K, 16K or LZX. Windows implements those encoders and transparent decompression. The module also recognizes ordinary NTFS compression and contains LZNT1 test support. The engine tracks changes and hashes file contents for rollback. Keep its local state until restoration. A game update can rewrite a compressed file.

## GVA1 archive

[GameVault](../vault/src/main.rs) walks and sorts the source tree, rejects invalid paths and requires a new destination outside that tree. It builds a temporary archive, verifies its contents and publishes the result. The launcher can separately manage Steam storage through [storage.rs](../src/storage.rs). That workflow can remove originals after verification. A separate backup is essential.

### Packing

- The adaptive mode samples data to choose a block limit. Read counts refer to 256 KiB regions. At 4–15 hits the window is capped at 16 KiB, at 16 or more at 8 KiB. Fully observed cold regions can use up to 256 KiB. Dense mode starts with a 256 KiB ceiling and ignores heat history.
- A content-dependent boundary can shorten a window after 32 KiB. Scanning starts 64 bytes before that threshold. A rolling gear value shifts left, adds a byte-dependent constant and tests the low 16 bits. End-of-file and smaller windows can yield shorter blocks.
- BLAKE3 identifies reusable blocks across the directory. Rayon encodes batches in parallel. Output is committed in file order. The worker count starts at half the logical processor count, clamped to 1–6, then considers available RAM and L3.
- The encoder compares original bytes and compressed data. For eligible blocks it scores byte-lane layouts and modular differences on up to 8 KiB and fully tries the best two. A transformed payload must save more than 16 additional bytes. The reader also supports XOR prediction. These transforms are reversible.

### Codec and decoding

[codec.rs](../vault/src/codec.rs) compares direct byte coding with an LZ-style parse. A 65,536-entry hash head and predecessor links let it inspect up to 16 previous candidates. Matches start at four bytes. The stream can reuse the previous distance. Commands, literal bytes, distance classes and extra length/distance bits are separated. Extra data can also use bit packing.

The entropy coder chooses raw storage, a repeated byte or range asymmetric numeral systems (rANS). The rANS implementation uses four interleaved states and frequencies normalized to 4,096. The decoder expands the streams, bounds-checks lengths and back-references, reconstructs the original order of byte lanes and checks the block hash.

The container begins with GVA1. Its trailing index records relative UTF-8 paths, original sizes and block descriptions. Each 49-byte descriptor has an offset (u64), original and stored lengths (two u32), a transform tag (u8) and a 32-byte BLAKE3 hash. The footer holds the index hash and its u64 byte length. Integers in the container are little-endian. See the [format notes](../vault/FORMAT.md).

**There is no encryption, password protection or digital signature in GVA1 or GPK1.** Hashes detect corruption. Anyone with the archive can read its paths and extract its contents. Use only trusted archives. Empty directories, access rights, timestamps and alternate NTFS streams are outside GVA1's backup scope.

### Reading a range

[reader.rs](../vault/src/reader.rs) uses the index to find the block containing the requested offset. It decodes missing intersecting blocks, verifies them and copies only the requested span. A bounded least-recently-used cache is keyed by block hash. For a read spanning two blocks, a warm first block means only the second block needs decoding. Stored bytes fetched, decoded bytes and bytes returned can differ.

[stream.rs](../vault/src/stream.rs) provides a directory tree, counters and optional history. [vfs.rs](../vault/src/vfs.rs) uses Cloud Files, which may request more data than the game reads. [port.rs](../vault/src/port.rs) serves binary requests over local standard input and output. [rangefs.rs](../vault/src/rangefs.rs) loads an optional WinFsp runtime for an experimental read adapter. The Rust code serves requests in user space. No custom kernel driver ships with this repository.

The cache trial in [play.rs](../src/play.rs) compares the original installation before mounting. The current design stages small writable files on NTFS and exposes the large resource directory through a temporary junction. Resource content is immutable and selected existing small settings files use separate copies. New files inside the virtual volume are unsupported. Windows can still read ahead. Do not rely on this path for updates or online play. See [the failed multiplayer trial](BENCHMARKS.md).

## GPK1 single-file tool

[GamePack](../pack/src/main.rs) samples one file and selects a block size, search depth and thread budget. Its [independent codec](../pack/src/codec.rs) supports raw bytes, LZ-style matches, delta plus matches and constant-byte runs. Each record has a mode and stored length. Unpacking checks output bounds, reconstructs deltas when present and verifies a whole-file BLAKE3 digest. A GPK1 file is not a mountable GVA1 archive.

## Integration tools

The three Cargo manifests and lockfiles pin the Rust dependency graph. windows-sys provides Win32 and GDI+ bindings. winreg reads registry values. serde and serde_json handle profiles and reports. csv parses frame data. walkdir, tempfile and anyhow support traversal, staging and error reporting. The installer uses NSIS, and PowerShell assembles distributions. [Build instructions and CLI examples](BUILD.md) explain how to run each tool.
