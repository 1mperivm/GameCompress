use super::Provider;
use crate::library;
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

fn vault(action: &str, source: &Path, destination: &Path) -> Result<()> {
    let output = crate::vault_command()?
        .arg(action)
        .arg(source)
        .arg(destination)
        .output()?;
    ensure!(
        output.status.success(),
        "{action} failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn files(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let mut result = BTreeMap::new();
    for entry in walkdir::WalkDir::new(root).min_depth(1) {
        let entry = entry?;
        if !entry.file_type().is_dir() {
            let name = entry.path().strip_prefix(root)?.to_owned();
            let data = fs::read(entry.path()).with_context(|| format!("Reading {name:?}"))?;
            result.insert(name, data);
        }
    }
    Ok(result)
}

fn session(root: &Path, archive: &Path, play: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let (mut provider, mount) = Provider::start(archive, Some(root), &Default::default())?;
    let result = play(&mount);
    provider.finish()?;
    ensure!(
        !mount.try_exists()?,
        "Mount left behind at {}",
        mount.display()
    );
    result
}

#[test]
#[ignore = "Child process used only by mounted_process"]
fn mounted_child() {
    if env::var_os("GAMECOMPRESS_WAIT_FOR_PARENT").is_some() {
        use std::io::Read;
        let _ = std::io::stdin().read(&mut [0]);
    }
}

// Unlike a file read, launching a PE on a directory-mounted volume can give
// QueryFullProcessImageNameW a native NT path even with zero flags.
#[test]
#[ignore = "Dokan, private test EXE and temporary junction, no Steam or game"]
fn mounted_process() -> Result<()> {
    use std::{os::windows::process::CommandExt, process::Stdio};
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    let Some(t) = isolated_fixture("play::session_tests::mounted_process")? else {
        return Ok(());
    };
    let root = t.path().join("Test game");
    let exe = root.join(r"Nested\Fixture Test.exe");
    fs::create_dir_all(exe.parent().unwrap())?;
    fs::copy(env::current_exe()?, &exe)?;
    let archive = t.path().join("process.gva");
    vault("pack", &root, &archive)?;
    session(&root, &archive, |mount| {
        let swap = super::Swap::attach(&root, mount)?;
        let mut child = Command::new(&exe)
            .creation_flags(CREATE_NO_WINDOW)
            .env("GAMECOMPRESS_WAIT_FOR_PARENT", "1")
            .args(["--ignored", "--exact", "play::session_tests::mounted_child"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let pid = child.id();
        let paths = [root.as_path(), mount];
        let image = library::image(pid);
        let found = library::find_pid(&paths);
        let matches = image.as_ref().is_some_and(|p| {
            paths.iter().any(|r| library::under(p, r))
                && !library::under(p, &root.join("unrelated"))
        });
        drop(child.stdin.take());
        ensure!(child.wait()?.success(), "Test EXE failed");
        ensure!(
            found == Some(pid) && matches,
            "Image {image:?}, found {found:?}, expected {pid}"
        );
        ensure!(library::find_pid(&paths) == Some(0), "Stale game PID");
        swap.restore()?;
        Ok(())
    })?;
    ensure!(exe.is_file() && !root.is_symlink(), "Original not restored");
    Ok(())
}

#[test]
#[ignore = "Uses a temporary Dokan mount and the launcher's worker"]
fn large_random_read() -> Result<()> {
    use std::{
        io::{Read, Seek, SeekFrom},
        os::windows::fs::OpenOptionsExt,
        sync::mpsc,
        time::Duration,
    };
    let Some(t) = isolated_fixture("play::session_tests::large_random_read")? else {
        return Ok(());
    };
    let input = t.path().join("input");
    fs::create_dir(&input)?;
    let seed = t.path().file_name().unwrap().to_string_lossy();
    let data: Vec<_> = seed
        .as_bytes()
        .iter()
        .copied()
        .cycle()
        .take(16 << 20)
        .collect();
    let arc = t.path().join("map.gva");
    fs::write(input.join("map.resource"), &data)?;
    vault("pack", &input, &arc)?;
    let (mut provider, view) = Provider::start(&arc, Some(&input), &Default::default())?;
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::spawn(move || -> Result<()> {
        let mut f = fs::File::options()
            .read(true)
            .custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_RANDOM_ACCESS)
            .open(view.join("map.resource"))?;
        for p in [5_000_000, 0, data.len() - 4096] {
            f.seek(SeekFrom::Start(p as u64))?;
            let mut buf = [0; 4096];
            f.read_exact(&mut buf)?;
            ensure!(buf == data[p..p + 4096], "Random read mismatch");
        }
        drop(f);
        let _ = tx.send(());
        Ok(())
    });
    let finished = rx.recv_timeout(Duration::from_secs(12));
    let cleanup = provider.finish();
    worker.join().unwrap()?;
    finished?;
    cleanup?;
    Ok(())
}

#[test]
#[ignore = "Dokan profile and verified hybrid re-pack in a disposable game folder"]
fn read_profile_roundtrip() -> Result<()> {
    use std::{
        io::{Read, Seek, SeekFrom},
        os::windows::fs::OpenOptionsExt,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_RANDOM_ACCESS;
    let Some(t) = isolated_fixture("play::session_tests::read_profile_roundtrip")? else {
        return Ok(());
    };
    let root = t.path().join("input");
    fs::create_dir(&root)?;
    let g = library::Game {
        root: root.clone(),
        ..Default::default()
    };
    let source = root.join("World.Bin");
    let bytes = (0..=250u8).cycle().take(2 << 20).collect::<Vec<_>>();
    fs::write(&source, &bytes)?;
    let base = t.path().join("initial.gva");
    let hybrid = t.path().join("hybrid.gva");
    vault("pack", &root, &base)?;
    let (mut provider, mount) = Provider::open(&base, Some(&root), &Default::default(), true)?;
    {
        let mut f = fs::File::options()
            .read(true)
            .custom_flags(FILE_FLAG_RANDOM_ACCESS)
            .open(mount.join("World.Bin"))?;
        // Distinct pages, all inside the same 32 KiB range. Re-reading one
        // page could be serviced by the Windows cache without calling Dokan.
        for i in [3, 0, 6, 1, 7, 2, 5, 4] {
            let at = 1024 * 1024 + i * 4096;
            f.seek(SeekFrom::Start(at as u64))?;
            let mut buf = [0; 4096];
            f.read_exact(&mut buf)?;
            assert_eq!(buf[..], bytes[at..at + 4096]);
        }
    }
    provider.finish()?;
    let path = crate::ranges::session_path(&g).unwrap();
    crate::ranges::publish(&provider._dir.path().join("ranges.json"), &path)?;
    let heat: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    println!("{heat}");
    ensure!(
        heat["world.bin"]["regions_32k"]["32"]
            .as_u64()
            .unwrap_or_default()
            > 0,
        "Missing requested page"
    );
    crate::storage::vault("pack", &root, &hybrid, &g)?;
    crate::storage::vault("compare-install", &hybrid, &root, &g)?;
    Ok(())
}

fn isolated_fixture(test_name: &str) -> Result<Option<tempfile::TempDir>> {
    // Isolate both Dokan mounts and access history. Setting LOCALAPPDATA
    // on a child keeps concurrent tests and the user's profile untouched.
    const HOME: &str = "GAMECOMPRESS_SESSION_TEST_HOME";
    let Some(home) = env::var_os(HOME) else {
        let dir = tempfile::tempdir()?;
        let status = Command::new(env::current_exe()?)
            .args(["--ignored", "--exact", test_name, "--nocapture"])
            .env(HOME, dir.path())
            .env("LOCALAPPDATA", dir.path())
            .env_remove("GAMEVAULT_HEAT")
            .env_remove("GAMEVAULT_COVERED")
            .env_remove("GAMEVAULT_DENSE")
            .env_remove("GAMEVAULT_PROFILE")
            .status()?;
        ensure!(status.success(), "Isolated Dokan test failed ({status})");
        ensure!(
            dir.path().join("GameVault").is_dir(),
            "Test did not mount a volume"
        );
        return Ok(None);
    };
    ensure!(
        env::var_os("LOCALAPPDATA") == Some(home.clone()),
        "Unexpected test profile"
    );
    Ok(Some(tempfile::tempdir_in(home)?))
}

#[test]
#[ignore = "Requires Dokan and the launcher's worker"]
fn startup_cache() -> Result<()> {
    let Some(dir) = isolated_fixture("play::session_tests::startup_cache")? else {
        return Ok(());
    };
    let root = dir.path().join("Cache test");
    let archive = dir.path().join("startup.gva");
    let layer = archive.with_extension("gva.changes").join("session.gva");
    let hot = "startup.resource";
    let cold = "background.resource";
    fs::create_dir(&root)?;
    let seed = dir.path().file_name().unwrap().to_string_lossy();
    let resource = |name: &str| {
        format!("{seed}-{name}")
            .bytes()
            .cycle()
            .take(1 << 20)
            .collect::<Vec<_>>()
    };
    let original = resource(hot);
    let background = resource(cold);
    fs::write(root.join(hot), &original)?;
    fs::write(root.join(cold), &background)?;
    vault("pack", &root, &archive)?;
    let base = fs::read(&archive)?;

    session(&root, &archive, |mount| {
        let first = mount.join(hot);
        for _ in 0..3 {
            ensure!(fs::read(&first)? == original, "Initial read mismatch");
        }
        Ok(())
    })
    .context("Collecting startup reads")?;
    ensure!(!layer.try_exists()?, "Training created a save layer");

    let mut edited = original.clone();
    edited[12345] ^= 0xff;
    // Dokan warms the reader's page cache without changing file attributes.
    let (mut provider, mount) = Provider::start(&archive, Some(&root), &Default::default())?;
    let edit = (|| -> Result<()> {
        let first = mount.join(hot);
        ensure!(fs::read(&first)? == original, "Prepared bytes differ");
        fs::OpenOptions::new()
            .write(true)
            .open(&first)?
            .write_all(&edited)?;
        ensure!(
            fs::read(&first)? == edited,
            "Prepared file rejected changes"
        );
        Ok(())
    })();
    let (ok, log, err) = provider.stop_and_report()?;
    println!("GameVault: {log}");
    ensure!(ok && err.is_empty(), "Dokan session failed: {err} {log}");
    ensure!(!mount.try_exists()?, "Dokan mount left behind");
    edit.context("Reading and editing a prepared file")?;
    // The volume stats may precede the final unmount status line.
    let metric = |key: &str| {
        log.split_whitespace()
            .rev()
            .find_map(|s| s.strip_prefix(key)?.parse::<u64>().ok())
    };
    ensure!(
        metric("errors=") == Some(0) && metric("cleaned=") == Some(1),
        "Unexpected Dokan shutdown report: {log}"
    );
    ensure!(
        metric("warmed=").is_some_and(|n| n > 0 && n <= original.len() as u64),
        "Expected warmup within the trained resource: {log}"
    );
    ensure!(layer.is_file(), "Changes to prepared file were not saved");

    session(&root, &archive, |mount| {
        ensure!(fs::read(mount.join(hot))? == edited, "Stale startup data");
        ensure!(
            fs::read(mount.join(cold))? == background,
            "Unused resource changed"
        );
        Ok(())
    })
    .context("Reopening the saved change")?;
    ensure!(
        fs::read(root.join(hot))? == original,
        "Original file changed"
    );
    ensure!(
        fs::read(root.join(cold))? == background,
        "Unused file changed"
    );
    ensure!(
        fs::read(&archive)? == base,
        "Startup cache changed the archive"
    );
    Ok(())
}

#[test]
#[ignore = "Requires Dokan and the launcher's worker"]
fn replace_on_save() -> Result<()> {
    use std::io::{Seek, SeekFrom};

    let Some(dir) = isolated_fixture("play::session_tests::replace_on_save")? else {
        return Ok(());
    };
    let root = dir.path().join("Test game");
    let archive = dir.path().join("game.gva");
    let restored = dir.path().join("Restored game");
    let slot = Path::new(r"Saves\slot.sav");
    let temp = slot.with_extension("tmp");
    fs::create_dir_all(root.join("Saves"))?;
    fs::write(root.join(slot), b"previous save")?;
    let original = files(&root)?;
    vault("pack", &root, &archive)?;
    let base = fs::read(&archive)?;
    let mut bytes: Vec<u8> = (0..=250).cycle().take(128 * 1024 + 97).collect();

    session(&root, &archive, |mount| {
        let destination = mount.join(slot);
        let pending = mount.join(&temp);
        let mut f = fs::File::create_new(&pending)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        ensure!(
            fs::read(&destination)? == original[slot],
            "Pending save changed the existing slot"
        );
        fs::rename(&pending, &destination).context("Replacing the existing save")?;
        ensure!(!pending.try_exists()?, "Temporary save leaked after rename");
        ensure!(fs::read(&destination)? == bytes, "Incomplete replacement");

        // Simulate periodic checkpoint updates, including a page boundary.
        let mut f = fs::OpenOptions::new().write(true).open(&destination)?;
        for offset in [32_768usize, 65_534, 98_304] {
            let patch = (offset as u64).to_le_bytes();
            f.seek(SeekFrom::Start(offset as u64))?;
            f.write_all(&patch)?;
            f.sync_all()?;
            bytes[offset..offset + patch.len()].copy_from_slice(&patch);
            ensure!(
                fs::read(&destination)? == bytes,
                "Checkpoint mismatch at offset {offset}"
            );
        }
        bytes.truncate(98_317);
        f.set_len(bytes.len() as u64)?;
        f.sync_all()?;
        drop(f);
        ensure!(fs::read(&destination)? == bytes, "Truncated save differs");
        Ok(())
    })
    .context("Replacing, updating and truncating a save")?;

    let expected = BTreeMap::from([(slot.to_owned(), bytes)]);
    session(&root, &archive, |mount| {
        ensure!(files(mount)? == expected, "Remounted save differs");
        Ok(())
    })?;
    vault("unpack-game", &archive, &restored)?;
    ensure!(files(&restored)? == expected, "Restored save differs");
    ensure!(files(&root)? == original, "Original save changed");
    ensure!(fs::read(&archive)? == base, "Base archive changed");
    Ok(())
}

#[test]
#[ignore = "Requires Dokan and the launcher's worker"]
fn saves_across_sessions() -> anyhow::Result<()> {
    let Some(dir) = isolated_fixture("play::session_tests::saves_across_sessions")? else {
        return Ok(());
    };
    let root = dir.path().join("Test game");
    let archive = dir.path().join("game.gva");
    let layer = archive.with_extension("gva.changes").join("session.gva");
    let restored = dir.path().join("Restored game");
    let settings = Path::new(r"Data\settings.ini");
    let removed = Path::new(r"Data\obsolete.dat");
    let slot = Path::new(r"Saves\Player one\slot.sav");
    let extra = Path::new(r"Saves\Player one\checkpoint.sav");
    fs::create_dir_all(root.join("Data"))?;
    let unique = dir.path().file_name().unwrap().to_string_lossy();
    fs::write(
        root.join(r"Data\untouched.pak"),
        unique.as_bytes().repeat(8192),
    )?;
    fs::write(root.join(settings), b"level=01")?;
    fs::write(root.join(removed), b"obsolete")?;
    let original = files(&root)?;
    vault("pack", &root, &archive)?;
    let base = fs::read(&archive)?;

    session(&root, &archive, |mount| {
        ensure!(files(mount)? == original, "Incorrect initial contents");
        Ok(())
    })
    .context("Read-only session")?;
    ensure!(
        !layer.try_exists()?,
        "Read-only session created a save layer"
    );

    let mut expected = original.clone();
    expected.insert(settings.to_owned(), b"level=02".to_vec());
    expected.remove(removed);
    expected.insert(slot.to_owned(), b"first save".to_vec());
    session(&root, &archive, |mount| {
        ensure!(
            fs::read(mount.join(settings))? == b"level=01",
            "Wrong settings"
        );
        // Overwrite in place, preserving the original file length.
        fs::OpenOptions::new()
            .write(true)
            .open(mount.join(settings))?
            .write_all(b"level=02")?;
        fs::remove_file(mount.join(removed))?;
        fs::create_dir_all(mount.join(slot).parent().unwrap())?;
        fs::write(mount.join(slot), &expected[slot])?;
        ensure!(files(mount)? == expected, "First session contents");
        Ok(())
    })
    .context("First writable session")?;
    let first = fs::read(&layer).context("First session did not persist changes")?;
    ensure!(!first.is_empty(), "Empty save layer");
    let unchanged = fs::metadata(&layer)?.modified()?;
    session(&root, &archive, |mount| {
        ensure!(files(mount)? == expected, "Saved session changed");
        Ok(())
    })?;
    ensure!(
        fs::metadata(&layer)?.modified()? == unchanged && fs::read(&layer)? == first,
        "Reading settings should not repack the saves"
    );

    session(&root, &archive, |mount| {
        ensure!(
            files(mount)? == expected,
            "First session changes did not survive"
        );
        expected.insert(slot.to_owned(), b"updated progress".to_vec());
        expected.insert(extra.to_owned(), b"new checkpoint".to_vec());
        fs::write(mount.join(slot), &expected[slot])?;
        fs::write(mount.join(extra), &expected[extra])?;
        ensure!(files(mount)? == expected, "Second session contents");
        Ok(())
    })
    .context("Second writable session")?;
    let second = fs::read(&layer)?;
    ensure!(second != first, "Second session did not update the layer");
    vault("unpack-game", &archive, &restored)?;
    ensure!(
        files(&restored)? == expected,
        "Restore diverged from the game view"
    );
    ensure!(
        fs::read(&layer)? == second,
        "Restore changed the save layer"
    );
    ensure!(files(&root)? == original, "Original installation changed");
    ensure!(fs::read(&archive)? == base, "Base archive changed");
    Ok(())
}
