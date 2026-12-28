//! User-mode request dispatcher for an independent read-only driver or an engine.
//! Input/output pipes only. No path in a request can open a host filesystem file.
//! A future kernel adapter can reuse the byte protocol. See DRIVER.md.
use super::*;
use stream::Volume;
const HEADER: usize = 28;
const LIMIT: usize = 1 << 20;
const BAD: u32 = 1;
const MISSING: u32 = 2;
const TYPE: u32 = 3;
const IO: u32 = 4;
fn reply(w: &mut impl Write, tag: u32, status: u32, body: &[u8]) -> Result<()> {
    w.write_all(b"GVR1")?;
    for n in [tag, status, body.len() as u32] {
        w.write_all(&n.to_le_bytes())?
    }
    w.write_all(body)?;
    w.flush()?;
    Ok(())
}
fn entry(v: &Volume, id: usize, out: &mut Vec<u8>) {
    let n = &v.nodes[id];
    debug_assert!(n.parent < v.nodes.len());
    let name = n.path.rsplit('\\').next().unwrap_or("").as_bytes();
    out.extend_from_slice(&(id as u32).to_le_bytes());
    out.extend_from_slice(&u32::from(n.dir).to_le_bytes());
    out.extend_from_slice(&n.size.to_le_bytes());
    out.extend_from_slice(&(name.len() as u32).to_le_bytes());
    out.extend_from_slice(name);
}
fn u32at(h: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(h[i..i + 4].try_into().unwrap())
}
fn dispatch(v: &Volume, mut r: impl Read, mut w: impl Write) -> Result<()> {
    ensure!(v.nodes.len() <= u32::MAX as usize, "Too many nodes");
    let mut h = [0; HEADER];
    let mut payload = Vec::new();
    let mut data = Vec::new();
    loop {
        if r.read(&mut h[..1])? == 0 {
            break;
        }
        r.read_exact(&mut h[1..])?;
        ensure!(&h[..4] == b"GVR1", "Unknown protocol");
        let tag = u32at(&h, 4);
        let op = u32at(&h, 8);
        let id = u32at(&h, 12) as usize;
        let offset = u64::from_le_bytes(h[16..24].try_into()?);
        let count = u32at(&h, 24) as usize;
        data.clear();
        let err = match op {
            1 => {
                ensure!(count <= 32768, "Oversize path");
                payload.resize(count, 0);
                r.read_exact(&mut payload)?;
                match std::str::from_utf8(&payload) {
                    Ok(path) if id == 0 && offset == 0 && !path.contains(['\0', '/', ':']) => {
                        if let Some(i) = v.lookup(path) {
                            entry(v, i, &mut data);
                            0
                        } else {
                            MISSING
                        }
                    }
                    _ => BAD,
                }
            }
            2 | 3 | 4 => {
                let Some(n) = v.nodes.get(id) else {
                    reply(&mut w, tag, MISSING, &[])?;
                    continue;
                };
                match op {
                    2 if !n.dir => TYPE,
                    2 if count > 1024 || count == 0 => BAD,
                    2 => {
                        for &sub in n.children.iter().skip(usize::try_from(offset)?).take(count) {
                            entry(v, sub, &mut data)
                        }
                        0
                    }
                    3 if n.dir => TYPE,
                    3 if count > LIMIT => BAD,
                    3 => {
                        data.resize(count.min(n.size.saturating_sub(offset) as usize), 0);
                        match v.read(id, offset, &mut data) {
                            Ok(len) => {
                                data.truncate(len);
                                0
                            }
                            Err(_) => IO,
                        }
                    }
                    4 if offset == 0 && count == 0 => {
                        entry(v, id, &mut data);
                        0
                    }
                    _ => BAD,
                }
            }
            _ => BAD,
        };
        reply(&mut w, tag, err, if err == 0 { &data } else { &[] })?;
    }
    Ok(())
}
pub fn serve(archive: &Path) -> Result<()> {
    let v = Volume::open(reader::Reader::open(archive)?)?;
    dispatch(&v, std::io::stdin().lock(), std::io::stdout().lock())?;
    eprintln!("{}", v.stats());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn req(op: u32, id: u32, off: u64, count: u32, body: &[u8]) -> Vec<u8> {
        let mut b = b"GVR1".to_vec();
        for n in [42, op, id] {
            b.extend(n.to_le_bytes())
        }
        b.extend(off.to_le_bytes());
        b.extend(count.to_le_bytes());
        b.extend(body);
        b
    }
    #[test]
    fn request_boundaries() -> Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("root");
        fs::create_dir(&root)?;
        let content = vec![43; 524300];
        fs::write(root.join("a.pak"), &content)?;
        let a = t.path().join("a.gva");
        pack(&root, &a)?;
        let v = Volume::open(reader::Reader::open(&a)?)?;
        for (input, status, len) in [
            (req(1, 0, 0, 5, b"A.PAK"), 0, 25),
            (req(1, 0, 0, 4, b"..\\x"), MISSING, 0),
            (req(2, 0, 0, 1, &[]), 0, 25),
            (req(2, 0, 1, 1, &[]), 0, 0),
            (req(3, 0, 0, 1, &[]), TYPE, 0),
            (req(3, 1, 262140, 128, &[]), 0, 128),
            (req(3, 1, 524299, 800, &[]), 0, 1),
            (req(3, 1, u64::MAX, 900, &[]), 0, 0),
            (req(3, 1, 0, u32::MAX, &[]), BAD, 0),
            (req(4, 1, 0, 0, &[]), 0, 25),
            (req(4, 20, 0, 0, &[]), MISSING, 0),
            (req(5, 1, 0, 0, &[]), BAD, 0),
        ] {
            let mut out = vec![];
            dispatch(&v, &input[..], &mut out)?;
            assert_eq!(&out[..4], b"GVR1");
            assert_eq!(u32at(&out, 4), 42);
            assert_eq!((u32at(&out, 8), u32at(&out, 12)), (status, len));
            if u32at(&input, 8) == 3 && len > 0 {
                assert!(out[16..].iter().all(|b| *b == 43))
            }
        }
        for input in [
            req(1, 0, 0, 90000, &[]),
            req(1, 0, 0, 4, b"ab"),
            b"GVR".to_vec(),
        ] {
            assert!(dispatch(&v, &input[..], Vec::new()).is_err())
        }
        Ok(())
    }
}
