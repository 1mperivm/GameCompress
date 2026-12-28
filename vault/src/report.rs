//! Exact attribution of an existing GVA1 archive, without reading any payload.
use super::*;
#[derive(serde::Serialize)]
struct Row {
    name: String,
    original: u64,
    payload: u64,
    overhead: u64,
    shared: u64,
}
struct Owner {
    size: u64,
    last: usize,
    count: u64,
    seen: u64,
}
fn analyze(input: &Path) -> Result<Vec<Row>> {
    let mut f = File::open(input)?;
    let len = f.metadata()?.len();
    let entries = catalog(&mut f)?;
    ensure!(!entries.is_empty(), "No entries");
    let mut blocks: HashMap<u64, Owner> = HashMap::new();
    let largest = entries
        .iter()
        .enumerate()
        .max_by_key(|(_, e)| e.size)
        .unwrap()
        .0;
    for (i, e) in entries.iter().enumerate() {
        for (_, p) in &e.parts {
            let b = blocks.entry(p.offset).or_insert(Owner {
                size: p.stored as u64,
                last: usize::MAX,
                count: 0,
                seen: 0,
            });
            ensure!(b.size == p.stored as u64, "Mismatched block reference");
            if b.last != i {
                b.last = i;
                b.count += 1;
            }
        }
    }
    for b in blocks.values_mut() {
        b.last = usize::MAX;
    }
    let mut result = Vec::with_capacity(entries.len());
    let mut total = 0;
    for (i, e) in entries.into_iter().enumerate() {
        // Per-entry size field + path plus 49 bytes per reference. Attach
        // the one-time 44 bytes for the header/footer to the largest file.
        let overhead = 12
            + e.name.len() as u64
            + 49 * e.parts.len() as u64
            + if i == largest { 44 } else { 0 };
        let (mut payload, mut shared) = (0, 0);
        for (_, p) in &e.parts {
            let b = blocks.get_mut(&p.offset).context("Missing block")?;
            if b.last == i {
                continue;
            }
            b.last = i;
            let share = b.size / b.count + u64::from(b.seen < b.size % b.count);
            b.seen += 1;
            payload += share;
            if b.count > 1 {
                shared += share;
            }
        }
        total += payload + overhead;
        result.push(Row {
            name: e.name,
            original: e.size,
            payload,
            overhead,
            shared,
        });
    }
    ensure!(
        blocks.values().all(|b| b.seen == b.count) && total == len,
        "Archive accounting mismatch"
    );
    Ok(result)
}
pub(super) fn export(input: &Path, out: &Path) -> Result<()> {
    let rows = analyze(input)?;
    let mut w = std::io::BufWriter::new(File::create_new(out)?);
    serde_json::to_writer(&mut w, &rows)?;
    w.flush()?;
    println!(
        "files={} original={} archive={}",
        rows.len(),
        rows.iter().map(|r| r.original).sum::<u64>(),
        rows.iter().map(|r| r.payload + r.overhead).sum::<u64>()
    );
    Ok(())
}
#[cfg(test)]
#[test]
fn shared_accounting() -> Result<()> {
    let d = tempfile::tempdir()?;
    let root = d.path().join("assets");
    fs::create_dir(&root)?;
    for name in ["a.resource", "b.resource", "c.resource"] {
        fs::write(root.join(name), vec![6; 2 * MAX])?;
    }
    fs::write(root.join("empty"), [])?;
    let path = d.path().join("data.gva");
    pack(&root, &path)?;
    let r = analyze(&path)?;
    assert_eq!(r.len(), 4);
    assert_eq!(r.iter().map(|e| e.original).sum::<u64>(), (6 * MAX) as u64);
    assert_eq!(
        r.iter().map(|e| e.overhead + e.payload).sum::<u64>(),
        path.metadata()?.len()
    );
    assert!(r.iter().all(|e| e.shared == e.payload));
    assert!(r.iter().map(|e| e.shared).sum::<u64>() > 0);
    Ok(())
}
