//! Read only game assets. Never inspect account, launcher or service data.
use super::*;
#[path = "../../src/assets.rs"]
mod assets;
pub fn run(root: &Path, out: &Path) -> Result<()> {
    ensure!(
        root.is_dir() && !out.try_exists()?,
        "Expected a cache folder and a new CSV path"
    );
    let mut list = Vec::new();
    gather(root, Path::new(""), &mut list)?;
    let mut enc = codec::Encoder::default();
    let mut file = std::io::BufWriter::new(File::create_new(out)?);
    writeln!(
        file,
        "file;bytes;sample_bytes;encoded_sample;sample_saving_percent;decision"
    )?;
    let (mut count, mut total, mut sample, mut compressed, mut ok, mut useful, mut errors) =
        (0, 0u64, 0usize, 0usize, 0, 0u64, 0);
    for name in list {
        if !assets::asset(&name) {
            continue;
        }
        let p = root.join(&name);
        let attempt = (|| -> Result<(u64, usize, usize)> {
            let mut f = File::open(&p)?;
            let size = f.metadata()?.len();
            let block = 65536;
            let mut src = vec![0; block.min(size as usize)];
            let (mut n, mut c) = (0usize, 0usize);
            for offset in if size >= (3 * block) as u64 {
                vec![0, (size - block as u64) / 2, size - block as u64]
            } else {
                vec![0]
            } {
                f.seek(SeekFrom::Start(offset))?;
                f.read_exact(&mut src)?;
                n += src.len();
                c += encode_best(&mut enc, &src, false).0.len() + 49;
            }
            ensure!(f.metadata()?.len() == size, "Resource changed");
            Ok((size, n, c))
        })();
        let Ok((size, n, c)) = attempt else {
            errors += 1;
            continue;
        };
        let rate = if n == 0 {
            0.
        } else {
            100. * (1. - c as f64 / n as f64)
        };
        count += 1;
        total += size;
        sample += n;
        compressed += c;
        let decision = if rate >= 10. && size >= 65536 {
            ok += 1;
            useful += size;
            "test_full_copy"
        } else {
            "skip"
        };
        writeln!(
            file,
            "\".\\{}\";{size};{n};{c};{rate:.3};{decision}",
            name.display().to_string().replace('"', "\"\"")
        )?;
    }
    file.flush()?;
    println!(
        "files={count} total={total} sampled={sample} encoded={compressed} candidates={ok} candidate_bytes={useful} unreadable={errors}"
    );
    Ok(())
}
