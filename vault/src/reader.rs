//! Range access to independent records, including unaligned reads across boundaries.
use super::*;
use std::{
    collections::BTreeMap,
    os::windows::fs::OpenOptionsExt,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Condvar, Mutex, OnceLock},
};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

pub(super) struct Entry {
    pub name: String,
    pub size: u64,
    pub parts: gamevault_core::Layout<Vec<(u64, Part)>>,
}
type Block = Arc<Vec<u8>>;
type Flight = Arc<OnceLock<Result<Block, String>>>;

pub(super) struct Reader {
    pub(super) files: HashMap<String, Entry>,
    key: Hash,
    cache: Mutex<Cache>,
    available: Condvar,
    bulk: OnceLock<Option<rayon::ThreadPool>>,
    allow_bulk: bool,
}

#[derive(Default)]
struct Cache {
    handles: Vec<File>,
    pending: HashMap<Hash, Flight>,
    blocks: HashMap<Hash, (u64, Block)>,
    lru: BTreeMap<u64, Hash>,
    used: usize,
    limit: usize,
    clock: u64,
    hits: u64,
    loads: u64,
    decoded: u64,
    fetched: u64,
    joined: u64,
    peak_loads: usize,
    peak: usize,
}
impl Cache {
    fn get(&mut self, key: &Hash) -> Option<Block> {
        let (stamp, block) = self.blocks.get_mut(key)?;
        self.lru.remove(stamp);
        self.clock += 1;
        *stamp = self.clock;
        self.lru.insert(*stamp, *key);
        self.hits += 1;
        Some(Arc::clone(block))
    }

    fn store(&mut self, p: Part, block: Block) {
        // Also bound the number of hash and LRU entries for tiny assets.
        // An evicted block stays valid for readers already copying from it.
        while self.used + block.len() > self.limit || self.blocks.len() >= self.limit / 1024 {
            let (_, key) = self.lru.pop_first().expect("Non-empty LRU");
            self.used -= self.blocks.remove(&key).expect("LRU entry").1.len();
        }
        self.used += block.len();
        self.peak = self.peak.max(self.used);
        self.loads += 1;
        self.decoded += block.len() as u64;
        self.fetched += p.stored as u64;
        self.clock += 1;
        self.blocks.insert(p.hash, (self.clock, block));
        self.lru.insert(self.clock, p.hash);
    }
}

impl Reader {
    pub fn open(path: &Path) -> Result<Self> {
        // Separate opens give each active decoder its own Windows file
        // pointer. File::try_clone would share a cursor with the first handle.
        let open = || {
            File::options()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(path)
        };
        let mut f = open()?;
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
        let slots = (p.threads / 2).clamp(2, 4);
        let mut handles = vec![f];
        for _ in 1..slots {
            handles.push(open()?);
        }
        Ok(Self {
            files,
            key,
            cache: Mutex::new(Cache {
                handles,
                limit,
                ..Cache::default()
            }),
            available: Condvar::new(),
            allow_bulk: p.threads >= 8 && p.free_ram >= 4 << 30,
            bulk: OnceLock::new(),
        })
    }
    pub(super) fn key(&self) -> String {
        blake3::Hash::from(self.key).to_hex().to_string()
    }
    pub(super) fn counters(&self) -> [u64; 6] {
        let c = self.cache.lock().unwrap();
        [
            c.hits,
            c.loads,
            c.decoded,
            c.peak as u64,
            c.limit as u64,
            c.used as u64,
        ]
    }
    pub(super) fn io_stats(&self) -> (u64, u64, usize) {
        let c = self.cache.lock().unwrap();
        (c.fetched, c.joined, c.peak_loads)
    }
    pub(super) fn budget(&mut self, n: usize) {
        let cache = self.cache.get_mut().unwrap();
        if cache.used == 0 {
            cache.limit = cache.limit.min(n.max(MAX));
        }
    }

    fn block_with(
        &self,
        p: Part,
        load: impl FnOnce(&mut File, Part) -> Result<Vec<u8>>,
    ) -> Result<Block> {
        let mut cache = self.cache.lock().unwrap();
        let (mut file, flight) = loop {
            if let Some(block) = cache.get(&p.hash) {
                return Ok(block);
            }
            if let Some(flight) = cache.pending.get(&p.hash).cloned() {
                cache.joined += 1;
                drop(cache);
                return flight.wait().clone().map_err(anyhow::Error::msg);
            }
            if let Some(file) = cache.handles.pop() {
                let flight = Flight::default();
                cache.pending.insert(p.hash, Arc::clone(&flight));
                cache.peak_loads = cache.peak_loads.max(cache.pending.len());
                break (file, flight);
            }
            // Only misses need a handle. Recheck the LRU and pending map on
            // every wake because another reader may have loaded this block.
            cache = self.available.wait(cache).unwrap();
        };
        drop(cache);

        // No cache lock during disk I/O, decompression or hash verification.
        // Return the slot and wake all followers even if a decoder unwinds.
        let result = catch_unwind(AssertUnwindSafe(|| load(&mut file, p)))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Block decoder panicked")))
            .map(Arc::new)
            .map_err(|e| format!("{e:#}"));
        let mut cache = self.cache.lock().unwrap();
        cache.handles.push(file);
        cache.pending.remove(&p.hash);
        if let Ok(block) = &result {
            cache.store(p, Arc::clone(block));
        }
        let _ = flight.set(result.clone());
        drop(cache);
        self.available.notify_all();
        result.map_err(anyhow::Error::msg)
    }

    // Populate the same verified cache as normal reads, without allocating
    // an intermediate destination or copying out partially used records.
    pub(super) fn preload(&self, p: Part) -> Result<()> {
        self.block_with(p, decode).map(|_| ())
    }

    pub fn read(&self, name: &str, off: u64, buf: &mut [u8]) -> Result<usize> {
        self.read_key(&name.to_lowercase(), off, buf)
    }

    pub fn read_key(&self, key: &str, off: u64, buf: &mut [u8]) -> Result<usize> {
        let file = self.files.get(key).context("Missing file")?;
        if off >= file.size || buf.is_empty() {
            return Ok(0);
        }
        let len = buf.len().min((file.size - off) as usize);
        // A single large Windows fetch can contain many independent records.
        // Only parallelize cold compressed ranges. Keep small reads on the
        // caller, with no pool startup or queueing behind large transfers.
        if self.allow_bulk && len >= 512 * 1024 {
            let mid = off + len as u64 / 2;
            let i = file.parts.partition_point(|(start, _)| *start < mid);
            if let Some(&(split, right)) = file.parts.get(i) {
                let cut = (split - off) as usize;
                let left = file.parts[i - 1].1;
                let miss = cut + 128 * 1024 <= len && left.kind != 255 && right.kind != 255 && {
                    let cache = self.cache.lock().unwrap();
                    cache.pending.is_empty()
                        && !cache.blocks.contains_key(&left.hash)
                        && !cache.blocks.contains_key(&right.hash)
                };
                if miss
                    && let Some(pool) = self.bulk.get_or_init(|| {
                        rayon::ThreadPoolBuilder::new()
                            .num_threads(2)
                            .thread_name(|i| format!("gva-read-{i}"))
                            .build()
                            .ok()
                    })
                {
                    let (a, b) = buf[..len].split_at_mut(cut);
                    let (x, y) = pool.install(|| {
                        rayon::join(|| self.copy(file, off, a), || self.copy(file, split, b))
                    });
                    return Ok(x? + y?);
                }
            }
        }
        self.copy(file, off, &mut buf[..len])
    }
    fn copy(&self, file: &Entry, off: u64, buf: &mut [u8]) -> Result<usize> {
        let plan = file.parts.plan(off, buf.len())?;
        let copied = plan.len_bytes();
        for piece in plan {
            let p = file.parts[piece.index].1;
            let data = self.block_with(p, decode)?;
            ensure!(data.len() == p.len, "Invalid cached extent");
            buf[piece.dst..piece.dst + piece.len]
                .copy_from_slice(&data[piece.skip..piece.skip + piece.len]);
        }
        Ok(copied)
    }
}
pub fn bench(path: &Path, source: Option<&Path>) -> Result<()> {
    let r = Reader::open(path)?;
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
    let [hits, loads, _, peak, limit, _] = r.counters();
    println!(
        "compared={} cache_limit={} peak_or_current={} hits={}/{}",
        if source.is_some() { 1024 } else { 0 },
        limit,
        peak,
        hits,
        hits + loads
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread, time::Duration};

    #[test]
    fn bulk_read_across_compressed_blocks_and_eof() -> Result<()> {
        let t = tempfile::tempdir()?;
        let input = t.path().join("input");
        fs::create_dir(&input)?;
        let path = t.path().join("bulk.gva");
        let data: Vec<_> = (0..MAX * 5 + 17)
            .map(|i| ((i % 33) + (i >> 14)) as u8)
            .collect();
        fs::write(input.join("map"), &data)?;
        pack_inner(&input, &path, true)?;
        let mut r = Reader::open(&path)?;
        r.allow_bulk = true;
        let mut out = vec![0; data.len()];
        let n = r.read("map", 37, &mut out)?;
        assert_eq!(&out[..n], &data[37..]);
        assert!(r.bulk.get().is_some());
        assert!(r.counters()[3] <= r.counters()[4]);
        Ok(())
    }

    #[test]
    fn parallel_cursors_and_shared_load() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("input");
        fs::create_dir(&root)?;
        fs::write(root.join("a"), [17u8; 8192])?;
        fs::write(root.join("b"), [43u8; 8192])?;
        let path = t.path().join("data.gva");
        pack(&root, &path)?;
        let reader = Reader::open(&path)?;
        let a = reader.files["a"].parts[0].1;
        let b = reader.files["b"].parts[0].1;
        let slots = reader.cache.lock().unwrap().handles.len();
        // A failed load must return the handle and allow retrying that hash.
        assert!(reader.block_with(a, |_, _| bail!("I/O error")).is_err());
        assert_eq!(reader.cache.lock().unwrap().handles.len(), slots);
        assert_eq!(reader.counters()[1], 0);

        let timeout = Duration::from_secs(10);
        let (ready, started) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let r = &reader;
        thread::scope(|s| -> Result<()> {
            let first = s.spawn(move || {
                r.block_with(a, |f, part| {
                    f.seek(SeekFrom::Start(part.offset))?;
                    ready.send(())?;
                    resume.recv_timeout(timeout)?;
                    ensure!(f.stream_position()? == part.offset, "Shared file cursor");
                    decode(f, part)
                })
            });
            started.recv_timeout(timeout)?;
            // B must complete while A is parked. Another request for A must
            // join that first load even when a spare file handle is available.
            let other = r.block_with(b, decode)?;
            assert_eq!(other.as_slice(), &[43u8; 8192]);
            let follower = s.spawn(move || r.block_with(a, decode));
            let start = Instant::now();
            while r.io_stats().1 == 0 {
                ensure!(start.elapsed() < timeout, "Request did not join");
                thread::yield_now();
            }
            release.send(())?;
            let one = first.join().unwrap()?;
            let two = follower.join().unwrap()?;
            assert!(Arc::ptr_eq(&one, &two));
            assert_eq!(one.as_slice(), &[17u8; 8192]);
            Ok(())
        })?;
        assert_eq!(r.io_stats(), ((a.stored + b.stored) as u64, 1, 2));
        assert_eq!(r.counters()[1], 2);
        assert_eq!(r.cache.lock().unwrap().handles.len(), slots);
        Ok(())
    }
}
