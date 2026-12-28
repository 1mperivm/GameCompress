//! GameVault read-only filesystem. No platform types, paths on disk or
//! placeholder semantics enter lookup, enumeration, range reads or preloading.
use super::*;
use serde::{Deserialize, Serialize};
use std::{
    ops::Range,
    sync::{Arc, Mutex, OnceLock},
};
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    records: Vec<(usize, u64)>,
    #[serde(default)]
    files: Vec<StartupFile>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
struct StartupFile {
    id: usize,
    order: u32,
    stages: u8,
}

struct Coverage {
    order: u32,
    spans: Vec<Range<u64>>,
}

impl Coverage {
    // Merge adjacent and overlapping reads, including out-of-order callbacks.
    // Ignore excess fragments rather than guessing that gaps were requested.
    fn record(&mut self, mut span: Range<u64>) {
        let first = self.spans.partition_point(|r| r.end < span.start);
        let mut end = first;
        while let Some(r) = self.spans.get(end) {
            if r.start > span.end {
                break;
            }
            span.start = span.start.min(r.start);
            span.end = span.end.max(r.end);
            end += 1;
        }
        if first != end {
            self.spans[first] = span;
            self.spans.drain(first + 1..end);
        } else if self.spans.len() < 16 {
            self.spans.insert(first, span);
        }
    }

    fn bytes(&self) -> u64 {
        self.spans.iter().map(|r| r.end - r.start).sum()
    }
}

// Separate from the 45-second startup predictor. Allocate counters only
// for touched 1 MiB spans, up to 8 MiB of u32s across the whole session.
const HEAT_SHIFT: u32 = 15;
const HEAT_SPAN: usize = 32;
const HEAT_SPANS: usize = 65_536;
const HEAT_FILES: usize = 32_768;
type HeatSpans = HashMap<u64, Box<[u32; HEAT_SPAN]>>;

#[derive(Serialize)]
struct FileHeat {
    #[serde(skip)]
    name: Arc<str>,
    size: u64,
    reads: u32,
    #[serde(serialize_with = "write_regions")]
    regions_32k: HeatSpans,
}

fn write_regions<S: serde::Serializer>(
    spans: &HeatSpans,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    use serde::ser::SerializeMap;
    let mut map = serializer.serialize_map(None)?;
    for (&span, hits) in spans {
        for (i, &count) in hits.iter().enumerate() {
            if count != 0 {
                map.serialize_entry(&(span * HEAT_SPAN as u64 + i as u64), &count)?;
            }
        }
    }
    map.end()
}

#[derive(Default)]
pub(super) struct SessionHeat {
    files: HashMap<usize, FileHeat>,
    spans: usize,
    pub limited: bool,
}

impl SessionHeat {
    fn record(&mut self, id: usize, name: &Arc<str>, size: u64, off: u64, len: usize) {
        use std::collections::hash_map::Entry;
        if len == 0 || off >= size {
            return;
        }
        let full = self.files.len() >= HEAT_FILES || self.spans >= HEAT_SPANS;
        let file = match self.files.entry(id) {
            Entry::Occupied(slot) => slot.into_mut(),
            Entry::Vacant(_) if full => {
                self.limited = true;
                return;
            }
            Entry::Vacant(slot) => slot.insert(FileHeat {
                name: name.clone(),
                size,
                reads: 0,
                regions_32k: HashMap::new(),
            }),
        };
        file.reads = file.reads.saturating_add(1);
        let first = off >> HEAT_SHIFT;
        let last = (off.saturating_add(len as u64).min(size) - 1) >> HEAT_SHIFT;
        let width = HEAT_SPAN as u64;
        for span in first / width..=last / width {
            let hits = match file.regions_32k.entry(span) {
                Entry::Occupied(slot) => slot.into_mut(),
                Entry::Vacant(_) if self.spans >= HEAT_SPANS => {
                    self.limited = true;
                    continue;
                }
                Entry::Vacant(slot) => {
                    self.spans += 1;
                    slot.insert(Box::new([0; HEAT_SPAN]))
                }
            };
            let base = span * width;
            let lo = first.saturating_sub(base) as usize;
            let hi = (last - base).min(width - 1) as usize;
            for count in &mut hits[lo..=hi] {
                *count = count.saturating_add(1);
            }
        }
    }

    pub fn publish(&self, path: &Path) -> Result<()> {
        use serde::Serializer;
        let path = std::path::absolute(path)?;
        let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("Heat directory")?)?;
        {
            let mut out = std::io::BufWriter::new(&mut tmp);
            serde_json::Serializer::new(&mut out)
                .collect_map(self.files.values().map(|file| (file.name.as_ref(), file)))?;
            out.flush()?;
        }
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(path)?;
        Ok(())
    }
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
    files: HashMap<usize, Coverage>,
    selected: HashMap<usize, StartupFile>,
    staged: Vec<StartupFile>,
    time_last_ms: u128,
    heat: Option<Box<SessionHeat>>,
}
pub(super) struct Volume {
    pub nodes: Vec<Node>,
    pub total: u64,
    paths: HashMap<Arc<str>, usize>,
    keys: Vec<Arc<str>>,
    reader: reader::Reader,
    activity: Mutex<Activity>,
    pub key: String,
    target_us: u64,
    frame_us: u64,
    start: Instant,
    first_read: OnceLock<Instant>,
    record_history: bool,
}
const PAGE: u64 = 65536;
const RECORD_LIMIT: usize = 8192;
const FILE_LIMIT: usize = 2048;
const STAGE_LIMIT: usize = 128;
const RELEARN_AFTER: u8 = 3;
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
        let mut list = reader.files.iter().collect::<Vec<_>>();
        list.sort_unstable_by(|a, b| a.0.cmp(b.0));
        ensure!(!list.is_empty(), "Empty archive");
        let mut nodes = vec![Node::new(String::new(), true, 0, 0)];
        let mut keys = vec![Arc::<str>::from("")];
        let mut paths = HashMap::from([(keys[0].clone(), 0usize)]);
        let mut total = 0u64;
        for (_, f) in list {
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
                if let Some(&j) = paths.get(key.as_str()) {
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
                    let key = Arc::<str>::from(key);
                    keys.push(key.clone());
                    paths.insert(key, id);
                    parent = id
                }
            }
            total = total.checked_add(f.size).context("Volume size overflow")?;
        }
        let key = reader.key();
        Ok(Self {
            keys,
            nodes,
            paths,
            total,
            reader,
            activity: Mutex::default(),
            key,
            target_us,
            frame_us,
            start: Instant::now(),
            first_read: OnceLock::new(),
            record_history: false,
        })
    }
    // Called only for a materialized copy whose Cloud Files sync flag is inconclusive.
    pub fn matches_contents(&self, name: &str, f: &mut File) -> Result<bool> {
        let Some(entry) = self.reader.files.get(&name.to_lowercase()) else {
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
            .get(name.trim_matches('\\').to_lowercase().as_str())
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
    fn history(&self, dir: &Path) -> Result<Option<History>> {
        let f = dir.join(format!("{}.json", self.key));
        if !f.is_file() {
            return Ok(None);
        }
        ensure!(f.metadata()?.len() < 512 * 1024, "Oversized history");
        let history: History = serde_json::from_slice(&fs::read(f)?)?;
        ensure!(history.archive == self.key, "Wrong archive history");
        Ok(Some(history))
    }

    pub fn startup_files(&self, dir: &Path, mut budget: u64) -> Result<Vec<usize>> {
        if budget == 0 {
            return Ok(Vec::new());
        }
        let Some(mut history) = self.history(dir)? else {
            return Ok(Vec::new());
        };
        history.files.sort_unstable_by_key(|f| (f.order, f.id));
        let mut ids = Vec::new();
        let mut selected = HashMap::new();
        for file in history.files {
            let Some(node) = self.nodes.get(file.id) else {
                continue;
            };
            if node.dir || node.size == 0 || node.size > budget || file.stages >= RELEARN_AFTER {
                continue;
            }
            if let std::collections::hash_map::Entry::Vacant(slot) = selected.entry(file.id) {
                slot.insert(file);
                ids.push(file.id);
                budget -= node.size;
                if ids.len() == STAGE_LIMIT || budget == 0 {
                    break;
                }
            }
        }
        self.activity.lock().unwrap().selected = selected;
        Ok(ids)
    }

    // Only files actually materialized by the caller miss their callbacks.
    // After three such launches, let Windows request them again to re-learn.
    pub fn staged(&self, id: usize) {
        let mut a = self.activity.lock().unwrap();
        if let Some(mut file) = a.selected.remove(&id) {
            file.stages += 1;
            a.staged.push(file);
        }
    }

    // Dokan requests exact ranges. Rank by observed use, then load unique
    // records in physical order. Never prefetch a record merely because it
    // shares a 64 KiB Windows page with a useful one.
    pub fn begin_dokan(&mut self, dir: &Path, hidden: impl Fn(usize) -> bool) -> Result<u64> {
        self.record_history = true;
        let Some(history) = self.history(dir)? else {
            return Ok(0);
        };
        let mut left = (self.reader.counters()[4] / 4).min(8 << 20);
        let mut plan = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (id, index) in history.records.into_iter().take(512) {
            if hidden(id) {
                continue;
            }
            let Some(file) = self
                .keys
                .get(id)
                .and_then(|k| self.reader.files.get(k.as_ref()))
            else {
                continue;
            };
            let Some(&(_, p)) = file.parts.get(index as usize) else {
                continue;
            };
            if p.len as u64 > left || !seen.insert(p.hash) {
                continue;
            }
            left -= p.len as u64;
            plan.push(p);
            if plan.len() == 128 || left == 0 {
                break;
            }
        }
        plan.sort_unstable_by_key(|p| p.offset);
        let mut bytes = 0;
        for p in plan {
            self.reader.preload(p)?;
            bytes += p.len as u64;
        }
        self.activity.lock().unwrap().preloaded = bytes;
        Ok(bytes)
    }
    pub fn warm(&self, dir: &Path) -> Result<()> {
        let Some(history) = self.history(dir)? else {
            return Ok(());
        };
        let staged = self.activity.lock().unwrap().staged.clone();
        let [_, _, decoded_before, _, capacity, _] = self.reader.counters();
        let limit = (capacity / 4).min(8 << 20);
        let mut buf = vec![0; PAGE as usize];
        let mut bytes = 0;
        for (id, page) in history.blocks.into_iter().take(128) {
            let Some(node) = self.nodes.get(id) else {
                continue;
            };
            let off = page.saturating_mul(PAGE);
            if node.dir || off >= node.size || staged.iter().any(|f| f.id == id) {
                continue;
            }
            // Staging may already have filled the LRU with files Windows
            // will read directly. Charge only the extra work of this warmup.
            if bytes + PAGE > limit || self.reader.counters()[2] - decoded_before >= limit {
                break;
            }
            bytes += self.stage_read(id, off, &mut buf)? as u64;
        }
        self.activity.lock().unwrap().preloaded = bytes;
        Ok(())
    }
    pub fn stage_read(&self, id: usize, off: u64, buf: &mut [u8]) -> Result<usize> {
        self.read_inner(id, off, buf, false)
    }
    pub fn enable_session_heat(&mut self) {
        self.activity.get_mut().unwrap().heat = Some(Box::default());
    }
    pub fn take_session_heat(&self) -> Option<Box<SessionHeat>> {
        self.activity.lock().ok()?.heat.take()
    }
    pub fn read(&self, id: usize, off: u64, buf: &mut [u8]) -> Result<usize> {
        self.read_inner(id, off, buf, true)
    }
    fn read_inner(&self, id: usize, off: u64, buf: &mut [u8], observe: bool) -> Result<usize> {
        let node = self.nodes.get(id).context("Unknown node")?;
        ensure!(!node.dir, "Cannot read directory");
        if off >= node.size || buf.is_empty() {
            return Ok(0);
        }
        if !observe {
            return self.reader.read_key(&self.keys[id], off, buf);
        }
        let start = Instant::now();
        let first = *self.first_read.get_or_init(|| start);
        let result = self.reader.read_key(&self.keys[id], off, buf);
        let elapsed = start.elapsed().as_micros().max(1) as u64;
        let age = start.saturating_duration_since(first);
        let training = age.as_secs() < 45;
        // Compute record boundaries outside the shared activity lock.
        let extents = result
            .as_ref()
            .ok()
            .copied()
            .filter(|n| training && *n > 0)
            .map(|n| {
                if self.record_history {
                    let parts = &self.reader.files[self.keys[id].as_ref()].parts;
                    let start = parts.partition_point(|(pos, _)| *pos <= off) - 1;
                    let end = parts.partition_point(|(pos, _)| *pos < off + n as u64);
                    start as u64..end as u64
                } else {
                    off / PAGE..(off + n as u64 - 1) / PAGE + 1
                }
            });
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
        a.time_last_ms = self.start.elapsed().as_millis();
        if let Some(heat) = a.heat.as_deref_mut() {
            heat.record(id, &self.keys[id], node.size, off, n);
        }
        if let Some(extents) = extents {
            let order = age.as_micros() as u32;
            if !self.record_history && (a.files.len() < FILE_LIMIT || a.files.contains_key(&id)) {
                let file = a.files.entry(id).or_insert_with(|| Coverage {
                    order,
                    spans: Vec::new(),
                });
                file.order = file.order.min(order);
                file.record(off..off + n as u64);
            }
            for page in extents {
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
        if a.errors != 0 || (a.pages.is_empty() && a.staged.is_empty()) {
            return Ok(());
        }
        let mut ranked = a.pages.iter().map(|(&k, &v)| (k, v)).collect::<Vec<_>>();
        let mut files: Vec<_> = a
            .staged
            .iter()
            .copied()
            .filter(|f| f.stages < RELEARN_AFTER && !a.files.contains_key(&f.id))
            .collect();
        for (&id, coverage) in &a.files {
            let size = self.nodes[id].size;
            // Only stage a whole file when at least 75% of its distinct bytes
            // were requested. Smaller working sets still use the page cache.
            if coverage.bytes() >= size - size / 4 {
                files.push(StartupFile {
                    id,
                    order: coverage.order,
                    stages: 0,
                });
            }
        }
        drop(a);
        files.sort_unstable_by_key(|f| (f.order, f.id));
        ranked.sort_unstable_by_key(|(_, v)| (std::cmp::Reverse(v.0), v.1));
        let items = ranked
            .into_iter()
            .take(if self.record_history { 512 } else { 128 })
            .map(|(k, _)| k)
            .collect();
        let (blocks, records) = if self.record_history {
            (vec![], items)
        } else {
            (items, vec![])
        };
        let h = History {
            archive: self.key.clone(),
            blocks,
            records,
            files,
        };
        fs::create_dir_all(dir)?;
        let mut f = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut f, &h)?;
        f.as_file().sync_all()?;
        f.persist(dir.join(format!("{}.json", self.key)))?;
        Ok(())
    }
    pub fn stats(&self) -> String {
        let [hits, loads, decoded, peak, cap, used] = self.reader.counters();
        let (_, joined, peak_loads) = self.reader.io_stats();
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
            "reads={} transferred={} allocated=0 errors={} decoded={} peak={} limit={} used={} hits={} misses={} warmed={} frame_us={} target_us={} over_target={} p95_upper_us={} p99_upper_us={} worst_us={} last_io_ms={} coalesced={joined} parallel_peak={peak_loads}",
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
        let (fetched, _, _) = self.reader.io_stats();
        let a = self.activity.lock().unwrap();
        (a.calls, a.requested, fetched, a.errors)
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
    let c = volume.reader.counters();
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
    fn session_heat_counts_late_reads_but_not_preheat_or_copy_on_write() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("input");
        fs::create_dir_all(root.join("Data"))?;
        let name = r"Data\ИгРА.PAK";
        fs::write(root.join(name), vec![5; 65539])?;
        let archive = t.path().join("test.gva");
        pack(&root, &archive)?;
        let open = || Volume::open(reader::Reader::open(&archive)?);
        let mut first = open()?;
        first.begin_dokan(t.path(), |_| false)?;
        let id = first.lookup(name).unwrap();
        first.read(id, 0, &mut [0; 1])?;
        assert!(first.take_session_heat().is_none());
        first.save(t.path())?;

        let mut v = open()?;
        v.enable_session_heat();
        assert!(v.begin_dokan(t.path(), |_| false)? > 0);
        let mut buf = vec![0; 65539];
        assert_eq!(v.stage_read(id, 0, &mut buf)?, buf.len());
        assert!(v.first_read.get().is_none());
        v.first_read
            .set(Instant::now() - std::time::Duration::from_secs(46))
            .unwrap();
        assert_eq!(v.read(id, 0, &mut buf[..32768])?, 32768);
        assert_eq!(v.read(id, 32767, &mut buf[..2])?, 2);
        assert_eq!(v.read(id, 32768, &mut buf)?, 32771);
        assert_eq!(v.read(id, 65539, &mut buf)?, 0);
        assert_eq!(v.read(id, 0, &mut [])?, 0);
        assert!(v.activity.lock().unwrap().pages.is_empty());
        let path = t.path().join("reads.json");
        let heat = v.take_session_heat().unwrap();
        assert!(!heat.limited);
        heat.publish(&path)?;
        let data = fs::read(&path)?;
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&data)?,
            serde_json::json!({
                "data\\игра.pak": {"size":65539, "reads":3, "regions_32k":{"0":2,"1":2,"2":1}}
            })
        );
        assert!(SessionHeat::default().publish(&path).is_err());
        assert_eq!(fs::read(path)?, data);
        Ok(())
    }

    #[test]
    fn session_heat_saturates_and_keeps_known_pages_after_the_limit() {
        let mut heat = SessionHeat::default();
        let key = Arc::<str>::from("file");
        let span = (HEAT_SPAN as u64) << HEAT_SHIFT;
        heat.record(1, &key, 3 * span, 2 * span - 1, 2);
        assert_eq!(heat.spans, 2);
        let file = heat.files.get_mut(&1).unwrap();
        assert_eq!(file.regions_32k[&1][HEAT_SPAN - 1], 1);
        assert_eq!(file.regions_32k[&2][0], 1);
        file.reads = u32::MAX;
        file.regions_32k.get_mut(&1).unwrap()[HEAT_SPAN - 1] = u32::MAX;
        heat.spans = HEAT_SPANS;
        heat.record(1, &key, 3 * span, 0, (2 * span + 1) as usize);
        assert!(heat.limited);
        let file = &heat.files[&1];
        assert_eq!(file.reads, u32::MAX);
        assert!(!file.regions_32k.contains_key(&0));
        assert_eq!(file.regions_32k[&1][HEAT_SPAN - 1], u32::MAX);
        assert_eq!(file.regions_32k[&2][0], 2);
        assert_eq!(file.regions_32k[&2][1], 0);
    }

    #[test]
    fn startup_files_count_unique_bytes_and_expire_after_three_stages() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("input");
        fs::create_dir(&root)?;
        fs::write(root.join("first"), vec![1; 32768])?;
        fs::write(root.join("second"), vec![2; 8192])?;
        fs::write(root.join("sparse"), vec![3; 256 * 1024])?;
        fs::write(root.join("internal"), vec![4; 8192])?;
        let path = t.path().join("test.gva");
        pack(&root, &path)?;
        let open = || Volume::open(reader::Reader::open(&path)?);
        let v = open()?;
        let first = v.lookup("first").unwrap();
        let second = v.lookup("second").unwrap();
        let sparse = v.lookup("sparse").unwrap();
        let internal = v.lookup("internal").unwrap();
        let mut buf = vec![0; 32768];
        assert_eq!(v.stage_read(internal, 0, &mut buf)?, 8192);
        assert!(v.first_read.get().is_none());
        assert_eq!(v.ranges().0, 0);
        // Out of order, with overlap. A repeatedly read table must not turn
        // the surrounding container into a whole-file startup candidate.
        v.read(first, 16384, &mut buf)?;
        v.read(first, 0, &mut buf[..18000])?;
        v.read(second, 0, &mut buf[..6144])?;
        for _ in 0..64 {
            v.read(sparse, 0, &mut buf[..4096])?;
        }
        v.save(t.path())?;
        let next = open()?;
        assert_eq!(next.startup_files(t.path(), 8192)?, [second]);
        assert!(next.startup_files(t.path(), 8191)?.is_empty());
        for pass in 0..3 {
            let next = open()?;
            let ids = next.startup_files(t.path(), u64::MAX)?;
            assert_eq!(ids, [first, second]);
            for id in ids {
                next.stage_read(id, 0, &mut buf)?;
                next.staged(id);
            }
            if pass == 0 {
                next.warm(t.path())?;
                assert_eq!(next.activity.lock().unwrap().preloaded, PAGE);
            }
            assert_eq!(next.ranges().0, 0);
            next.save(t.path())?;
        }
        let next = open()?;
        assert!(next.startup_files(t.path(), u64::MAX)?.is_empty());
        next.read(second, 0, &mut buf)?;
        next.save(t.path())?;
        assert_eq!(open()?.startup_files(t.path(), u64::MAX)?, [second]);
        Ok(())
    }

    #[test]
    fn legacy_page_history_and_late_reads_do_not_predict_whole_files() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("input");
        fs::create_dir(&root)?;
        fs::write(root.join("small"), [7; 128])?;
        let path = t.path().join("test.gva");
        pack(&root, &path)?;
        let v = Volume::open(reader::Reader::open(&path)?)?;
        let id = v.largest();
        let legacy = serde_json::json!({ "archive": v.key, "blocks": [[id, 0]] });
        fs::write(t.path().join(format!("{}.json", v.key)), legacy.to_string())?;
        v.warm(t.path())?;
        assert_eq!(v.activity.lock().unwrap().preloaded, 128);
        assert!(v.startup_files(t.path(), 128)?.is_empty());
        v.first_read
            .set(Instant::now() - std::time::Duration::from_secs(46))
            .unwrap();
        assert_eq!(v.read(id, 0, &mut [0; 128])?, 128);
        assert!(v.activity.lock().unwrap().files.is_empty());
        Ok(())
    }

    #[test]
    fn startup_list_is_bounded_and_skips_duplicate_or_invalid_entries() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("input");
        fs::create_dir(&root)?;
        for i in 0..130 {
            fs::write(root.join(format!("asset-{i}")), [1; 32])?;
        }
        let path = t.path().join("test.gva");
        pack(&root, &path)?;
        let v = Volume::open(reader::Reader::open(&path)?)?;
        let files = [0, usize::MAX, 1]
            .into_iter()
            .chain((1..=130).rev())
            .map(|id| StartupFile {
                id,
                order: 0,
                stages: 0,
            })
            .collect();
        let history = History {
            archive: v.key.clone(),
            blocks: vec![],
            records: vec![],
            files,
        };
        fs::write(
            t.path().join(format!("{}.json", v.key)),
            serde_json::to_vec(&history)?,
        )?;
        let ids = v.startup_files(t.path(), u64::MAX)?;
        assert_eq!(ids, (1..=128).collect::<Vec<_>>());
        Ok(())
    }

    #[test]
    fn preheat_uses_only_requested_distinct_records() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("input");
        fs::create_dir(&root)?;
        let bytes: Vec<u8> = (0..524288u32)
            .map(|n| (n ^ (n >> 8) ^ (n >> 16)) as u8)
            .collect();
        fs::write(root.join("a"), &bytes)?;
        fs::write(root.join("copy"), &bytes)?;
        let path = t.path().join("test.gva");
        pack_inner(&root, &path, true)?;
        let open = || Volume::open(reader::Reader::open(&path)?);
        let mut v = open()?;
        assert_eq!(v.begin_dokan(t.path(), |_| false)?, 0);
        let a = v.lookup("a").unwrap();
        let b = v.lookup("copy").unwrap();
        let (pos, part) = v.reader.files["a"].parts[1];
        for id in [a, a, b] {
            v.read(id, pos, &mut [0; 16])?;
        }
        v.save(t.path())?;
        let mut w = open()?;
        assert_eq!(w.begin_dokan(t.path(), |_| false)?, part.len as u64);
        assert_eq!(w.reader.counters()[1], 1);
        assert_eq!(w.ranges().0, 0);
        let mut out = [0; 16];
        w.read(a, pos, &mut out)?;
        assert_eq!(out, bytes[pos as usize..pos as usize + 16]);
        assert_eq!(w.reader.counters()[0], 1);
        assert_eq!(open()?.begin_dokan(t.path(), |id| id == a || id == b)?, 0);
        Ok(())
    }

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
        // Concurrent unaligned ranges, including EOF and overlapping reads,
        // with a one-record budget to exercise eviction during copies.
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for lane in 0..8 {
                let (v, data, start) = (&v, &data, &start);
                scope.spawn(move || {
                    let mut buf = vec![0; 65541];
                    start.wait();
                    for i in 0..8 {
                        let off = (lane * 131071 + i * 65537) % data.len();
                        let n = v.read(id, off as u64, &mut buf).unwrap();
                        assert_eq!(n, buf.len().min(data.len() - off));
                        assert_eq!(&buf[..n], &data[off..off + n]);
                    }
                });
            }
        });
        assert!(v.reader.counters()[3] <= MAX as u64);
        v.save(t.path())?;
        let w = Volume::open(reader::Reader::open(&a)?)?;
        w.warm(t.path())?;
        assert!(w.activity.lock().unwrap().preloaded > 0);
        Ok(())
    }
}
