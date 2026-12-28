//! Independent codec. Interleaved records are transformed outside the codec.
//! Four separate byte alphabets carry operations, data, match distance
//! exponents and remainders. Each may fall back to verbatim storage.
use anyhow::{Context, Result, bail, ensure};
const SCALE: u32 = 4096;
const FLOOR: u32 = 1 << 23;
fn raw(src: &[u8]) -> Vec<u8> {
    let mut v = vec![0];
    v.extend_from_slice(src);
    v
}
fn entropy(src: &[u8]) -> Vec<u8> {
    if src.len() < 32 {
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
    // Large alphabets use a compact dense frequency table. Small alphabets
    // use symbol/frequency pairs. Bound the work on high entropy data.
    let dense = used > 92;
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
    let mut out = vec![if dense { 5 } else { 6 }];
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
    for (pos, &b) in src.iter().enumerate().rev() {
        let x = &mut states[pos & 3];
        let i = b as usize;
        let f = freq[i];
        while *x >= f * ((FLOOR >> 12) << 8) {
            out.push(*x as u8);
            *x >>= 8
        }
        *x = ((*x / f) << 12) + start[i] + *x % f;
    }
    for x in states.into_iter().rev() {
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
fn expand(mut src: &[u8], len: usize) -> Result<Vec<u8>> {
    let mode = read::<1>(&mut src)?[0];
    match mode {
        0 => {
            ensure!(src.len() == len, "Literal length");
            return Ok(src.to_vec());
        }
        1 => {
            ensure!(src.len() == 1, "Run length");
            return Ok(vec![src[0]; len]);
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
    Ok(out)
}
fn key(b: &[u8], p: usize) -> usize {
    let word = u32::from_le_bytes(b[p..p + 4].try_into().unwrap());
    (word.wrapping_mul(0x9e3779b1) >> 16) as usize
}
#[derive(Default)]
pub struct Encoder {
    head: Vec<u32>,
    prev: Vec<u32>,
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
impl Encoder {
    pub fn encode(&mut self, src: &[u8]) -> Vec<u8> {
        let mut plain = entropy(src);
        if src.len() < 64 || plain.len() <= 2 {
            return plain;
        }
        let mut cmd = vec![];
        let mut lits = vec![];
        let mut codes = vec![];
        let mut extra = vec![];
        let mut packed = vec![];
        let mut bits_out = Bits::default();
        self.head.resize(65536, u32::MAX);
        self.head.fill(u32::MAX);
        self.prev.resize(src.len(), u32::MAX);
        let mut p = 0;
        let mut start = 0;
        let mut last = 0;
        while p + 4 <= src.len() {
            let mut j = self.head[key(src, p)] as usize;
            let mut best = 3;
            let mut dist = 0;
            let cap = src.len() - p;
            for _ in 0..16 {
                if j >= p {
                    break;
                }
                if src[j + best] == src[p + best] && src[j..j + 4] == src[p..p + 4] {
                    let mut n = 4;
                    while n + 8 <= cap && src[j + n..j + n + 8] == src[p + n..p + n + 8] {
                        n += 8
                    }
                    while n < cap && src[j + n] == src[p + n] {
                        n += 1
                    }
                    if n > best {
                        best = n;
                        dist = p - j;
                        if n == cap || n >= 512 {
                            break;
                        }
                    }
                }
                j = self.prev[j] as usize;
            }
            let end = if dist == 0 || best == 4 && dist > 16384 {
                p + 1
            } else {
                emit(&src[start..p], &mut cmd, &mut lits);
                cmd.push(128 + (best - 4).min(127) as u8);
                if best >= 131 {
                    bits_out.push(&mut packed, best - 131, 18);
                    extra.extend_from_slice(&((best - 131) as u32).to_le_bytes()[..3])
                }
                if last == dist {
                    codes.push(0)
                } else {
                    let bits = dist.ilog2() as usize;
                    codes.push((bits + 1) as u8);
                    bits_out.push(&mut packed, dist - (1 << bits), bits);
                    extra.extend_from_slice(
                        &((dist - (1 << bits)) as u32).to_le_bytes()[..bits.div_ceil(8)],
                    );
                    last = dist;
                }
                start = p + best;
                start
            };
            while p < end && p + 4 <= src.len() {
                let k = key(src, p);
                self.prev[p] = self.head[k];
                self.head[k] = p as u32;
                p += if end - p > 96 { 4 } else { 1 };
            }
            p = end;
        }
        emit(&src[start..], &mut cmd, &mut lits);
        let mut out = vec![3];
        if bits_out.count > 0 {
            packed.push(bits_out.value as u8)
        }
        for (i, v) in [cmd, lits, codes, extra].into_iter().enumerate() {
            let mut block = entropy(&v);
            let mut len = v.len();
            if i == 3 && !packed.is_empty() && packed.len() + 1 < block.len() {
                out[0] = 4;
                len = packed.len();
                block = raw(&packed);
            }
            out.extend_from_slice(&(len as u32).to_le_bytes());
            out.extend_from_slice(&(block.len() as u32).to_le_bytes());
            out.extend_from_slice(&block);
        }
        if out.len() < plain.len() {
            plain = out
        }
        plain
    }
}
pub fn decode(mut src: &[u8], len: usize) -> Result<Vec<u8>> {
    let packed = src.first() == Some(&4);
    if !packed && src.first() != Some(&3) {
        return expand(src, len);
    }
    src = &src[1..];
    let mut fields = [vec![], vec![], vec![], vec![]];
    for field in &mut fields {
        let n = u32::from_le_bytes(read(&mut src)?) as usize;
        let size = u32::from_le_bytes(read(&mut src)?) as usize;
        ensure!(n <= len * 2 && size <= src.len(), "Bad field size");
        *field = expand(&src[..size], n)?;
        src = &src[size..];
    }
    ensure!(src.is_empty(), "Trailing bytes");
    let [cmd, lits, codes, extra] = fields;
    let mut literals = lits.as_slice();
    let mut d = codes.as_slice();
    let mut e = extra.as_slice();
    let mut bits = Bits::default();
    let mut out = Vec::with_capacity(len);
    let mut last = 0;
    for c in cmd {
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
            let pos = out.len() - last;
            while n > 0 {
                let take = n.min(out.len() - pos);
                out.extend_from_within(pos..pos + take);
                n -= take
            }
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
            }
        }
    }
}
