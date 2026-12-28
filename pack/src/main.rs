mod codec;
#[path = "../../src/tuning.rs"]
mod tuning;
use anyhow::{Context, Result, bail, ensure};
use codec::{Encoder, decode};
use rayon::prelude::*;
use std::{
    env,
    fs::{self, File},
    hint::black_box,
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Instant,
};
use tuning::Profile;
const MIB: usize = 1048576;
const MAGIC: &[u8; 4] = b"GPK1";
#[derive(Clone, Copy, Debug)]
struct Config {
    block: usize,
    depth: usize,
    threads: usize,
}

fn tune(data: &[u8], p: &Profile, verbose: bool) -> Result<Config> {
    let local = Profile::default();
    let l3 = p.l3_bytes.min(local.l3_bytes).max(MIB);
    let mem = local.free_ram.min(p.free_ram).min(p.physical_ram) / 64;
    let threads = (local.threads.min(p.threads) / 2)
        .clamp(1, 4)
        .min((mem as usize / (8 * MIB)).max(1))
        .min((l3 / (2 * MIB)).max(1));
    let frame = if p.frame_ms > 0. {
        p.frame_ms.clamp(1., 50.)
    } else {
        8.33
    };
    let tail = if p.mean_fps > 0. {
        (p.frame_p99_ms * p.mean_fps / 1000.).clamp(1., 2.)
    } else {
        1.
    };
    let budget = (frame * 1000. * 0.025 / tail).max(25.);
    let bandwidth = if p.plain_mib_s > 0. {
        p.plain_mib_s.clamp(10., 20000.)
    } else {
        1000.
    };
    let mut best = Config {
        block: 65536,
        depth: 8,
        threads,
    };
    let mut best_score = f64::INFINITY;
    if data.is_empty() {
        return Ok(best);
    }
    let mut enc = Encoder::default();
    let mut out = vec![];
    if verbose {
        println!("block,depth,input,packed,encode_ms,decode_mib_s,p95_us,score")
    }
    for block in [16384, 65536, 262144] {
        if block > 65536 && (l3 < threads * 3 * MIB || mem < 16 * MIB as u64) {
            continue;
        }
        for depth in [4, 32, 96] {
            let mut timing = [0.; 3];
            let mut parts = vec![];
            for t in &mut timing {
                parts.clear();
                let start = Instant::now();
                parts.extend(data.chunks(block).map(|d| enc.encode(black_box(d), depth)));
                *t = start.elapsed().as_secs_f64() * 1000.;
            }
            timing.sort_by(f64::total_cmp);
            let stored = parts.iter().map(|(_, x)| x.len() + 5).sum::<usize>();
            let mut ns = vec![];
            for _ in 0..5 {
                for ((kind, payload), chunk) in parts.iter().zip(data.chunks(block)) {
                    let t = Instant::now();
                    decode(*kind, black_box(payload), chunk.len(), &mut out)?;
                    ns.push(t.elapsed().as_nanos() as u64);
                    ensure!(out == chunk, "Ошибка калибровки");
                }
            }
            ns.sort();
            let p95 = ns[(ns.len() * 95).div_ceil(100) - 1] as f64 / 1000.;
            let rate =
                5. * data.len() as f64 / MIB as f64 * 1e9 / ns.iter().sum::<u64>().max(1) as f64;
            let ratio = stored as f64 / data.len() as f64;
            let transfer = ratio * block.min(data.len()) as f64 / MIB as f64 / bandwidth * 1e6;
            let pressure = (p95 + transfer + p.random_p95_us.clamp(0., 100000.))
                / (budget + p.random_p95_us.clamp(0., 100000.));
            let score = ratio
                + 0.07 * (p95 / budget - 1.).max(0.)
                + 0.015 * pressure
                + 0.002 * (timing[1] / (data.len() as f64 / MIB as f64)).min(30.);
            if verbose {
                println!(
                    "{block},{depth},{},{stored},{:.3},{rate:.1},{p95:.2},{score:.5}",
                    data.len(),
                    timing[1]
                );
            }
            if score < best_score {
                best_score = score;
                best = Config {
                    block,
                    depth,
                    threads,
                };
            }
        }
    }
    Ok(best)
}

fn sample(f: &mut File) -> Result<Vec<u8>> {
    let n = f.metadata()?.len();
    let mut v = vec![];
    if n <= (3 * MIB) as u64 {
        f.read_to_end(&mut v)?;
    } else {
        for i in 0..3 {
            f.seek(SeekFrom::Start((n - MIB as u64) * i / 2))?;
            f.take(MIB as u64).read_to_end(&mut v)?;
        }
    }
    f.rewind()?;
    Ok(v)
}
fn pack(mut f: File, mut w: impl Write, c: Config) -> Result<()> {
    let len = f.metadata()?.len();
    w.write_all(MAGIC)?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(&(c.block as u32).to_le_bytes())?;
    let mut h = blake3::Hasher::new();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(c.threads)
        .build()?;
    let mut workers: Vec<_> = (0..c.threads).map(|_| Encoder::default()).collect();
    let mut batch = vec![0; c.threads * 8 * c.block];
    let mut left = len;
    while left > 0 {
        let k = left.min(batch.len() as u64) as usize;
        f.read_exact(&mut batch[..k])?;
        h.update(&batch[..k]);
        let results: Vec<_> = pool.install(|| {
            batch[..k]
                .par_chunks(c.block * 8)
                .zip(workers.par_iter_mut())
                .map(|(chunk, enc)| {
                    chunk
                        .chunks(c.block)
                        .map(|b| enc.encode(b, c.depth))
                        .collect::<Vec<_>>()
                })
                .collect()
        });
        for (mode, bytes) in results.into_iter().flatten() {
            w.write_all(&[mode])?;
            w.write_all(&(bytes.len() as u32).to_le_bytes())?;
            w.write_all(&bytes)?;
        }
        left -= k as u64;
    }
    ensure!(f.read(&mut [0])? == 0, "Файл изменился в процессе чтения");
    w.write_all(h.finalize().as_bytes())?;
    w.flush()?;
    Ok(())
}
fn read<const N: usize>(r: &mut impl Read) -> Result<[u8; N]> {
    let mut a = [0u8; N];
    r.read_exact(&mut a)?;
    Ok(a)
}
fn unpack(mut r: impl Read, mut w: impl Write) -> Result<()> {
    ensure!(&read::<4>(&mut r)? == MAGIC, "Это не архив GPK1");
    let mut left = u64::from_le_bytes(read(&mut r)?);
    let block = u32::from_le_bytes(read(&mut r)?) as usize;
    ensure!(
        [16384, 65536, 262144].contains(&block),
        "Неверный размер блока"
    );
    let mut h = blake3::Hasher::new();
    let mut out = vec![];
    let mut data = vec![0; block];
    while left != 0 {
        let n = left.min(block as u64) as usize;
        let mode = read::<1>(&mut r)?[0];
        let m = u32::from_le_bytes(read(&mut r)?) as usize;
        ensure!(m > 0 && m <= n, "Размер данных выходит за границы");
        r.read_exact(&mut data[..m])?;
        decode(mode, &data[..m], n, &mut out)?;
        h.update(&out);
        w.write_all(&out)?;
        left -= n as u64;
    }
    ensure!(
        h.finalize().as_bytes() == &read::<32>(&mut r)? && r.read(&mut [0])? == 0,
        "Нарушена целостность архива"
    );
    w.flush()?;
    Ok(())
}
fn run() -> Result<()> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    let cmd = args.first().and_then(|a| a.to_str()).unwrap_or("help");
    if !matches!(cmd, "pack" | "unpack" | "verify" | "bench") {
        println!(
            "GamePack 0.1  |  GPK1\n  GamePack pack INPUT OUTPUT.gpk [PROFILE.json]\n  GamePack unpack ARCHIVE.gpk OUTPUT\n  GamePack verify ARCHIVE.gpk\n  GamePack bench INPUT [PROFILE.json]"
        );
        return Ok(());
    }
    let file = Path::new(args.get(1).context("Укажите файл")?);
    ensure!(file.is_file(), "Ожидается обычный файл");
    let mut f = File::open(file)?;
    if cmd == "verify" {
        unpack(BufReader::new(f), io::sink())?;
        println!("OK");
        return Ok(());
    }
    let mut config = None;
    if cmd == "bench" || cmd == "pack" {
        let selected = args
            .get(if cmd == "bench" { 2 } else { 3 })
            .map(PathBuf::from);
        let default = env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|p| p.join(r"GameCompress\profiles\latest-tuning.json"))
            .filter(|p| p.is_file());
        let profile: Profile = if let Some(path) = selected.or(default) {
            serde_json::from_slice(&fs::read(path)?)?
        } else {
            Profile::default()
        };
        ensure!(profile.revision == 1, "Неподдерживаемая версия профиля");
        let cfg = tune(&sample(&mut f)?, &profile, cmd == "bench")?;
        eprintln!(
            "GPK1 · block {} KiB · depth {} · threads {} · L3 {} MiB",
            cfg.block / 1024,
            cfg.depth,
            cfg.threads,
            profile.l3_bytes / MIB
        );
        if cmd == "bench" {
            return Ok(());
        }
        config = Some(cfg);
    }
    let dest = Path::new(args.get(2).context("Укажите новый выходной файл")?);
    if dest.try_exists()? {
        bail!("Выходной файл существует. Перезапись запрещена.")
    }
    let mut tmp = tempfile::NamedTempFile::new_in(
        dest.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    if let Some(c) = config {
        pack(f, BufWriter::new(tmp.as_file_mut()), c)?;
        tmp.as_file_mut().rewind()?;
        unpack(BufReader::new(tmp.as_file_mut()), io::sink())?;
    } else {
        unpack(BufReader::new(f), BufWriter::new(tmp.as_file_mut()))?;
    }
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(dest)?;
    println!(
        "OK · {} → {} bytes",
        file.metadata()?.len(),
        dest.metadata()?.len()
    );
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        eprintln!("{e:#}");
        std::process::exit(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive() {
        for data in [vec![], vec![0; 100], b"tests test tool".repeat(90000)] {
            let mut f = tempfile::tempfile().unwrap();
            f.write_all(&data).unwrap();
            f.rewind().unwrap();
            let mut buf = vec![];
            pack(
                f,
                &mut buf,
                Config {
                    block: 16384,
                    depth: 32,
                    threads: 2,
                },
            )
            .unwrap();
            let mut result = vec![];
            unpack(&buf[..], &mut result).unwrap();
            assert_eq!(data, result);
            *buf.last_mut().unwrap() ^= 1;
            assert!(unpack(&buf[..], io::sink()).is_err());
            assert!(unpack(&buf[..buf.len() / 2], io::sink()).is_err());
        }
    }
}
