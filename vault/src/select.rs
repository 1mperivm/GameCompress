//! Pick a reversible representation before writing a GVA1 record.
use super::{codec::Encoder, lanes};

const TAGS: [u8; 17] = [1, 2, 3, 4, 5, 8, 9, 10, 11, 12, 13, 16, 17, 18, 19, 20, 21];
const PROBE_SIZE: usize = 8192;

fn histogram_cost(bytes: &[u8]) -> u32 {
    let mut hist = [0u32; 256];
    for &b in bytes {
        hist[b as usize] += 1;
    }
    hist.iter()
        .filter(|&&n| n > 0)
        .map(|&n| n * (15 - n.ilog2()))
        .sum()
}

// The LZ parser needs at least four equal bytes. Count distinct four-byte
// windows approximately in 2 KiB. Collisions can only affect the shortlist.
fn distinct_words(bytes: &[u8]) -> u32 {
    let mut seen = [0u64; 256];
    for window in bytes.windows(4) {
        let word = u32::from_le_bytes(window.try_into().unwrap());
        let slot = (word.wrapping_mul(0x9e3779b1) >> 18) as usize;
        seen[slot >> 6] |= 1 << (slot & 63);
    }
    seen.iter().map(|bits| bits.count_ones()).sum()
}

struct Probe {
    tag: u8,
    histogram: u32,
    ordered: u32,
    input: Vec<u8>,
}

fn shortlist(block: &[u8]) -> [Probe; 3] {
    let sample = &block[..block.len().min(PROBE_SIZE)];
    let original = histogram_cost(sample);
    let mut candidates = TAGS.map(|tag| {
        let input = lanes(sample, tag, false);
        // A pure permutation never changes the histogram.
        let cost = if tag < 8 {
            original
        } else {
            histogram_cost(&input)
        };
        // Keep the previous two histogram finalists. XOR predictors compete
        // for the third slot alongside all other remaining transforms.
        Probe {
            tag,
            histogram: if tag < 16 { cost } else { u32::MAX },
            ordered: cost * (3 + distinct_words(&input)),
            input: if sample.len() == block.len() {
                input
            } else {
                Vec::new()
            },
        }
    });
    candidates.sort_unstable_by_key(|p| (p.histogram, p.tag));
    let [first, second, rest @ ..] = candidates;
    let third = rest.into_iter().min_by_key(|p| (p.ordered, p.tag)).unwrap();
    [first, second, third]
}

pub(super) fn encode_best(enc: &mut Encoder, block: &[u8], dense: bool) -> (Vec<u8>, u8, usize) {
    let baseline = enc.encode(block);
    let initial = baseline.len().min(block.len());
    let eligible = block.len() >= 2048 && initial > 128;
    let mut kind = 0;
    let mut data = baseline;

    if dense {
        let mut winner = None;
        if block.len() >= 32 && initial > 2 {
            for tag in TAGS {
                let input = lanes(block, tag, false);
                let trial = enc.encode(&input);
                if trial.len() < data.len().min(initial) {
                    data = trial;
                    kind = tag;
                    winner = Some(input);
                }
            }
        }
        // Spend the deeper search on just one input. Keep the greedy result
        // even if the dense encoder changes its fallback policy later.
        let trial = enc.encode_dense(winner.as_deref().unwrap_or(block));
        if trial.len() < data.len() {
            data = trial;
        }
    } else if eligible {
        let mut best = None;
        let mut best_len = initial;
        for probe in shortlist(block) {
            let input = if probe.input.len() == block.len() {
                probe.input
            } else {
                lanes(block, probe.tag, false)
            };
            let trial = enc.encode(&input);
            if trial.len() < best_len {
                best_len = trial.len();
                best = Some((trial, probe.tag));
            }
        }
        // Charge for reversing a transform once, against the untransformed
        // baseline. Two transformed candidates can differ by a single byte.
        if let Some((trial, tag)) = best {
            if trial.len() + 16 < initial {
                data = trial;
                kind = tag;
            }
        }
    }
    if data.len() >= block.len() {
        (block.to_vec(), 255, initial)
    } else {
        (data, kind, initial)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::decode;

    fn random() -> impl FnMut() -> u8 {
        let mut x = 7u32;
        move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        }
    }

    fn checked(block: &[u8], dense: bool) -> (u8, usize) {
        let mut enc = Encoder::default();
        let (data, tag, initial) = encode_best(&mut enc, block, dense);
        assert_eq!(initial, enc.encode(block).len().min(block.len()));
        assert!(data.len() <= initial);
        if tag == 255 {
            assert_eq!(data, block);
        } else {
            let unpacked = decode(&data, block.len()).unwrap();
            assert_eq!(lanes(&unpacked, tag, true), block);
        }
        (tag, data.len())
    }

    #[test]
    fn periodic_lanes_with_identical_histograms() {
        let mut next = random();
        let lengths = [
            11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71,
        ];
        let streams = lengths.map(|n| (0..n).map(|_| next() & 15).collect::<Vec<_>>());
        let mut block = Vec::new();
        for i in 0..512 {
            for stream in &streams {
                block.push(stream[i % stream.len()]);
            }
        }
        assert_eq!(shortlist(&block).map(|p| p.tag), [1, 2, 4]);
        for dense in [false, true] {
            let (tag, size) = checked(&block, dense);
            assert_eq!(tag, 4);
            assert!(size < 600, "stored {size} bytes");
        }
    }

    #[test]
    fn xor_predictor_for_bit_changes_and_partial_last_record() {
        let mut next = random();
        let mut block = vec![0u8; PROBE_SIZE + 13];
        for i in 0..block.len() {
            let prev = if i < 16 { 0 } else { block[i - 16] };
            block[i] = prev ^ (1 << (next() & 7));
        }
        assert_eq!(checked(&block, false).0, 20);
        assert_eq!(checked(&block, true).0, 20);
    }

    #[test]
    fn short_and_incompressible_records_never_expand() {
        let mut next = random();
        let block: Vec<_> = (0..8192).map(|_| next()).collect();
        for len in [0, 1, 32, 63, 64, 2047, 2048, 8192] {
            for dense in [false, true] {
                checked(&block[..len], dense);
            }
        }
        assert_eq!(checked(&[7; 8192], true), (0, 2));
    }

    #[test]
    fn dense_can_shrink_a_short_record_without_lz_or_a_transform() {
        // Two sparse frequencies, one state and 24 bits of rANS payload.
        let src: Vec<_> = [0x51u8, 0xa2].into_iter().cycle().take(24).collect();
        assert_eq!(checked(&src, false), (255, 24));
        assert_eq!(checked(&src, true), (0, 14));
    }
}
