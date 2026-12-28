//! Range access to independent records, including unaligned reads across boundaries.
use super::*;
pub(super) struct Entry {
    pub name: String,
    pub size: u64,
    pub parts: Vec<(u64, Part)>,
}
pub(super) struct Reader {
    f: File,
    pub(super) files: HashMap<String, Entry>,
    cache: HashMap<Hash, (u64, Vec<u8>)>,
    lru: std::collections::BTreeMap<u64, Hash>,
    used: usize,
    limit: usize,
    clock: u64,
    hits: u64,
    loads: u64,
    decoded: u64,
    pub(super) fetched: u64,
    peak: usize,
    key: Hash,
}
impl Reader {
    pub fn open(path: &Path) -> Result<Self> {
        let mut f = File::open(path)?;
        let mut files = HashMap::new();
        for entry in catalog(&mut f)? {
            ensure!(
                files.insert(entry.name.to_lowercase(), entry).is_none(),
                "Duplicate name"
            );
        }
        f.seek(SeekFrom::End(-40))?;
        let key = take::<32>(&mut f)?;
        let p = machine();
        let limit = (p.free_ram as usize / 128)
            .min(p.physical_ram as usize / 256)
            .min(p.l3_bytes.max(4 << 20) / 2)
            .clamp(MAX, 64 << 20);
        Ok(Self {
            f,
            files,
            cache: HashMap::new(),
            limit,
            lru: Default::default(),
            used: 0,
            clock: 0,
            hits: 0,
            loads: 0,
            decoded: 0,
            fetched: 0,
            peak: 0,
            key,
        })
    }
    pub(super) fn key(&self) -> String {
        blake3::Hash::from(self.key).to_hex().to_string()
    }
    pub(super) fn counters(&self) -> [u64; 6] {
        [
            self.hits,
            self.loads,
            self.decoded,
            self.peak as u64,
            self.limit as u64,
            self.used as u64,
        ]
    }
    pub(super) fn budget(&mut self, n: usize) {
        if self.used == 0 {
            self.limit = self.limit.min(n.max(MAX));
        }
    }
    pub fn read(&mut self, name: &str, off: u64, buf: &mut [u8]) -> Result<usize> {
        let file = self
            .files
            .get(&name.to_lowercase())
            .context("Missing file")?;
        if off >= file.size || buf.is_empty() {
            return Ok(0);
        }
        let mut i = file.parts.partition_point(|(start, _)| *start <= off) - 1;
        let mut copied = 0;
        while copied < buf.len() && i < file.parts.len() {
            let (start, p) = file.parts[i];
            let skip = (off + copied as u64 - start) as usize;
            self.clock += 1;
            if let Some((old, _)) = self.cache.get(&p.hash) {
                self.lru.remove(old);
                self.hits += 1
            } else {
                let b = decode(&mut self.f, p)?;
                self.fetched += p.stored as u64;
                while self.used + b.len() > self.limit {
                    let (_, key) = self.lru.pop_first().context("cache")?;
                    self.used -= self.cache.remove(&key).unwrap().1.len();
                }
                self.used += b.len();
                self.peak = self.peak.max(self.used);
                self.loads += 1;
                self.decoded += b.len() as u64;
                self.cache.insert(p.hash, (self.clock, b));
            }
            let (stamp, data) = self.cache.get_mut(&p.hash).unwrap();
            self.lru.insert(self.clock, p.hash);
            *stamp = self.clock;
            ensure!(data.len() == p.len, "Invalid cached extent");
            let n = (buf.len() - copied).min(p.len - skip);
            buf[copied..copied + n].copy_from_slice(&data[skip..skip + n]);
            copied += n;
            i += 1;
        }
        Ok(copied)
    }
}
pub fn bench(path: &Path, source: Option<&Path>) -> Result<()> {
    let mut r = Reader::open(path)?;
    let mut files: Vec<_> = r
        .files
        .values()
        .filter(|v| v.size > 8192)
        .map(|v| (v.name.clone(), v.size))
        .collect();
    files.sort();
    ensure!(!files.is_empty(), "No data");
    let mut buf = vec![0; 4096];
    let mut cmp = buf.clone();
    let mut times = [vec![], vec![]];
    let mut seed = 42u64;
    let mut rand = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        seed >> 8
    };
    for _ in 0..1024 {
        let (name, size) = &files[rand() as usize % files.len()];
        let off = rand() % (size - 4096);
        for sample in &mut times {
            let t = Instant::now();
            let n = r.read(name, off, &mut buf)?;
            sample.push(t.elapsed().as_nanos());
            ensure!(n == 4096, "Short read");
        }
        if let Some(dir) = source {
            let mut f = File::open(dir.join(name))?;
            f.seek(SeekFrom::Start(off))?;
            f.read_exact(&mut cmp)?;
            ensure!(buf == cmp, "Data mismatch");
        }
    }
    for (i, s) in times.iter_mut().enumerate() {
        s.sort();
        println!(
            "pass={} 4KiB p50_us={:.2} p95_us={:.2} p99_us={:.2}",
            i,
            s[512] as f64 / 1000.,
            s[972] as f64 / 1000.,
            s[1013] as f64 / 1000.
        )
    }
    println!(
        "compared={} cache_limit={} peak_or_current={} hits={}/{}",
        if source.is_some() { 1024 } else { 0 },
        r.limit,
        r.used,
        r.hits,
        r.clock
    );
    Ok(())
}
