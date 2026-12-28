//! Независимые блоки GPK1. Длина истории ограничена блоком.
//! Управляющий байт 0..127 даёт 1..128 литералов, 128..254 даёт совпадение 4..130.
//! Значение 255 даёт длину 131 + u16. Расстояние кодируется как u16 минус единица.
use anyhow::{Result, bail, ensure};

#[derive(Default)]
pub struct Encoder {
    head: Vec<u32>,
    previous: Vec<u32>,
    delta: Vec<u8>,
    scratch: Vec<u8>,
}
fn prefix(a: &[u8], b: &[u8]) -> usize {
    let mut i = 0;
    while i + 8 <= b.len() {
        let x = u64::from_le_bytes(a[i..i + 8].try_into().unwrap())
            ^ u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        if x != 0 {
            return i + (x.trailing_zeros() / 8) as usize;
        }
        i += 8;
    }
    while i < b.len() && a[i] == b[i] {
        i += 1
    }
    i
}
fn literals(mut b: &[u8], out: &mut Vec<u8>) {
    while !b.is_empty() {
        let n = b.len().min(128);
        out.push((n - 1) as u8);
        out.extend_from_slice(&b[..n]);
        b = &b[n..];
    }
}
fn key(b: &[u8], i: usize) -> usize {
    let v = u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    (v.wrapping_mul(2654435761) >> 16) as usize
}
fn compress(src: &[u8], depth: usize, head: &mut Vec<u32>, prev: &mut Vec<u32>, out: &mut Vec<u8>) {
    head.resize(65536, u32::MAX);
    head.fill(u32::MAX);
    prev.resize(src.len(), u32::MAX);
    out.clear();
    let (mut pos, mut start) = (0, 0);
    while pos + 4 <= src.len() {
        let h = key(src, pos);
        let mut j = head[h] as usize;
        let max = (src.len() - pos).min(65535 + 131);
        let (mut len, mut distance) = (3, 0);
        for _ in 0..depth {
            if j >= pos || pos - j > 65536 {
                break;
            }
            if src[j + len] == src[pos + len] && src[j..j + 4] == src[pos..pos + 4] {
                let n = 4 + prefix(&src[j + 4..j + max], &src[pos + 4..pos + max]);
                if n > len {
                    len = n;
                    distance = pos - j;
                }
                if len == max || len >= 2048 {
                    break;
                }
            }
            j = prev[j] as usize;
        }
        if distance == 0 {
            prev[pos] = head[h];
            head[h] = pos as u32;
            pos += 1;
            continue;
        }
        literals(&src[start..pos], out);
        if len >= 131 {
            out.push(255);
            out.extend_from_slice(&((len - 131) as u16).to_le_bytes());
        } else {
            out.push(128 + (len - 4) as u8);
        }
        out.extend_from_slice(&((distance - 1) as u16).to_le_bytes());
        let end = pos + len;
        // На длинных сериях достаточно опорных точек и плотного хвоста.
        while pos < end && pos + 4 <= src.len() {
            let h = key(src, pos);
            prev[pos] = head[h];
            head[h] = pos as u32;
            pos += if end - pos > 64 && len > 256 { 8 } else { 1 };
        }
        pos = end;
        start = end;
    }
    literals(&src[start..], out)
}
impl Encoder {
    pub fn encode(&mut self, src: &[u8], depth: usize) -> (u8, Vec<u8>) {
        if src.is_empty() {
            return (0, vec![]);
        }
        if src.iter().all(|v| *v == src[0]) {
            return (3, vec![src[0]]);
        }
        compress(
            src,
            depth,
            &mut self.head,
            &mut self.previous,
            &mut self.scratch,
        );
        let mut best = if self.scratch.len() < src.len() {
            (1, self.scratch.clone())
        } else {
            (0, src.to_vec())
        };
        if best.1.len() > 32 {
            self.delta.clear();
            self.delta.push(src[0]);
            self.delta
                .extend(src.windows(2).map(|p| p[1].wrapping_sub(p[0])));
            compress(
                &self.delta,
                depth,
                &mut self.head,
                &mut self.previous,
                &mut self.scratch,
            );
            if self.scratch.len() < best.1.len() {
                best = (2, self.scratch.clone())
            }
        }
        best
    }
}
fn word(data: &[u8], i: &mut usize) -> Result<usize> {
    let Some(raw) = data.get(*i..*i + 2) else {
        bail!("Обрыв ссылки")
    };
    *i += 2;
    Ok(u16::from_le_bytes(raw.try_into()?) as usize)
}
pub fn decode(mode: u8, data: &[u8], expected: usize, out: &mut Vec<u8>) -> Result<()> {
    ensure!(expected > 0 && expected <= 262144, "Неверный размер блока");
    out.clear();
    out.reserve(expected);
    match mode {
        0 => {
            ensure!(data.len() == expected, "Неверная длина");
            out.extend_from_slice(data)
        }
        3 => {
            ensure!(data.len() == 1, "Неверная серия");
            out.resize(expected, data[0]);
        }
        1 | 2 => {
            let mut i = 0;
            while i < data.len() {
                let tag = data[i];
                i += 1;
                if tag < 128 {
                    let n = tag as usize + 1;
                    ensure!(
                        out.len() + n <= expected && i + n <= data.len(),
                        "Неверная длина литерала"
                    );
                    out.extend_from_slice(&data[i..i + n]);
                    i += n;
                } else {
                    let mut n = if tag == 255 {
                        131 + word(data, &mut i)?
                    } else {
                        4 + (tag - 128) as usize
                    };
                    let dist = 1 + word(data, &mut i)?;
                    ensure!(
                        out.len() + n <= expected && dist <= out.len(),
                        "Неверная ссылка"
                    );
                    let start = out.len() - dist;
                    while n > 0 {
                        let k = n.min(out.len() - start);
                        out.extend_from_within(start..start + k);
                        n -= k;
                    }
                }
            }
            ensure!(out.len() == expected, "Обрыв данных");
            if mode == 2 {
                for j in 1..out.len() {
                    out[j] = out[j].wrapping_add(out[j - 1]);
                }
            }
        }
        _ => bail!("Неизвестный метод GPK1"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip() {
        let mut enc = Encoder::default();
        let mut seed = 42u32;
        let mut result = vec![];
        for size in [
            1, 2, 3, 4, 127, 128, 129, 130, 131, 256, 1024, 4096, 65535, 65536, 65666, 131072,
            262144,
        ] {
            for ty in 0..6 {
                let data = (0..size)
                    .map(|k| {
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        match ty {
                            0 => 0,
                            1 => k as u8,
                            2 => (k % 3) as u8,
                            3 => (seed >> 24) as u8,
                            4 => {
                                if k % 17 == 0 {
                                    seed as u8
                                } else {
                                    33
                                }
                            }
                            _ => (k / 11) as u8,
                        }
                    })
                    .collect::<Vec<_>>();
                let (kind, p) = enc.encode(&data, 16);
                assert!(p.len() <= data.len());
                decode(kind, &p, size, &mut result).unwrap();
                assert_eq!(data, result);
            }
        }
    }
    #[test]
    fn invalid() {
        for data in [
            &[255u8][..],
            &[128, 0, 0],
            &[0, 12, 255, 255, 255, 0, 0],
            &[127, 1],
        ] {
            assert!(decode(1, data, 8, &mut vec![]).is_err());
        }
    }
}
