use super::*;
use engine::{Job, Work};
use std::fs;
#[test]
fn detect() {
    let games = library::discover(vec![]);
    println!(
        "Games {} · monitors {:?} · L3 {} MiB",
        games.len(),
        display::all(),
        tuning::cache() / 1048576
    );
    for g in games.iter().filter(|g| g.steam == Some(730)) {
        println!("CS2 {:?}", display::cs2(g));
    }
    let rows = library::hardware().unwrap();
    println!("{:?}", rows);
}
#[test]
fn sensitivity() {
    let mut g = library::Game::default();
    let mut s = monitor::Stats::default();
    s.avg = 90.;
    s.screen.hz = 240.;
    g.before = Some(s);
    assert!((display::budget(&g).0 - 1000. / 90.).abs() < 0.001);
    g.before.as_mut().unwrap().screen.hz = 60.;
    assert!((display::budget(&g).0 - 1000. / 60.).abs() < 0.001);
}
#[test]
fn reversible() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("Тест игры");
    fs::create_dir(&p).unwrap();
    let input = b"repeat records 10x 20y 30z".repeat(90000);
    let main = p.join("main.bin");
    fs::write(&main, &input).unwrap();
    fs::write(p.join("save.sav"), &input).unwrap();
    fs::write(p.join("shared.bin"), &input).unwrap();
    fs::hard_link(p.join("shared.bin"), dir.path().join("other.bin")).unwrap();
    let mut game = library::Game {
        root: p.clone(),
        name: "Тест".into(),
        ..Default::default()
    };
    let w = Work {
        cancel: &Default::default(),
        notify: &|s| println!("{s}"),
    };
    let res = engine::run(&mut game, Job::Scan, &w).unwrap();
    println!("{res} · {}", serde_json::to_string(&game.plan).unwrap());
    assert_eq!(game.plan.as_ref().unwrap().trials.len(), 5);
    assert_eq!(game.plan.as_ref().unwrap().candidates, input.len() as u64);
    // Проверка механики независимо от шумных результатов скоростной пробы.
    game.plan.as_mut().unwrap().selected = Some(2);
    let msg = engine::run(&mut game, Job::Pack, &w).unwrap();
    println!("{msg}");
    assert!(game.changed());
    assert!(game.size_after < game.size_before);
    assert_eq!(win::mode(&main).unwrap(), win::Mode::Wof(2));
    assert_eq!(win::mode(&p.join("save.sav")).unwrap(), win::Mode::Plain);
    assert_eq!(win::mode(&p.join("shared.bin")).unwrap(), win::Mode::Plain);
    assert_eq!(fs::read(&main).unwrap(), input);
    engine::run(&mut game, Job::Undo, &w).unwrap();
    assert!(!game.changed());
    assert_eq!(win::mode(&main).unwrap(), win::Mode::Plain);
    assert_eq!(fs::read(&main).unwrap(), input);
}
#[test]
#[ignore = "Read-only comparison on a local game, isolated profile required"]
fn local_comparison() {
    let path = std::env::var_os("GC_COMPARE_ROOT").unwrap();
    let mut g = library::Game {
        root: path.into(),
        ..Default::default()
    };
    engine::run(
        &mut g,
        Job::Deep,
        &Work {
            cancel: &Default::default(),
            notify: &|_| {},
        },
    )
    .unwrap();
    let p = g.plan.as_ref().unwrap();
    let d = p.deep.as_ref().unwrap();
    println!(
        "files={} skipped={} errors={} size={} candidates={} uniform={:?} best={} target={} counts={:?}",
        p.files, p.skipped, p.errors, p.size, p.candidates, d.uniform, d.best, d.target, d.count
    );
    for t in &p.trials {
        println!(
            "{} {:.1} MiB/s p95 {:.2} us CPU {:.1}",
            t.name, t.speed, t.p95, t.cpu
        )
    }
    assert!(d.best <= *d.uniform.iter().min().unwrap());
    assert_eq!(p.size, engine::total(&g.root).unwrap());
}
#[test]
fn observation_rules() {
    let mut g = library::Game {
        steam: Some(730),
        watch: true,
        ..Default::default()
    };
    g.refresh_guard();
    assert_eq!(g.guard.as_deref(), Some("VAC"));
    assert!(g.watch && g.cold() && !g.enough());
    g.coverage = 7200;
    g.first_seen = 1;
    g.passes = 2;
    assert!(!g.enough());
    g.passes = 3;
    assert!(g.enough());
    g.limited = true;
    assert!(!g.enough());
    g.fault = Some("test".into());
    g.refresh_guard();
    assert!(!g.watch);
    assert!(protection::crash(0xc0000005) && !protection::crash(1));
    assert!(protection::is_checker("BEService.exe"));
    assert!(!protection::is_checker("cs2.exe"));
}
#[test]
#[ignore = "ETW integration using only this test process and a scratch folder"]
fn native_trace() {
    let d = tempfile::tempdir().unwrap();
    let mut g = library::Game {
        root: d.path().to_owned(),
        ..Default::default()
    };
    let p = d.path().join("scratch.bin");
    fs::write(&p, vec![42; 65536]).unwrap();
    let Some(w) = monitor::Watcher::start(&g, std::process::id()) else {
        println!("ETW_UNAVAILABLE");
        return;
    };
    std::thread::sleep(std::time::Duration::from_millis(300));
    for _ in 0..12 {
        fs::read(&p).unwrap();
    }
    std::thread::sleep(std::time::Duration::from_secs(2));
    w.stop(&mut g).unwrap();
    println!("ETW reads={} tracked={}", g.reads, g.observed);
    assert!(g.reads > 0);
}
#[test]
fn workshop_inventory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(r"steamapps\common\demo");
    let ws = dir.path().join(r"steamapps\workshop\content\77001");
    for folder in [&root, &ws.join("123"), &ws.join("456")] {
        fs::create_dir_all(folder).unwrap()
    }
    let data = b"map chunk, valid".repeat(65536);
    fs::write(root.join("game.bin"), &data).unwrap();
    fs::write(root.join("save.sav"), &data).unwrap();
    fs::write(ws.join(r"123\map.vpk"), &data).unwrap();
    fs::write(ws.join(r"456\map.vpk"), &data).unwrap();
    let mut g = library::Game {
        name: "sample".into(),
        root,
        steam: Some(77001),
        coverage: 8000,
        passes: 3,
        first_seen: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 1,
        ..Default::default()
    };
    let hits = std::collections::BTreeMap::from([(
        r"@workshop\123\map.vpk",
        monitor::Heat {
            reads: 2,
            windows: 1,
            ..Default::default()
        },
    )]);
    library::save(&g.file("heat"), &hits).unwrap();
    let w = Work {
        cancel: &Default::default(),
        notify: &|_| {},
    };
    engine::run(&mut g, Job::Scan, &w).unwrap();
    let report = fs::read_to_string(g.file("inventory.csv")).unwrap();
    assert!(
        report.contains("save.sav")
            && report.contains(r"123\map.vpk")
            && report.contains(r"456\map.vpk")
    );
    let mut maps = g.workshop().unwrap();
    library::save(&library::home().join("games.json"), &vec![g]).unwrap();
    engine::run(&mut maps, Job::Scan, &w).unwrap();
    let plan = maps.plan.as_ref().unwrap();
    assert_eq!(plan.classes, [0, 1, 0, 0]);
    assert_eq!(plan.protected, 1);
    assert_eq!(plan.candidates, data.len() as u64);
}

#[test]
#[ignore = "Read-only source. Compress, compare and restore a newly created disposable copy only."]
fn installed_folder_roundtrip() -> anyhow::Result<()> {
    use std::{io::Read, path::Path};
    fn fingerprint(p: &Path) -> anyhow::Result<blake3::Hash> {
        let mut f = fs::File::open(p)?;
        let mut h = blake3::Hasher::new();
        let mut b = vec![0; 262144];
        loop {
            let n = f.read(&mut b)?;
            if n == 0 {
                break;
            }
            h.update(&b[..n]);
        }
        Ok(h.finalize())
    }
    let source =
        std::path::PathBuf::from(std::env::var_os("GC_COMPARE_ROOT").expect("GC_COMPARE_ROOT"));
    let temp = tempfile::Builder::new()
        .prefix("GameCompress-QA-")
        .tempdir()?;
    let root = temp.path().join("Installed");
    fs::create_dir(&root)?;
    let mut list = vec![];
    for e in walkdir::WalkDir::new(&source).follow_links(false) {
        let e = e?;
        anyhow::ensure!(!e.file_type().is_symlink(), "Link");
        if !e.file_type().is_file() {
            continue;
        }
        let p = root.join(e.path().strip_prefix(&source)?);
        fs::create_dir_all(p.parent().unwrap())?;
        fs::copy(e.path(), &p)?;
        let expected = fingerprint(e.path())?;
        assert_eq!(fingerprint(&p)?, expected);
        list.push((p, expected));
    }
    let mut game = library::Game {
        root: root.clone(),
        name: "How to Fish".into(),
        ..Default::default()
    };
    let w = Work {
        cancel: &Default::default(),
        notify: &|_| {},
    };
    let before = engine::total(&root)?;
    let result = engine::run(&mut game, Job::Scan, &w)?;
    println!("quick={result}");
    let scan = game.plan.as_ref().unwrap();
    println!(
        "recommended={:?} distribution={:?}",
        scan.selected,
        scan.distribution()
    );
    for row in &scan.trials {
        println!(
            "mode={} saved={:.2}% speed={:.1} p95_us={:.2}",
            row.name,
            row.saved * 100.,
            row.speed,
            row.p95
        )
    }
    if !scan.applicable() || std::env::var_os("GC_COMPARE_READY").is_some() {
        println!("Testing the explicit full comparison.");
        engine::run(&mut game, Job::Deep, &w)?;
    }
    let p = game.plan.as_ref().unwrap();
    anyhow::ensure!(p.applicable(), "No recommendation");
    let result = engine::run(&mut game, Job::Pack, &w)?;
    let after = engine::total(&root)?;
    let mut counts = [0usize; 5];
    let mut actual = 0;
    for (p, expected) in &list {
        assert_eq!(fingerprint(p)?, *expected);
        actual += win::stored_bytes(p)?;
        match win::mode(p)? {
            win::Mode::Wof(k) => counts[k as usize + 1] += 1,
            _ => counts[0] += 1,
        }
    }
    println!(
        "pack={result} verified={} before={before} after={after} allocated_sum={actual} counts={counts:?}",
        list.len()
    );
    assert_eq!(after, actual);
    assert_eq!(game.size_before, Some(before));
    assert_eq!(game.size_after, Some(after));
    assert!(after < before);
    if let Some(flag) = std::env::var_os("GC_COMPARE_READY") {
        use std::io::Write;
        let flag = std::path::PathBuf::from(flag);
        let mut f = fs::File::create_new(&flag)?;
        f.write_all(root.to_string_lossy().as_bytes())?;
        f.sync_all()?;
        drop(f);
        while flag.exists() {
            std::thread::sleep(std::time::Duration::from_secs(1))
        }
        // Keep the entire fixture for inspection if the game wrote anything.
        if walkdir::WalkDir::new(&root)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
            .count()
            != list.len()
            || list
                .iter()
                .any(|(p, expected)| fingerprint(p).ok() != Some(*expected))
        {
            let kept = temp.keep();
            anyhow::bail!("Game changed files. Preserved {}", kept.display())
        }
    }
    let result = engine::run(&mut game, Job::Undo, &w)?;
    for (p, expected) in &list {
        assert_eq!(fingerprint(p)?, *expected);
        assert_eq!(win::mode(p)?, win::Mode::Plain)
    }
    println!(
        "restore={result} verified={} restored={}",
        list.len(),
        engine::total(&root)?
    );
    assert_eq!(before, engine::total(&root)?);
    assert!(!game.changed());
    Ok(())
}
