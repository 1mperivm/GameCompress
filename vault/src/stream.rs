//! GameVault read-only filesystem. No platform types, paths on disk or
//! placeholder semantics enter lookup, enumeration, range reads or preloading.
use super::*;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
pub(super) struct Node {
    pub path: String,
    pub dir: bool,
    pub size: u64,
    pub parent: usize,
    pub children: Vec<usize>,
}
impl Node {
    fn new(path: String, dir: bool, size: u64, parent: usize) -> Self {
        Self {
            path,
            dir,
            size,
            parent,
            children: vec![],
        }
    }
}
#[derive(Default, Serialize, Deserialize)]
struct History {
    archive: String,
    blocks: Vec<(usize, u64)>,
}
#[derive(Default)]
struct Activity {
    calls: u64,
    requested: u64,
    worst: u64,
    over: u64,
    preloaded: u64,
    errors: u64,
    buckets: [u64; 32],
    pages: HashMap<(usize, u64), (u32, u32)>,
    start: Option<Instant>,
    time_last_ms: u128,
}
pub(super) struct Volume {
    pub nodes: Vec<Node>,
    pub total: u64,
    paths: HashMap<String, usize>,
    reader: Mutex<reader::Reader>,
    activity: Mutex<Activity>,
    pub key: String,
    target_us: u64,
    frame_us: u64,
    start: Instant,
}
const PAGE: u64 = 65536;
const RECORD_LIMIT: usize = 8192;
impl Volume {
    pub fn open(mut reader: reader::Reader) -> Result<Self> {
        let p = machine();
        let frame = if p.frame_ms.is_finite() && p.frame_ms > 0.0 {
            p.frame_ms
        } else {
            1000. / p.mean_fps.max(p.display_hz).max(60.)
        };
        let frame_us = (frame * 1000.).clamp(500., 50000.) as u64;
        let target_us = (frame_us / 5).clamp(150, 2000);
        // Keep room for the game's working set. Read data may also reside in the OS cache.
        let max = if p.free_ram < 4 << 30 {
            4 << 20
        } else if p.threads <= 4 {
            8 << 20
        } else if frame_us <= 5000 {
            32 << 20
        } else {
            16 << 20
        };
        reader.budget(max);
        let mut list = reader.files.values().collect::<Vec<_>>();
        list.sort_unstable_by_key(|e| e.name.to_lowercase());
        ensure!(!list.is_empty(), "Empty archive");
        let mut nodes = vec![Node::new(String::new(), true, 0, 0)];
        let mut paths = HashMap::from([(String::new(), 0usize)]);
        let mut total = 0u64;
        for f in list {
            let mut parent = 0;
            let mut path = String::new();
            let mut parts = f.name.split('\\').peekable();
            while let Some(c) = parts.next() {
                if !path.is_empty() {
                    path.push('\\')
                }
                path.push_str(c);
                let key = path.to_lowercase();
                let dir = parts.peek().is_some();
                ensure!(c.encode_utf16().count() <= 255, "Overlong filename");
                if let Some(&j) = paths.get(&key) {
                    ensure!(dir && nodes[j].dir, "Conflicting archive paths");
                    parent = j;
                } else {
                    let id = nodes.len();
                    nodes.push(Node::new(
                        path.clone(),
                        dir,
                        if dir { 0 } else { f.size },
                        parent,
                    ));
                    nodes[parent].children.push(id);
                    paths.insert(key, id);
                    parent = id
                }
            }
            total = total.checked_add(f.size).context("Volume size overflow")?;
        }
        let key = reader.key();
        Ok(Self {
            nodes,
            paths,
            total,
            reader: Mutex::new(reader),
            activity: Mutex::default(),
            key,
            target_us,
            frame_us,
            start: Instant::now(),
        })
    }
    // Called only for a materialized copy whose Cloud Files sync flag is inconclusive.
    pub fn matches_contents(&self, name: &str, f: &mut File) -> Result<bool> {
        let r = self
            .reader
            .lock()
            .map_err(|_| anyhow::anyhow!("Cache unavailable"))?;
        let Some(entry) = r.files.get(&name.to_lowercase()) else {
            return Ok(false);
        };
        if f.metadata()?.len() != entry.size {
            return Ok(false);
        }
        let mut buf = vec![0; MAX];
        for (_, part) in &entry.parts {
            f.read_exact(&mut buf[..part.len])?;
            if blake3::hash(&buf[..part.len]).as_bytes() != &part.hash {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub fn lookup(&self, name: &str) -> Option<usize> {
        self.paths
            .get(&name.trim_matches('\\').to_lowercase())
            .copied()
    }
    pub fn largest(&self) -> usize {
        self.nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| !n.dir)
            .max_by_key(|(_, n)| n.size)
            .unwrap()
            .0
    }
    pub fn warm(&self, dir: &Path) -> Result<()> {
        let f = dir.join(format!("{}.json", self.key));
        if !f.is_file() {
            return Ok(());
        }
        ensure!(f.metadata()?.len() < 512 * 1024, "Oversized history");
        let history: History = serde_json::from_slice(&fs::read(f)?)?;
        ensure!(history.archive == self.key, "Wrong archive history");
        let mut r = self.reader.lock().unwrap();
        let limit = (r.counters()[4] / 4).min(8 << 20);
        let mut buf = vec![0; PAGE as usize];
        let mut bytes = 0;
        for (id, page) in history.blocks.into_iter().take(128) {
            let Some(node) = self.nodes.get(id) else {
                continue;
            };
            let off = page.saturating_mul(PAGE);
            if node.dir || off >= node.size {
                continue;
            }
            if bytes + PAGE > limit || r.counters()[5] >= limit {
                break;
            }
            bytes += r.read(&node.path, off, &mut buf)? as u64;
        }
        self.activity.lock().unwrap().preloaded = bytes;
        Ok(())
    }
    pub fn read(&self, id: usize, off: u64, buf: &mut [u8]) -> Result<usize> {
        let start = Instant::now();
        let node = self.nodes.get(id).context("Unknown node")?;
        ensure!(!node.dir, "Cannot read directory");
        if off >= node.size || buf.is_empty() {
            return Ok(0);
        }
        let result = self
            .reader
            .lock()
            .map_err(|_| anyhow::anyhow!("Cache unavailable"))?
            .read(&node.path, off, buf);
        let elapsed = start.elapsed().as_micros().max(1) as u64;
        let mut a = self.activity.lock().unwrap();
        let Ok(n) = result else {
            a.errors += 1;
            return result;
        };
        a.calls += 1;
        a.requested += n as u64;
        a.worst = a.worst.max(elapsed);
        a.over += (elapsed > self.target_us) as u64;
        a.buckets[elapsed.ilog2().min(31) as usize] += 1;
        let age = a.start.get_or_insert(start).elapsed().as_secs();
        a.time_last_ms = self.start.elapsed().as_millis();
        if age < 45 && n > 0 {
            for page in off / PAGE..=(off + n as u64 - 1) / PAGE {
                let key = (id, page);
                if a.pages.len() >= RECORD_LIMIT && !a.pages.contains_key(&key) {
                    continue;
                }
                let order = a.pages.len() as u32;
                let item = a.pages.entry(key).or_insert((0, order));
                item.0 = item
                    .0
                    .saturating_add(1 + u32::from(elapsed > self.target_us));
            }
        }
        result
    }
    pub fn save(&self, dir: &Path) -> Result<()> {
        let a = self.activity.lock().unwrap();
        if a.errors != 0 || a.pages.is_empty() {
            return Ok(());
        }
        let mut ranked = a.pages.iter().collect::<Vec<_>>();
        ranked.sort_unstable_by_key(|(_, v)| (std::cmp::Reverse(v.0), v.1));
        let blocks = ranked.into_iter().take(128).map(|(k, _)| *k).collect();
        let h = History {
            archive: self.key.clone(),
            blocks,
        };
        fs::create_dir_all(dir)?;
        let mut f = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut f, &h)?;
        f.as_file().sync_all()?;
        f.persist(dir.join(format!("{}.json", self.key)))?;
        Ok(())
    }
    pub fn stats(&self) -> String {
        let [hits, loads, decoded, peak, cap, used] = self.reader.lock().unwrap().counters();
        let a = self.activity.lock().unwrap();
        let percentile = |pct: u64| {
            let mut acc = 0;
            for (i, &n) in a.buckets.iter().enumerate() {
                acc += n;
                if acc > 0 && acc * 100 >= a.calls * pct {
                    return (1u64 << (i + 1)) - 1;
                }
            }
            0
        };
        format!(
            "reads={} transferred={} allocated=0 errors={} decoded={} peak={} limit={} used={} hits={} misses={} warmed={} frame_us={} target_us={} over_target={} p95_upper_us={} p99_upper_us={} worst_us={} last_io_ms={}",
            a.calls,
            a.requested,
            a.errors,
            decoded,
            peak,
            cap,
            used,
            hits,
            loads,
            a.preloaded,
            self.frame_us,
            self.target_us,
            a.over,
            percentile(95),
            percentile(99),
            a.worst,
            a.time_last_ms
        )
    }
    pub fn ranges(&self) -> (u64, u64, u64, u64) {
        let reader = self.reader.lock().unwrap();
        let a = self.activity.lock().unwrap();
        (a.calls, a.requested, reader.fetched, a.errors)
    }
}
pub fn exercise(archive: &Path, source: &Path) -> Result<()> {
    let volume = Volume::open(reader::Reader::open(archive)?)?;
    let id = volume.largest();
    let node = &volume.nodes[id];
    let mut f = File::open(source.join(&node.path))?;
    let mut buf = vec![0; 65541];
    let mut actual = vec![0; 65541];
    for off in [0, node.size / 2, node.size.saturating_sub(65541)] {
        f.seek(SeekFrom::Start(off))?;
        let n = buf.len().min((node.size - off) as usize);
        f.read_exact(&mut buf[..n])?;
        ensure!(
            volume.read(id, off, &mut actual)? == n && actual[..n] == buf[..n],
            "bad range"
        );
    }
    println!("sparse file_size={} {}", node.size, volume.stats());
    let mut files = 0;
    for (id, node) in volume.nodes.iter().enumerate().filter(|(_, n)| !n.dir) {
        ensure!(volume.lookup(&node.path) == Some(id), "bad lookup");
        let mut f = File::open(source.join(&node.path))?;
        let mut pos = 0;
        while pos < node.size {
            let n = buf.len().min((node.size - pos) as usize);
            f.read_exact(&mut buf[..n])?;
            ensure!(
                volume.read(id, pos, &mut actual)? == n && actual[..n] == buf[..n],
                "mismatch"
            );
            pos += n as u64
        }
        ensure!(volume.read(id, pos, &mut actual)? == 0, "EOF");
        files += 1;
    }
    let c = volume.reader.lock().unwrap().counters();
    ensure!(c[3] <= c[4], "LRU exceeded budget");
    println!(
        "verified_files={files} bytes={} {}",
        volume.total,
        volume.stats()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lookup_eof_eviction_and_warmup() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("input");
        fs::create_dir_all(root.join("Data"))?;
        let data = (0..1_200_000u32)
            .map(|x| (x ^ (x >> 10) ^ (x >> 16)) as u8)
            .collect::<Vec<_>>();
        fs::write(root.join(r"Data\ИгРА.pak"), &data)?;
        let a = t.path().join("a.gva");
        pack(&root, &a)?;
        let mut reader = reader::Reader::open(&a)?;
        reader.budget(MAX);
        let v = Volume::open(reader)?;
        let id = v.lookup(r"\data\игра.PAK").unwrap();
        assert_eq!(v.lookup(r"\data\..\x"), None);
        assert!(v.nodes[v.nodes[id].parent].dir);
        let mut buf = vec![0; 320007];
        for off in [0usize, 314577, 900000, 0, 1200000] {
            let n = v.read(id, off as u64, &mut buf)?;
            assert_eq!(n, buf.len().min(data.len() - off));
            assert_eq!(&buf[..n], &data[off..off + n])
        }
        assert!(v.reader.lock().unwrap().counters()[3] <= MAX as u64);
        v.save(t.path())?;
        let w = Volume::open(reader::Reader::open(&a)?)?;
        w.warm(t.path())?;
        assert!(w.activity.lock().unwrap().preloaded > 0);
        Ok(())
    }
}
