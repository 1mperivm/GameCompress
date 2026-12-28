//! GameVault prototype. Independent records with direct references, content-defined
//! boundaries, per-record lane transforms and a checked footer index.
mod codec;
#[path = "../../src/exclusions.rs"]
mod exclusions;
mod port;
mod rangefs;
mod reader;
mod report;
mod stream;
mod survey;
#[path = "../../src/tuning.rs"]
mod tuning;
mod vfs;
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashMap,
    env,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Instant,
};
const MAX: usize = 256 * 1024;
const MIN: usize = 32 * 1024;
const MAGIC: &[u8; 4] = b"GVA1";
type Hash = [u8; 32];
#[derive(Clone, Copy)]
struct Part {
    offset: u64,
    len: usize,
    stored: usize,
    kind: u8,
    hash: Hash,
}
fn table() -> [u64; 256] {
    let mut x = 0x75fab911ad0d76f1u64;
    std::array::from_fn(|_| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    })
}
fn boundary(b: &[u8], gear: &[u64; 256]) -> usize {
    let mut hash = 0u64;
    for (i, &v) in b.iter().enumerate().skip(MIN - 64) {
        hash = (hash << 1).wrapping_add(gear[v as usize]);
        if i + 1 >= MIN && hash & 0xffff == 0 {
            return i + 1;
        }
    }
    b.len()
}
// Split interleaved Unity vertex/texture records by byte position. Preserve
// a partial last record. Optional prediction is modulo 256 and reversible.
fn lanes(src: &[u8], k: u8, inverse: bool) -> Vec<u8> {
    let stride = 1usize << (k & 7);
    let mut dst = vec![0; src.len()];
    let mut j = 0;
    for lane in 0..stride {
        let mut last = 0;
        for i in (lane..src.len()).step_by(stride) {
            if inverse {
                dst[i] = if k >= 16 {
                    src[j] ^ last
                } else {
                    src[j].wrapping_add(last)
                };
                if k >= 8 {
                    last = dst[i]
                }
            } else {
                dst[j] = if k >= 16 {
                    src[i] ^ last
                } else {
                    src[i].wrapping_sub(last)
                };
                if k >= 8 {
                    last = src[i]
                }
            }
            j += 1;
        }
    }
    dst
}
fn gather(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in fs::read_dir(root.join(rel))? {
        let e = e?;
        let m = e.path().symlink_metadata()?;
        ensure!(
            m.file_attributes() & 0x400 == 0,
            "Reparse point encountered"
        );
        let p = rel.join(e.file_name());
        if m.is_dir() {
            gather(root, &p, out)?
        } else if m.is_file() {
            out.push(p)
        }
    }
    Ok(())
}
fn clean(name: &str) -> bool {
    name.len() <= 32768
        && !name.is_empty()
        && name.split('\\').all(|c| {
            let first = c
                .split('.')
                .next()
                .unwrap_or("")
                .trim_end()
                .to_ascii_uppercase();
            !c.is_empty()
                && !c.ends_with(['.', ' '])
                && !c.contains(['/', ':', '\0'])
                && !matches!(
                    first.as_str(),
                    "CON" | "PRN" | "NUL" | "AUX" | "CONIN$" | "CONOUT$"
                )
                && !((first.starts_with("COM") || first.starts_with("LPT")) && first.len() == 4)
        })
}
fn probe_score(b: &[u8]) -> u32 {
    let mut hist = [0u32; 256];
    for &v in b {
        hist[v as usize] += 1
    }
    hist.iter()
        .filter(|&&n| n > 0)
        .map(|&n| n * (15 - n.ilog2()))
        .sum()
}
fn machine() -> tuning::Profile {
    let mut p = tuning::Profile::default();
    if let Some(hint) = env::var("GAMEVAULT_PROFILE")
        .ok()
        .and_then(|v| serde_json::from_str::<tuning::Profile>(&v).ok())
        .filter(|p| p.revision == 1)
    {
        p.frame_ms = hint.frame_ms;
        p.mean_fps = hint.mean_fps;
        p.display_hz = hint.display_hz;
        p.frame_p99_ms = hint.frame_p99_ms;
        p.random_p95_us = hint.random_p95_us;
    }
    p
}
fn tune(root: &Path, list: &[PathBuf]) -> Result<usize> {
    let p = machine();
    let mut ranked: Vec<_> = list
        .iter()
        .map(|n| root.join(n))
        .filter_map(|n| Some((n.metadata().ok()?.len(), n)))
        .filter(|(n, _)| *n >= MAX as u64)
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0));
    let mut samples = vec![];
    for (n, path) in ranked.iter().take(6) {
        let mut f = File::open(path)?;
        f.seek(SeekFrom::Start((n - MAX as u64) / 2))?;
        let mut data = vec![0; MAX];
        f.read_exact(&mut data)?;
        samples.push(data)
    }
    if samples.is_empty() {
        return Ok(65536);
    }
    let frame = if p.frame_ms > 0. { p.frame_ms } else { 8.33 };
    let jitter = if p.mean_fps > 0. {
        (p.frame_p99_ms * p.mean_fps / 1000.).clamp(1., 2.)
    } else {
        1.
    };
    let budget = (frame * 80. / jitter - p.random_p95_us.min(frame * 35.)).max(60.);
    let mut enc = codec::Encoder::default();
    let mut choice = (f64::INFINITY, MIN);
    for cap in [32768, 65536, 131072, 262144] {
        if cap > 65536 && (cap * 8 > p.l3_bytes.max(512 * 1024) || p.free_ram < 256 * 1024 * 1024) {
            continue;
        }
        let mut ns = vec![];
        let mut total = 0;
        for data in &samples {
            for chunk in data.chunks(cap) {
                let b = enc.encode(chunk);
                total += b.len().min(chunk.len());
                for _ in 0..3 {
                    let t = Instant::now();
                    let out = if b.len() < chunk.len() {
                        codec::decode(&b, chunk.len())?
                    } else {
                        chunk.to_vec()
                    };
                    std::hint::black_box(blake3::hash(&out));
                    ns.push(t.elapsed().as_nanos());
                    ensure!(out == chunk, "Calibration mismatch")
                }
            }
        }
        ns.sort_unstable();
        let p95 = ns[(ns.len() * 95 / 100).min(ns.len() - 1)] as f64 / 1000.;
        // Reserve headroom for archive lookups and transforms. Prefer the
        // fastest measured block if none fit the game-specific budget.
        let score = if p95 > 0.85 * budget {
            2. + p95 / budget
        } else {
            total as f64 / (samples.len() * MAX) as f64
        };
        println!(
            "probe={} KiB p95_us={:.2} budget_us={:.2} score={:.4}",
            cap / 1024,
            p95,
            budget,
            score
        );
        if score <= choice.0 {
            choice = (score, cap)
        }
    }
    println!(
        "block_max={} KiB L3={} MiB threads={} free_ram={} MiB frame_ms={:.2}",
        choice.1 / 1024,
        p.l3_bytes >> 20,
        p.threads,
        p.free_ram >> 20,
        frame
    );
    Ok(choice.1)
}
#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct Usage {
    regions: HashMap<u64, u16>,
    writes: u64,
}
// A game may repeatedly read one table within a huge map. Never make that
// table pay for a dense neighbour. No previous archive is needed at decode.
fn window(pos: u64, cap: usize, usage: Option<&Usage>, covered: bool) -> usize {
    let Some(usage) = usage else {
        return if covered { MAX } else { cap };
    };
    if usage.regions.is_empty() {
        return cap;
    }
    let region = pos >> 18;
    let hits = usage.regions.get(&region).copied().unwrap_or(0);
    let goal = match hits {
        16.. => 8192,
        4..=15 => 16384,
        0 if covered && usage.writes == 0 => MAX,
        _ => cap,
    };
    goal.min(MAX - (pos as usize & (MAX - 1)))
}
fn encode_best(enc: &mut codec::Encoder, block: &[u8]) -> (Vec<u8>, u8, usize) {
    let k = block.len();
    let baseline = enc.encode(block);
    let (mut data, mut kind) = if baseline.len() >= k {
        (block.to_vec(), 255)
    } else {
        (baseline, 0)
    };
    let initial = data.len();
    // Use a cheap probe to select two transforms. Compare full records
    // before committing; never keep an expansion.
    if k >= 2048 && initial > 128 {
        let probe = &block[..k.min(8192)];
        let mut ranks = Vec::new();
        for t in [1, 2, 3, 4, 5, 8, 9, 10, 11, 12, 13] {
            ranks.push((probe_score(&lanes(probe, t, false)), t))
        }
        ranks.sort_unstable();
        for &(_, t) in &ranks[..2] {
            let trial = enc.encode(&lanes(block, t, false));
            if trial.len() + 16 < data.len() {
                data = trial;
                kind = t
            }
        }
    }

    (data, kind, initial)
}
fn pack(root: &Path, dest: &Path) -> Result<()> {
    let root = root.canonicalize()?;
    let dir = dest
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    ensure!(
        !dest.try_exists()? && !dir.starts_with(&root),
        "Select a new archive outside the source"
    );
    let mut list = vec![];
    gather(&root, Path::new(""), &mut list)?;
    list.sort();
    let dense = env::var_os("GAMEVAULT_DENSE").is_some();
    let covered = !dense && env::var_os("GAMEVAULT_COVERED").is_some();
    let usage: HashMap<String, Usage> =
        if let Some(path) = env::var_os("GAMEVAULT_HEAT").filter(|_| !dense) {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            HashMap::new()
        };
    let cap = if dense { MAX } else { tune(&root, &list)? };
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    let w = tmp.as_file_mut();
    w.write_all(MAGIC)?;
    let mut index = Vec::new();
    let mut known = HashMap::<Hash, (Part, usize)>::new();
    let gear = table();
    use rayon::prelude::*;
    let hw = machine();
    let workers = (hw.threads / 2)
        .clamp(1, 6)
        .min((hw.l3_bytes / (4 << 20)).max(1))
        .min((hw.free_ram as usize / (256 << 20)).max(1));
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()?;
    println!("workers={workers}");
    let mut buf = vec![0; MAX];
    let (
        mut original,
        mut base_bytes,
        mut hits,
        mut reused,
        mut transformed,
        mut improved,
        mut same_scope,
        mut eligible,
    ) = (0u64, 0u64, 0usize, 0u64, 0usize, 0u64, 0u64, 0u64);
    let mut cursor = 4u64;
    let now = Instant::now();
    for rel in &list {
        let name = rel.to_str().context("Non-Unicode path")?;
        ensure!(clean(name), "Unsupported path");
        let mut f = File::open(root.join(rel))?;
        let meta = f.metadata()?;
        let n = meta.len();
        let same = n >= 8192
            && !exclusions::excluded(rel)
            && exclusions::safe_attrs(meta.file_attributes());
        if same {
            eligible += n
        } else {
            same_scope += n
        }
        original += n;
        index.extend_from_slice(&(name.len() as u32).to_le_bytes());
        index.extend_from_slice(name.as_bytes());
        index.extend_from_slice(&n.to_le_bytes());
        let heat = usage.get(&name.to_lowercase());
        let mut remain = n;
        let mut filled = 0;
        while remain > 0 {
            let mut blocks = Vec::with_capacity(workers * 4);
            for _ in 0..workers * 4 {
                if remain == 0 {
                    break;
                }
                let avail = remain.min(window(n - remain, cap, heat, covered) as u64) as usize;
                ensure!(filled <= avail, "Invalid block window");
                f.read_exact(&mut buf[filled..avail])?;
                let k = boundary(&buf[..avail], &gear);
                let block = &buf[..k];
                let hash = *blake3::hash(block).as_bytes();
                blocks.push((hash, block.to_vec()));
                buf.copy_within(k..avail, 0);
                filled = avail - k;
                remain -= k as u64;
            }
            // Workers see the same immutable directory. Commit in file order.
            // Recheck identity when committing duplicates within a batch.
            let results: Vec<_> = pool.install(|| {
                blocks
                    .par_iter()
                    .map_init(codec::Encoder::default, |enc, (hash, block)| {
                        if known.contains_key(hash) {
                            None
                        } else {
                            Some(encode_best(enc, block))
                        }
                    })
                    .collect()
            });
            for ((hash, block), result) in blocks.into_iter().zip(results) {
                let k = block.len();
                let part = if let Some(&(p, initial)) = known.get(&hash) {
                    hits += 1;
                    reused += initial as u64;
                    base_bytes += initial as u64;
                    p
                } else {
                    let (data, kind, initial) = result.context("Missing compressed block")?;
                    base_bytes += initial as u64;
                    if data.len() < initial {
                        transformed += 1;
                        improved += (initial - data.len()) as u64
                    }
                    let p = Part {
                        offset: cursor,
                        len: k,
                        stored: data.len(),
                        kind,
                        hash,
                    };
                    w.write_all(&data)?;
                    cursor += data.len() as u64;
                    if same {
                        same_scope += data.len() as u64
                    }
                    known.insert(hash, (p, initial));
                    p
                };
                index.extend_from_slice(&part.offset.to_le_bytes());
                index.extend_from_slice(&(part.len as u32).to_le_bytes());
                index.extend_from_slice(&(part.stored as u32).to_le_bytes());
                index.push(part.kind);
                index.extend_from_slice(&part.hash);
            }
        }
        ensure!(
            f.metadata()?.len() == n && f.metadata()?.last_write_time() == meta.last_write_time(),
            "Source changed"
        );
    }
    let overhead = index.len() + 44;
    w.write_all(&index)?;
    w.write_all(blake3::hash(&index).as_bytes())?;
    w.write_all(&(index.len() as u64).to_le_bytes())?;
    w.sync_all()?;
    println!(
        "files={} bytes={} eligible={} base_payload={} duplicate_blocks={} saved_duplicates={} transforms={} saved_transforms={} overhead={} vault_size={} time_s={:.2}",
        list.len(),
        original,
        eligible,
        base_bytes,
        hits,
        reused,
        transformed,
        improved,
        overhead,
        w.metadata()?.len(),
        now.elapsed().as_secs_f64()
    );
    println!(
        "eligible_and_untouched_estimate={}",
        same_scope + overhead as u64
    );
    check(w, None)?;
    tmp.persist_noclobber(dest)?;
    Ok(())
}
fn take<const N: usize>(r: &mut impl Read) -> Result<[u8; N]> {
    let mut a = [0; N];
    r.read_exact(&mut a)?;
    Ok(a)
}
fn decode(f: &mut File, p: Part) -> Result<Vec<u8>> {
    f.seek(SeekFrom::Start(p.offset))?;
    let mut raw = vec![0; p.stored];
    f.read_exact(&mut raw)?;
    let b = match p.kind {
        255 => raw,
        0 => codec::decode(&raw, p.len)?,
        1..=5 | 8..=13 | 16..=21 => lanes(&codec::decode(&raw, p.len)?, p.kind, true),
        _ => bail!("Unknown transform"),
    };
    ensure!(
        b.len() == p.len && blake3::hash(&b).as_bytes() == &p.hash,
        "Data verification failed"
    );
    Ok(b)
}
fn catalog(f: &mut File) -> Result<Vec<reader::Entry>> {
    f.rewind()?;
    ensure!(&take::<4>(f)? == MAGIC, "Unknown format");
    let end = f.seek(SeekFrom::End(-40))?;
    let hash = take::<32>(f)?;
    let n = u64::from_le_bytes(take(f)?);
    ensure!(
        n <= 256 * 1024 * 1024 && n + 4 <= end,
        "Invalid index length"
    );
    let bound = end - n;
    f.seek(SeekFrom::Start(bound))?;
    let mut index = vec![0; n as usize];
    f.read_exact(&mut index)?;
    ensure!(blake3::hash(&index).as_bytes() == &hash, "Corrupted index");
    let mut r = index.as_slice();

    let mut list = vec![];
    while !r.is_empty() {
        let len = u32::from_le_bytes(take(&mut r)?) as usize;
        ensure!(len <= r.len() && len <= 32768, "Bad path length");
        let (name, rest) = r.split_at(len);
        r = rest;
        let name = std::str::from_utf8(name)?;
        ensure!(clean(name), "Invalid archive path");
        let mut left = u64::from_le_bytes(take(&mut r)?);
        let mut entry = reader::Entry {
            name: name.to_string(),
            size: left,
            parts: vec![],
        };
        while left != 0 {
            let p = Part {
                offset: u64::from_le_bytes(take(&mut r)?),
                len: u32::from_le_bytes(take(&mut r)?) as usize,
                stored: u32::from_le_bytes(take(&mut r)?) as usize,
                kind: take::<1>(&mut r)?[0],
                hash: take(&mut r)?,
            };
            ensure!(
                (1..=MAX).contains(&p.len)
                    && p.len as u64 <= left
                    && p.stored <= p.len
                    && p.offset >= 4
                    && p.offset
                        .checked_add(p.stored as u64)
                        .is_some_and(|x| x <= bound),
                "Bad record"
            );
            entry.parts.push((entry.size - left, p));
            left -= p.len as u64;
        }
        list.push(entry);
    }
    Ok(list)
}
fn check(f: &mut File, out: Option<&Path>) -> Result<()> {
    let mut parts = vec![];
    let mut size = 0.;
    let mut count = 0;
    let now = Instant::now();
    for entry in catalog(f)? {
        let mut w = if let Some(root) = out {
            let p = root.join(entry.name);
            fs::create_dir_all(p.parent().context("Bad path")?)?;
            ensure!(
                p.parent().unwrap().canonicalize()?.starts_with(root),
                "Outside target"
            );
            Some(File::create_new(p)?)
        } else {
            None
        };
        for (_, p) in entry.parts {
            let data = decode(f, p)?;
            if let Some(w) = &mut w {
                w.write_all(&data)?
            }
            parts.push(p)
        }
        size += entry.size as f64;
        count += 1;
    }
    let rate = size / 1048576. / now.elapsed().as_secs_f64();
    let mut times = vec![];
    if !parts.is_empty() && out.is_none() {
        for i in 0..512 {
            let p = parts[(i * 7919 + 71) % parts.len()];
            let start = Instant::now();
            let _ = decode(f, p)?;
            times.push(start.elapsed().as_nanos());
        }
        times.sort();
    }
    println!(
        "verified={} read_mib_s={:.1} cached_record_p95_us={:.2}",
        count,
        rate,
        times.get(486).copied().unwrap_or(0) as f64 / 1000.
    );
    Ok(())
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let a = |i: usize| {
        args.get(i)
            .map(Path::new)
            .context("Usage: gamevault pack DIR NEW.gva | verify FILE | unpack FILE NEW_DIR")
    };
    match args.first().and_then(|v| v.to_str()) {
        Some("fs-stdio") => port::serve(a(1)?),
        Some("stream") => vfs::serve(a(1)?, a(2)?, args.get(3).map(Path::new)),
        Some("cache-stream") => vfs::serve_cache(a(1)?, a(2)?, a(3)?),
        Some("cache-range") => rangefs::serve(a(1)?, a(2)?, a(3)?),
        Some("range-test") => rangefs::probe(a(1)?, a(2)?),
        Some("cache-test") => stream::exercise(a(1)?, a(2)?),
        Some("stream-probe") => vfs::probe(a(1)?),
        Some("serve") => vfs::serve(a(1)?, a(2)?, None),
        Some("serve-checked") => vfs::serve(a(1)?, a(2)?, Some(a(3)?)),
        Some("probe") => vfs::probe(a(1)?),
        Some("survey") => survey::run(a(1)?, a(2)?),
        Some("report") => report::export(a(1)?, a(2)?),
        Some("pack") => pack(a(1)?, a(2)?),
        Some("bench") => reader::bench(a(1)?, args.get(2).map(Path::new)),
        Some("read") => {
            let mut reader = reader::Reader::open(a(1)?)?;
            let n = a(2)?.to_str().context("Filename")?;
            let off = a(3)?.to_str().context("Offset")?.parse()?;
            let size: usize = a(4)?.to_str().context("Size")?.parse()?;
            ensure!(size <= 16 * 1024 * 1024, "Maximum range is 16 MiB");
            let mut buf = vec![0; size];
            let got = reader.read(n, off, &mut buf)?;
            File::create_new(a(5)?)?.write_all(&buf[..got])?;
            Ok(())
        }
        Some("verify") => check(&mut File::open(a(1)?)?, None),
        Some("compare-install") => {
            let r = reader::Reader::open(a(1)?)?;
            vfs::matches_install(&r, a(2)?)?;
            println!("matched={}", r.files.len());
            Ok(())
        }
        Some("unpack") => {
            let mut f = File::open(a(1)?)?;
            let p = a(2)?;
            fs::create_dir(p)?;
            check(&mut f, Some(&p.canonicalize()?))
        }
        _ => bail!("gamevault pack DIR NEW.gva | verify FILE | unpack FILE NEW_DIR"),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ranges() {
        let h = Usage {
            regions: HashMap::from([(0, 23), (2, 6)]),
            writes: 0,
        };
        assert_eq!(window(0, 65536, Some(&h), true), 8192);
        assert_eq!(window(MAX as u64 - 9, 65536, Some(&h), true), 9);
        assert_eq!(window(MAX as u64, 65536, Some(&h), true), MAX);
        assert_eq!(window(2 * MAX as u64, 65536, Some(&h), true), 16384);
        assert_eq!(window(MAX as u64, 65536, None, false), 65536);
    }
    #[test]
    fn transforms() {
        for t in [1, 2, 3, 4, 5, 8, 9, 10, 11, 12, 13, 16, 17, 18, 19, 20, 21] {
            let src: Vec<u8> = (0..9999).map(|i| (i * 17) as u8).collect();
            assert_eq!(src, lanes(&lanes(&src, t, false), t, true));
        }
    }
    #[test]
    fn paths() {
        for name in [
            "..\\a",
            "C:\\temp",
            "a:b",
            "bad\\.. \\x",
            "NUL",
            "\\x",
            "a/b",
        ] {
            assert!(!clean(name))
        }
    }
}
#[cfg(test)]
mod integration {
    use super::*;
    #[test]
    fn demand_read_fetches_only_intersecting_records() -> Result<()> {
        let d = tempfile::tempdir()?;
        let input = d.path().join("input");
        fs::create_dir(&input)?;
        let mut seed = 0x1349_d716_38ba_118fu64;
        let data: Vec<u8> = (0..MAX * 5)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed as u8
            })
            .collect();
        fs::write(input.join("map.resource"), &data)?;
        let archive = d.path().join("map.gva");
        pack(&input, &archive)?;
        let r = reader::Reader::open(&archive)?;
        let parts = &r.files["map.resource"].parts;
        assert!(parts.len() >= 5);
        let mid = parts.len() / 2;
        let (start, part) = parts[mid];
        let before = parts[mid - 1].1;
        assert_ne!(before.hash, part.hash);
        let v = stream::Volume::open(r)?;
        let id = v.lookup("MAP.resource").unwrap();
        let mut buf = [0u8; 8];
        assert_eq!(v.read(id, data.len() as u64, &mut buf)?, 0);
        assert_eq!(v.read(id, start, &mut [])?, 0);
        assert_eq!(v.ranges(), (0, 0, 0, 0));
        assert_eq!(v.read(id, start, &mut buf)?, 8);
        assert_eq!(buf, data[start as usize..start as usize + 8]);
        assert_eq!(v.ranges(), (1, 8, part.stored as u64, 0));
        let cost = (before.stored + part.stored) as u64;
        for i in 2..=3 {
            assert_eq!(v.read(id, start - 3, &mut buf)?, 8);
            assert_eq!(buf, data[start as usize - 3..start as usize + 5]);
            assert_eq!(v.ranges(), (i, 8 * i, cost, 0));
        }
        Ok(())
    }

    #[test]
    fn cross_record_read_and_corruption() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().join("input");
        fs::create_dir(&base).unwrap();
        let data: Vec<_> = (0..180123usize)
            .map(|i| ((i.wrapping_mul(1889) ^ (i / 3)) >> 3) as u8)
            .collect();
        for n in ["a.data", "b.data"] {
            fs::write(base.join(n), &data).unwrap()
        }
        let archive = d.path().join("ok.gva");
        pack(&base, &archive).unwrap();
        let mut r = reader::Reader::open(&archive).unwrap();
        let mut buf = vec![0; 65540];
        for i in [0, 32567, 65124, 131069, 180123] {
            let n = r.read("a.data", i as u64, &mut buf).unwrap();
            assert_eq!(n, (data.len() - i).min(buf.len()));
            assert_eq!(buf[..n], data[i..i + n]);
        }
        let mut file = fs::read(&archive).unwrap();
        file[12] ^= 1;
        let bad = d.path().join("bad");
        fs::write(&bad, &file).unwrap();
        assert!(check(&mut File::open(&bad).unwrap(), None).is_err());
        file.truncate(file.len() - 17);
        fs::write(&bad, &file).unwrap();
        assert!(check(&mut File::open(&bad).unwrap(), None).is_err());
        assert!(pack(&base, &archive).is_err());
    }
}
