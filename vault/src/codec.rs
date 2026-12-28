//! Independent codec. Interleaved records are transformed outside the codec.
//! Four separate byte alphabets carry operations, data, match distance
//! exponents and remainders. Each may fall back to verbatim storage.
use anyhow::{Context, Result, bail, ensure};
use std::{borrow::Cow, collections::VecDeque};
const SCALE: u32 = 4096;
const FLOOR: u32 = 1 << 23;
// GVA1 mode 2 saves three four-byte states. Limit its serial dependency
// chain to short fields, keeping large alphabets and long streams interleaved.
const SINGLE_STATE_LIMIT: usize = 1024;
fn raw(src: &[u8]) -> Vec<u8> {
    let mut v = vec![0];
    v.extend_from_slice(src);
    v
}
fn entropy(src: &[u8]) -> Vec<u8> {
    encode_alphabet::<false>(src)
}
fn encode_alphabet<const DENSE: bool>(src: &[u8]) -> Vec<u8> {
    if src.len() < if DENSE { 11 } else { 32 } {
        // Even a tiny command or distance stream can be a single run.
        if src.len() > 1 && src.iter().all(|&b| b == src[0]) {
            return vec![1, src[0]];
        }
        return raw(src);
    }
    let mut counts = [0u32; 256];
    for &b in src {
        counts[b as usize] += 1
    }
    let used = counts.iter().filter(|&&c| c != 0).count() as u32;
    if used == 1 {
        return vec![1, src[0]];
    }
    // Bound the work on high entropy data.
    if used >= 220 {
        let cost: f64 = counts
            .iter()
            .filter(|&&c| c != 0)
            .map(|&c| c as f64 * (src.len() as f64 / c as f64).log2())
            .sum();
        if cost / 8. + 255. >= src.len() as f64 {
            return raw(src);
        }
    }
    let mut freq = [0u32; 256];
    let mut start = [0u32; 256];
    let mut sum = 0;
    for (i, &n) in counts.iter().enumerate() {
        if n > 0 {
            freq[i] = 1 + n * (SCALE - used) / src.len() as u32;
            sum += freq[i]
        }
    }
    let top = (0..256).max_by_key(|&i| counts[i]).unwrap();
    // Distribute rounding residuals across frequent symbols. Giving them all
    // to the most common byte is expensive on nearly uniform distributions.
    let mut ranked: Vec<_> = (0..256).filter(|&i| counts[i] > 0).collect();
    ranked.sort_unstable_by_key(|&i| std::cmp::Reverse(counts[i]));
    for &i in ranked.iter().take((SCALE - sum) as usize) {
        freq[i] += 1;
        sum += 1
    }
    freq[top] += SCALE - sum;
    // Both four-state modes share the same rANS payload.
    // Dense tables escape frequencies >= 255 with two additional bytes.
    let dense_size = 256 + 2 * freq.iter().filter(|&&n| n >= 255).count();
    let dense = dense_size < 3 * used as usize;
    let single = DENSE && !dense && src.len() <= SINGLE_STATE_LIMIT;
    let mode = if single {
        2
    } else if dense {
        5
    } else {
        6
    };
    let mut out = vec![mode];
    sum = 0;
    for (i, &n) in freq.iter().enumerate() {
        start[i] = sum;
        sum += n;
        if dense {
            out.push(n.min(255) as u8);
            if n >= 255 {
                out.extend_from_slice(&(n as u16).to_le_bytes())
            }
        } else if n > 0 {
            out.push(i as u8);
            out.extend_from_slice(&(n as u16).to_le_bytes())
        }
    }
    let begin = out.len();
    let mut states = [FLOOR; 4];
    let mask = if single { 0 } else { 3 };
    for (pos, &b) in src.iter().enumerate().rev() {
        let x = &mut states[pos & mask];
        let i = b as usize;
        let f = freq[i];
        while *x >= f * ((FLOOR >> 12) << 8) {
            out.push(*x as u8);
            *x >>= 8
        }
        *x = ((*x / f) << 12) + start[i] + *x % f;
    }
    for x in states[..=mask].iter().rev() {
        out.extend_from_slice(&x.to_be_bytes())
    }
    out[begin..].reverse();
    if out.len() >= src.len() + 1 {
        raw(src)
    } else {
        out
    }
}
fn read<const N: usize>(r: &mut &[u8]) -> Result<[u8; N]> {
    ensure!(r.len() >= N, "Incomplete record");
    let (a, b) = r.split_at(N);
    *r = b;
    Ok(a.try_into()?)
}
fn expand(mut src: &[u8], len: usize) -> Result<Cow<'_, [u8]>> {
    let mode = read::<1>(&mut src)?[0];
    match mode {
        0 => {
            ensure!(src.len() == len, "Literal length");
            return Ok(Cow::Borrowed(src));
        }
        1 => {
            ensure!(src.len() == 1, "Run length");
            return Ok(Cow::Owned(vec![src[0]; len]));
        }
        2 | 5 | 6 => (),
        _ => bail!("Unknown alphabet"),
    }
    let mut table = [0u8; 4096];
    let mut sum = 0;
    let mut freq = [0u32; 256];
    let mut start = [0u32; 256];
    let mut symbol = 0usize;
    while if mode == 5 { symbol < 256 } else { sum < SCALE } {
        let (i, n) = if mode == 5 {
            let i = symbol;
            symbol += 1;
            let mut n = read::<1>(&mut src)?[0] as u32;
            if n == 0 {
                continue;
            }
            if n == 255 {
                n = u16::from_le_bytes(read(&mut src)?) as u32
            }
            (i, n)
        } else {
            (
                read::<1>(&mut src)?[0] as usize,
                u16::from_le_bytes(read(&mut src)?) as u32,
            )
        };
        ensure!(
            freq[i] == 0 && n > 0 && sum + n <= SCALE,
            "Bad frequency table"
        );
        freq[i] = n;
        start[i] = sum;
        table[sum as usize..(sum + n) as usize].fill(i as u8);
        sum += n;
    }
    ensure!(sum == SCALE, "Bad frequency total");
    let mask = if mode == 2 { 0 } else { 3 };
    let mut states = [FLOOR; 4];
    for x in &mut states[..=mask] {
        *x = u32::from_le_bytes(read(&mut src)?);
        ensure!((FLOOR..FLOOR * 256).contains(x), "Bad initial state");
    }
    let mut out = Vec::with_capacity(len);
    for pos in 0..len {
        let x = &mut states[pos & mask];
        let slot = *x & 4095;
        let b = table[slot as usize];
        out.push(b);
        *x = freq[b as usize] * (*x >> 12) + slot - start[b as usize];
        while *x < FLOOR {
            *x = *x * 256 + read::<1>(&mut src)?[0] as u32
        }
    }
    ensure!(src.is_empty() && states == [FLOOR; 4], "Bad final state");
    Ok(Cow::Owned(out))
}
fn key(b: &[u8], p: usize) -> usize {
    let word = u32::from_le_bytes(b[p..p + 4].try_into().unwrap());
    (word.wrapping_mul(0x9e3779b1) >> 16) as usize
}
#[derive(Default)]
pub struct Encoder {
    head: Vec<u32>,
    prev: Vec<u32>,
    path: Vec<Step>,
}
#[derive(Clone, Copy, Default)]
struct Match {
    len: usize,
    dist: usize,
}
impl Match {
    // Estimated savings in bits. The distance code is usually cheaper than
    // a literal, and reusing it requires no remainder bits. The dense pass
    // only uses this estimate to guide parsing, never to pick the final size.
    fn gain(self, last: usize) -> usize {
        if self.len == 0 {
            return 0;
        }
        let distance = if self.dist == last {
            0
        } else {
            4 + self.dist.ilog2() as usize
        };
        let extra = if self.len >= 131 { 18 } else { 0 };
        self.len * 8 - distance - extra
    }
}
fn match_len(src: &[u8], p: usize, j: usize) -> usize {
    if src[j..j + 4] != src[p..p + 4] {
        return 0;
    }
    let cap = src.len() - p;
    let mut n = 4;
    while n + 8 <= cap && src[j + n..j + n + 8] == src[p + n..p + n + 8] {
        n += 8
    }
    while n < cap && src[j + n] == src[p + n] {
        n += 1
    }
    n
}
fn emit(src: &[u8], cmd: &mut Vec<u8>, lits: &mut Vec<u8>) {
    for part in src.chunks(128) {
        cmd.push((part.len() - 1) as u8);
        lits.extend_from_slice(part)
    }
}
#[derive(Default)]
struct Bits {
    value: u32,
    count: usize,
}
impl Bits {
    fn push(&mut self, out: &mut Vec<u8>, v: usize, n: usize) {
        self.value |= (v as u32) << self.count;
        self.count += n;
        while self.count >= 8 {
            out.push(self.value as u8);
            self.value >>= 8;
            self.count -= 8;
        }
    }
    fn get(&mut self, src: &mut &[u8], n: usize) -> Result<usize> {
        while self.count < n {
            self.value |= (read::<1>(src)?[0] as u32) << self.count;
            self.count += 8
        }
        let val = self.value & ((1 << n) - 1);
        self.value >>= n;
        self.count -= n;
        Ok(val as usize)
    }
}
// Every parser feeds the same GVA1 command and entropy writers.
#[derive(Default)]
struct Streams {
    cmd: Vec<u8>,
    lits: Vec<u8>,
    codes: Vec<u8>,
    extra: Vec<u8>,
    packed: Vec<u8>,
    bits: Bits,
    last: usize,
}
impl Streams {
    fn reference(&mut self, len: usize, dist: usize) {
        self.cmd.push(128 + (len - 4).min(127) as u8);
        if len >= 131 {
            self.bits.push(&mut self.packed, len - 131, 18);
            self.extra
                .extend_from_slice(&((len - 131) as u32).to_le_bytes()[..3]);
        }
        if self.last == dist {
            self.codes.push(0);
        } else {
            let bits = dist.ilog2() as usize;
            let remainder = dist - (1 << bits);
            self.codes.push((bits + 1) as u8);
            self.bits.push(&mut self.packed, remainder, bits);
            self.extra
                .extend_from_slice(&(remainder as u32).to_le_bytes()[..bits.div_ceil(8)]);
            self.last = dist;
        }
    }

    fn finish<const DENSE: bool>(mut self) -> Vec<u8> {
        let mut out = vec![3];
        if self.bits.count > 0 {
            self.packed.push(self.bits.value as u8);
        }
        for (i, v) in [self.cmd, self.lits, self.codes, self.extra]
            .into_iter()
            .enumerate()
        {
            let mut block = encode_alphabet::<DENSE>(&v);
            let mut len = v.len();
            if i == 3
                && !self.packed.is_empty()
                && block.len() > 2
                && (DENSE || self.packed.len() + 1 < block.len())
            {
                // Mode 4 is bit-packed before alphabet coding. Repeating
                // bit patterns can become runs even when byte-aligned
                // distance remainders alternate. Compare the actual fields.
                let packed = if DENSE {
                    encode_alphabet::<true>(&self.packed)
                } else {
                    raw(&self.packed)
                };
                if packed.len() < block.len() {
                    out[0] = 4;
                    len = self.packed.len();
                    block = packed;
                }
            }
            out.extend_from_slice(&(len as u32).to_le_bytes());
            out.extend_from_slice(&(block.len() as u32).to_le_bytes());
            out.extend_from_slice(&block);
        }
        out
    }
}

// Minimum estimated bit cost from a position to the end of the record.
// The path uses 12 bytes per input byte plus a sentinel (about 3 MiB max).
#[derive(Default, Clone, Copy)]
struct Step {
    bits: u32,
    len: u32,
    dist: u32,
}
const CHAIN: usize = 8;
const MAX_MATCH: usize = 512;
const GROUP: usize = 16;
const COMMAND_BITS: u32 = 8;
const DISTANCE_BITS: u32 = 4;

fn literal_prices(src: &[u8]) -> ([u32; 256], u32) {
    let mut counts = [0u32; 256];
    for &byte in src {
        counts[byte as usize] += 1;
    }
    let mut prices = [8; 256];
    let mut total = 0;
    for (price, count) in prices.iter_mut().zip(counts) {
        if count != 0 {
            *price = (src.len() as f64 / count as f64)
                .log2()
                .round()
                .clamp(1., 8.) as u32;
            total += count * *price;
        }
    }
    (prices, total)
}

// All match lengths in this interval have the same token cost. Query the
// cheapest suffix, skipping entire groups whose minima are already known.
fn cheapest_end(path: &[Step], minima: &[usize], mut begin: usize, end: usize) -> usize {
    let mut best = end;
    while begin < end {
        let i = if begin % GROUP == 0 && begin + GROUP <= end {
            begin += GROUP;
            minima[begin / GROUP - 1]
        } else {
            begin += 1;
            begin - 1
        };
        if path[i].bits < path[best].bits {
            best = i;
        }
    }
    best
}

impl Encoder {
    pub fn encode(&mut self, src: &[u8]) -> Vec<u8> {
        let plain = entropy(src);
        if src.len() < 64 || plain.len() <= 2 {
            return plain;
        }
        let greedy = self.encode_lz::<false>(src);
        if greedy.len() < plain.len() {
            greedy
        } else {
            plain
        }
    }
    /// Compare complete GVA1 encodings for the chosen transform only.
    pub fn encode_dense(&mut self, src: &[u8]) -> Vec<u8> {
        let mut best = self.encode(src);
        if src.len() <= SINGLE_STATE_LIMIT && best.len() > 11 {
            let compact = encode_alphabet::<true>(src);
            if compact.len() < best.len() {
                best = compact;
            }
        }
        // A mode byte and four streams with two lengths and a mode each.
        if src.len() < 64 || best.len() <= 1 + 4 * (8 + 1) {
            return best;
        }
        let lazy = self.encode_lz::<true>(src);
        if lazy.len() < best.len() {
            best = lazy;
        }
        let optimal = self.encode_optimal(src);
        if optimal.len() < best.len() {
            best = optimal;
        }
        best
    }
    fn insert(&mut self, src: &[u8], p: usize) {
        let k = key(src, p);
        self.prev[p] = self.head[k];
        self.head[k] = p as u32;
    }
    fn find_match<const DENSE: bool>(&self, src: &[u8], p: usize, last: usize) -> Match {
        let mut j = self.head[key(src, p)] as usize;
        let mut best = Match::default();
        let limit = if DENSE { 32 } else { 16 };
        for _ in 0..limit {
            if j >= p {
                break;
            }
            let probe = best.len.max(3);
            if src[j + probe] == src[p + probe] {
                let len = match_len(src, p, j);
                if len > best.len {
                    best = Match { len, dist: p - j };
                    if len == src.len() - p || len >= 512 {
                        break;
                    }
                }
            }
            j = self.prev[j] as usize;
        }
        if best.len == 4 && best.dist > 16384 && !(DENSE && last == best.dist) {
            best = Match::default();
        }
        // A repeat may be outside the bounded chain or slightly shorter
        // than the longest match. Its distance code has no extra bits.
        if DENSE && last != 0 && last <= p && last != best.dist {
            let repeat = Match {
                len: match_len(src, p, p - last),
                dist: last,
            };
            if repeat.gain(last) > best.gain(last) {
                return repeat;
            }
        }
        best
    }
    fn reset_index(&mut self, len: usize) {
        self.head.resize(65536, u32::MAX);
        self.head.fill(u32::MAX);
        self.prev.resize(len, u32::MAX);
    }

    fn encode_lz<const DENSE: bool>(&mut self, src: &[u8]) -> Vec<u8> {
        let mut streams = Streams::default();
        self.reset_index(src.len());
        let mut p = 0;
        let mut start = 0;
        while p + 4 <= src.len() {
            let last = streams.last;
            let current = self.find_match::<DENSE>(src, p, last);
            let mut indexed = p;
            if DENSE && (4..=64).contains(&current.len) && p + 4 < src.len() {
                // Look ahead by a single byte. It must already be in the
                // chain so a run starting at p + 1 can use distance one.
                self.insert(src, p);
                indexed += 1;
                let next = self.find_match::<true>(src, p + 1, last);
                let literal_cmd = if (p - start) % 128 == 0 { 8 } else { 0 };
                if next.gain(last) > current.gain(last) + literal_cmd {
                    p += 1;
                    continue;
                }
            }
            let Match { len: best, dist } = current;
            let end = if dist == 0 {
                p + 1
            } else {
                emit(&src[start..p], &mut streams.cmd, &mut streams.lits);
                streams.reference(best, dist);
                start = p + best;
                start
            };
            while indexed < end && indexed + 4 <= src.len() {
                self.insert(src, indexed);
                indexed += if end - indexed > 96 { 4 } else { 1 };
            }
            p = end;
        }
        emit(&src[start..], &mut streams.cmd, &mut streams.lits);
        streams.finish::<DENSE>()
    }

    // Exact shortest path for this bounded graph and fixed prices, not an
    // estimate of the final byte count. Position is the only state. Actual
    // repeat-distance discounts and rANS tables are applied by Streams.
    fn optimal_path(&mut self, src: &[u8]) {
        let n = src.len();
        self.reset_index(n);
        for p in 0..n.saturating_sub(3) {
            self.insert(src, p);
        }
        // Avoid geometric capacity growth as records vary in size.
        self.path
            .reserve_exact((n + 1).saturating_sub(self.path.len()));
        self.path.resize(n + 1, Step::default());
        self.path[n] = Step::default();
        let mut minima = vec![n; n / GROUP + 1];
        let (prices, mut prefix) = literal_prices(src);
        // For each legal end q of a literal run, minimize
        // cost[q] + prefix[q] - prefix[p] + COMMAND_BITS. The deque keeps
        // the minimum over the next 128 positions in amortized constant time.
        let mut runs = VecDeque::with_capacity(129);
        runs.push_back((n, prefix));
        let mut adjacent = Match::default();
        for p in (0..n).rev() {
            prefix -= prices[src[p] as usize];
            if runs.front().unwrap().0 > p + 128 {
                runs.pop_front();
            }
            let &(end, weight) = runs.front().unwrap();
            let mut best = Step {
                bits: weight - prefix + COMMAND_BITS,
                len: (end - p) as u32,
                dist: 0,
            };
            if p + 4 <= n {
                let right = std::mem::take(&mut adjacent);
                let cap = MAX_MATCH.min(n - p);
                let mut covered = 3;
                let mut j = self.prev[p] as usize;
                for _ in 0..CHAIN {
                    if j >= p {
                        break;
                    }
                    // The chain runs nearest first. Shorter lengths already
                    // covered by an earlier distance cannot get cheaper.
                    if src[j + covered] == src[p + covered] {
                        let dist = p - j;
                        // Reuse an exact match at p + 1 and j + 1. Periodic
                        // records would otherwise rescan 512 bytes per step.
                        let len = if dist == right.dist && src[p] == src[j] {
                            (right.len + 1).min(cap)
                        } else {
                            match_len(&src[..p + cap], p, j)
                        };
                        if len > covered {
                            adjacent = Match { len, dist };
                            let base = COMMAND_BITS + DISTANCE_BITS + dist.ilog2();
                            // At 131 bytes GVA1 adds an 18-bit length field.
                            for (lo, hi, bits) in [
                                (covered + 1, len.min(130), base),
                                ((covered + 1).max(131), len, base + 18),
                            ] {
                                if lo > hi {
                                    continue;
                                }
                                let q = cheapest_end(&self.path, &minima, p + lo, p + hi);
                                let cost = bits + self.path[q].bits;
                                if cost < best.bits {
                                    best = Step {
                                        bits: cost,
                                        len: (q - p) as u32,
                                        dist: dist as u32,
                                    };
                                }
                            }
                            covered = len;
                            if covered == cap {
                                break;
                            }
                        }
                    }
                    j = self.prev[j] as usize;
                }
            }
            self.path[p] = best;
            let group = &mut minima[p / GROUP];
            if (p + 1) % GROUP == 0 || best.bits < self.path[*group].bits {
                *group = p;
            }
            let weight = best.bits + prefix;
            while runs.back().is_some_and(|&(_, old)| old > weight) {
                runs.pop_back();
            }
            runs.push_back((p, weight));
        }
    }

    fn encode_optimal(&mut self, src: &[u8]) -> Vec<u8> {
        self.optimal_path(src);
        let mut streams = Streams::default();
        let mut p = 0;
        while p < src.len() {
            let step = self.path[p];
            let end = p + step.len as usize;
            if step.dist == 0 {
                emit(&src[p..end], &mut streams.cmd, &mut streams.lits);
            } else {
                streams.reference(step.len as usize, step.dist as usize);
            }
            p = end;
        }
        streams.finish::<true>()
    }
}
// The caller checks the distance and final output bound before copying.
fn copy_match(out: &mut Vec<u8>, distance: usize, mut len: usize) {
    let pos = out.len() - distance;
    if distance == 1 {
        out.resize(out.len() + len, out[pos]);
        return;
    }
    if len >= 64 && matches!(distance, 2 | 4) {
        // Seed the doubling copy with a whole repeated tile. Both distances
        // divide 64, so the next byte is still in phase with the source.
        let word = if distance == 2 {
            [out[pos], out[pos + 1], out[pos], out[pos + 1]]
        } else {
            [out[pos], out[pos + 1], out[pos + 2], out[pos + 3]]
        };
        let mut tile = [0; 64];
        for chunk in tile.chunks_exact_mut(4) {
            chunk.copy_from_slice(&word);
        }
        out.extend_from_slice(&tile);
        len -= tile.len();
    }
    while len > 0 {
        let take = len.min(out.len() - pos);
        out.extend_from_within(pos..pos + take);
        len -= take;
    }
}

pub fn decode(mut src: &[u8], len: usize) -> Result<Vec<u8>> {
    let packed = src.first() == Some(&4);
    if !packed && src.first() != Some(&3) {
        return Ok(expand(src, len)?.into_owned());
    }
    src = &src[1..];
    // Verbatim fields borrow the record for the duration of this call.
    let mut fields: [Cow<'_, [u8]>; 4] = Default::default();
    for field in &mut fields {
        let n = u32::from_le_bytes(read(&mut src)?) as usize;
        let size = u32::from_le_bytes(read(&mut src)?) as usize;
        ensure!(n <= len * 2 && size <= src.len(), "Bad field size");
        *field = expand(&src[..size], n)?;
        src = &src[size..];
    }
    ensure!(src.is_empty(), "Trailing bytes");
    let [cmd, lits, codes, extra] = fields;
    let mut literals = lits.as_ref();
    let mut d = codes.as_ref();
    let mut e = extra.as_ref();
    let mut bits = Bits::default();
    let mut out = Vec::with_capacity(len);
    let mut last = 0;
    for &c in cmd.iter() {
        if c < 128 {
            let n = c as usize + 1;
            ensure!(n <= literals.len() && out.len() + n <= len, "Bad literal");
            out.extend_from_slice(&literals[..n]);
            literals = &literals[n..];
        } else {
            let mut n = c as usize - 124;
            if c == 255 && packed {
                n += bits.get(&mut e, 18)?
            } else if c == 255 {
                let [a, b, c] = read(&mut e)?;
                n += u32::from_le_bytes([a, b, c, 0]) as usize
            }
            let code = read::<1>(&mut d)?[0] as usize;
            if code > 0 {
                ensure!(code <= 18, "Bad distance");
                if packed {
                    last = (1 << (code - 1)) + bits.get(&mut e, code - 1)?;
                } else {
                    let count = (code - 1).div_ceil(8);
                    let mut tail = [0u8; 4];
                    tail[..count].copy_from_slice(e.get(..count).context("Distance truncated")?);
                    e = &e[count..];
                    last = (1 << (code - 1)) + u32::from_le_bytes(tail) as usize;
                }
            }
            ensure!(
                n + out.len() <= len && last > 0 && last <= out.len(),
                "Invalid reference"
            );
            copy_match(&mut out, last, n);
        }
    }
    ensure!(
        out.len() == len && literals.is_empty() && e.is_empty() && d.is_empty() && bits.value == 0,
        "Length mismatch"
    );
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verbatim_fields_borrow_the_record() {
        let record = [0, 7, 8, 9];
        let bytes = expand(&record, 3).unwrap();
        assert!(matches!(bytes, Cow::Borrowed(_)));
        assert_eq!(bytes.as_ptr(), record[1..].as_ptr());
        assert!(expand(&record, 2).is_err());
    }

    #[test]
    fn overlapping_matches_follow_bytewise_copy() {
        let prefix: Vec<_> = (0u8..19).collect();
        for distance in [1, 2, 3, 4, 5, 8, 19] {
            for len in [4, 5, 31, 63, 64, 65, 127, 128, 130, 131, 259, 65537] {
                let mut expected = prefix.clone();
                for _ in 0..len {
                    expected.push(expected[expected.len() - distance]);
                }
                let mut streams = Streams::default();
                emit(&prefix, &mut streams.cmd, &mut streams.lits);
                streams.reference(len, distance);
                let encoded = streams.finish::<false>();
                let actual = decode(&encoded, expected.len()).unwrap();
                assert_eq!(actual, expected, "distance={distance} len={len}");
                assert!(decode(&encoded, expected.len() - 1).is_err());
            }
        }
    }

    #[test]
    fn short_runs() {
        assert_eq!(entropy(&[]), [0]);
        assert_eq!(entropy(&[7]), [0, 7]);
        assert_eq!(entropy(&[7, 8]), [0, 7, 8]);
        for n in 2..=32 {
            let src = vec![7; n];
            let encoded = entropy(&src);
            assert_eq!(encoded, [1, 7]);
            assert_eq!(decode(&encoded, n).unwrap(), src);
        }
    }

    #[test]
    fn dense_short_alphabets_use_legacy_single_state() {
        for n in [11, 12, 17, 31, 32, 63, 256, 511, 1023, 1024, 1025] {
            let src: Vec<_> = (0u8..3).cycle().take(n).collect();
            let compact = encode_alphabet::<true>(&src);
            assert!(compact.len() <= entropy(&src).len());
            if n >= 32 {
                assert_eq!(compact[0], if n <= SINGLE_STATE_LIMIT { 2 } else { 6 });
            }
            assert_eq!(decode(&compact, n).unwrap(), src);
            assert!(decode(&compact[..compact.len() - 1], n).is_err());
        }
    }

    #[test]
    fn packed_remainders_can_collapse_into_one_run() {
        let make = || {
            let mut s = Streams::default();
            emit(&(0u8..18).collect::<Vec<_>>(), &mut s.cmd, &mut s.lits);
            for distance in [17, 18].into_iter().cycle().take(256) {
                s.reference(4, distance);
            }
            s
        };
        let normal = make().finish::<false>();
        let dense = make().finish::<true>();
        assert_eq!(normal[0], 3);
        assert_eq!(dense[0], 4);
        // Alternating remainders 1 and 2 become the repeated byte 0x21.
        assert!(dense.ends_with(&[1, 0x21]));
        assert!(dense.len() + 48 < normal.len());
        let len = 18 + 4 * 256;
        assert_eq!(decode(&dense, len).unwrap(), decode(&normal, len).unwrap());
    }
    #[test]
    fn frequency_header_uses_actual_byte_cost() {
        // 92 equally frequent symbols cost 276 bytes sparse or 256 dense.
        let uniform: Vec<_> = (0u8..92).cycle().take(92 * 64).collect();
        // 93 symbols with 15 escaped frequencies cost 279 sparse or 286 dense.
        let mut skewed: Vec<_> = (0u8..15).cycle().take(15 * 400).collect();
        skewed.extend(15..93);
        for (src, mode) in [(uniform, 5), (skewed, 6)] {
            let encoded = entropy(&src);
            assert_eq!(encoded[0], mode);
            assert_eq!(decode(&encoded, src.len()).unwrap(), src);
        }
    }
    #[test]
    fn lazy_parse_can_skip_a_short_match() {
        // Matching [254, 0, 1, 2] immediately splits the second copy.
        // A single literal lets the following 96 bytes use one reference.
        let mut src: Vec<_> = (0u8..96).collect();
        src.extend_from_slice(&[254, 0, 1, 2, 253, 254]);
        src.extend(0..96);
        let mut enc = Encoder::default();
        let greedy = enc.encode(&src);
        let dense = enc.encode_dense(&src);
        assert!(dense.len() < greedy.len());
        assert_eq!(decode(&dense, src.len()).unwrap(), src);
    }

    #[test]
    fn optimal_path_matches_exhaustive_search() {
        // At most eight possible distances when four bytes remain. Enumerate
        // every legal tokenization without hash chains or cached suffix costs.
        fn brute(src: &[u8], p: usize, prices: &[u32; 256]) -> u32 {
            if p == src.len() {
                return 0;
            }
            let mut best = u32::MAX;
            let mut bits = 8;
            for end in p + 1..=src.len() {
                bits += prices[src[end - 1] as usize];
                best = best.min(bits + brute(src, end, prices));
            }
            for dist in 1..=p {
                for end in p + 4..=src.len() {
                    if src[p..end] != src[p - dist..end - dist] {
                        break;
                    }
                    best = best.min(12 + dist.ilog2() + brute(src, end, prices));
                }
            }
            best
        }
        let mut enc = Encoder::default();
        for src in [
            b"".as_slice(),
            b"x",
            b"abcdefghij",
            b"aaaaaaaaaaaa",
            b"abccabccabc",
            b"abababacabab",
            b"abcdxabcdabc",
        ] {
            let (prices, _) = literal_prices(src);
            let optimal = enc.encode_optimal(src);
            assert_eq!(enc.path[0].bits, brute(src, 0, &prices));
            assert_eq!(decode(&optimal, src.len()).unwrap(), src);
        }
    }

    #[test]
    fn optimal_path_handles_length_boundaries() {
        let mut enc = Encoder::default();
        for n in [127u32, 128, 129] {
            let src: Vec<_> = (0..n).map(|i| i as u8).collect();
            enc.optimal_path(&src);
            assert_eq!(enc.path[0].bits, 7 * n + 8 * n.div_ceil(128));
        }
        // A 131-byte reference costs 18 extra bits. Here one more literal
        // and a 130-byte reference are cheaper. Long references still win.
        for (n, expected) in [(131, 21), (132, 22), (513, 39), (514, 40)] {
            let src = vec![18; n];
            let optimal = enc.encode_optimal(&src);
            assert_eq!(enc.path[0].bits, expected);
            assert_eq!(decode(&optimal, n).unwrap(), src);
        }
    }

    #[test]
    fn optimal_parse_looks_beyond_one_literal() {
        let mut src: Vec<_> = (0u8..96).collect();
        src.extend([254, 253, 0, 1, 252]);
        src.extend(96..111);
        src.extend([254, 253]);
        src.extend(0..96);
        let mut enc = Encoder::default();
        let lazy = enc.encode_lz::<true>(&src);
        let optimal = enc.encode_optimal(&src);
        assert!(optimal.len() < lazy.len());
        assert_eq!(enc.encode_dense(&src), optimal);
        assert_eq!(decode(&optimal, src.len()).unwrap(), src);
    }

    #[test]
    fn codec() {
        let mut e = Encoder::default();
        let mut x = 1u32;
        for n in [1, 11, 32, 64, 131, 256, 2000, 65535, 262144] {
            for m in [1, 2, 5, 73, 256] {
                let b: Vec<_> = (0..n)
                    .map(|_| {
                        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                        ((x >> 12) % m) as u8
                    })
                    .collect();
                let a = e.encode(&b);
                assert_eq!(decode(&a, n).unwrap(), b);
                assert!(decode(&a[..a.len() - 1], n).is_err());
                let dense = e.encode_dense(&b);
                assert!(dense.len() <= a.len());
                assert_eq!(decode(&dense, n).unwrap(), b);
                assert!(decode(&dense[..dense.len() - 1], n).is_err());
            }
        }
    }
}
