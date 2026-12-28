//! Synchronous Cloud Files reads. Only owned ranges and numeric keys are
//! shared with cancellation callbacks. CF pointers stay on the calling thread.
use super::*;
use std::{
    collections::VecDeque,
    ops::Range,
    sync::{Arc, Mutex, MutexGuard},
};

const CHUNK: i64 = 1024 * 1024;
const PAGE: i64 = 4096;
type Key = (i64, i64);
type Pending = Arc<Mutex<VecDeque<Range<i64>>>>;
// A provider process has one connection. Keep registrations separate even
// if the platform reuses the same key for multiple outstanding ranges.
static ACTIVE: Mutex<Vec<(Key, Pending)>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) struct Request {
    pending: Pending,
    capacity: usize,
}

impl Drop for Request {
    fn drop(&mut self) {
        lock(&ACTIVE).retain(|(_, ranges)| !Arc::ptr_eq(ranges, &self.pending));
    }
}

impl Request {
    fn register(key: Key, range: Range<i64>) -> Self {
        let capacity = (range.end - range.start).min(CHUNK) as usize;
        let pending = Arc::new(Mutex::new(VecDeque::from([range])));
        lock(&ACTIVE).push((key, Arc::clone(&pending)));
        Self { pending, capacity }
    }

    fn next(&self, limit: i64) -> Option<Range<i64>> {
        let mut range = lock(&self.pending).front()?.clone();
        range.end = range.end.min(limit);
        (!range.is_empty()).then_some(range)
    }

    fn complete_to(&self, end: i64) {
        let mut ranges = lock(&self.pending);
        while ranges.front().is_some_and(|r| r.end <= end) {
            ranges.pop_front();
        }
        if let Some(front) = ranges.front_mut() {
            front.start = front.start.max(end);
        }
    }

    fn transfer(
        &self,
        mut read: impl FnMut(i64, &mut [u8]) -> Result<()>,
        mut deliver: impl FnMut(i64, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let mut buf = vec![0; self.capacity];
        while let Some(range) = self.next(i64::MAX) {
            let len = (range.end - range.start).min(CHUNK);
            let end = range.start + len;
            // Neither disk I/O, decompression nor CfExecute holds a lock.
            if let Err(e) = read(range.start, &mut buf[..len as usize]) {
                if self.next(end).is_none() {
                    continue;
                }
                return Err(e);
            }
            // A cancellation during decoding can split this chunk in two.
            while let Some(part) = self.next(end) {
                let lo = (part.start - range.start) as usize;
                let hi = (part.end - range.start) as usize;
                if let Err(e) = deliver(part.start, &buf[lo..hi]) {
                    if self.next(part.end).as_ref() != Some(&part) {
                        continue;
                    }
                    return Err(e);
                }
                self.complete_to(part.end);
            }
        }
        Ok(())
    }

    fn reject_remaining(&self, mut reject: impl FnMut(Range<i64>)) -> bool {
        let mut failed = false;
        while let Some(range) = self.next(i64::MAX) {
            let end = range.end;
            reject(range);
            self.complete_to(end);
            failed = true;
        }
        failed
    }
}

fn cancel(key: Key, cut: Range<i64>) {
    if cut.is_empty() {
        return;
    }
    let matching: Vec<_> = lock(&ACTIVE)
        .iter()
        .filter(|(k, _)| *k == key)
        .map(|(_, ranges)| Arc::clone(ranges))
        .collect();
    for pending in matching {
        let mut ranges = lock(&pending);
        for _ in 0..ranges.len() {
            let r = ranges.pop_front().unwrap();
            if r.end <= cut.start || r.start >= cut.end {
                ranges.push_back(r);
            } else {
                if r.start < cut.start {
                    ranges.push_back(r.start..cut.start);
                }
                if r.end > cut.end {
                    ranges.push_back(cut.end..r.end);
                }
            }
        }
    }
}

pub(super) fn fetch(b: &Backend, info: &CF_CALLBACK_INFO, request: &Request) -> Result<()> {
    ensure!(
        !info.FileIdentity.is_null() && info.FileIdentityLength == 8,
        "Invalid request"
    );
    let id = unsafe { info.FileIdentity.cast::<u64>().read_unaligned() } as usize;
    let (_, size) = b.entries.get(id).context("Unknown placeholder")?;
    ensure!(*size == info.FileSize as u64, "Size mismatch");
    let node = b.ids[id];
    request.transfer(
        |off, buf| {
            let got = b.volume.read(node, off as u64, buf)?;
            ensure!(got == buf.len(), "Short read");
            Ok(())
        },
        |off, buf| {
            send(info, off, buf.len() as i64, Some(buf))?;
            b.calls.fetch_add(1, Ordering::Relaxed);
            b.bytes.fetch_add(buf.len() as u64, Ordering::Relaxed);
            Ok(())
        },
    )
}

pub(super) unsafe extern "system" fn callback(
    i: *const CF_CALLBACK_INFO,
    p: *const CF_CALLBACK_PARAMETERS,
) {
    if i.is_null() || p.is_null() {
        return;
    }
    let info = unsafe { &*i };
    let req = unsafe { (*p).Anonymous.FetchData };
    let Some(b) = BACKEND.get() else { return };
    let off = req.RequiredFileOffset;
    let len = req.RequiredLength;
    if off < 0 || off >= info.FileSize || len <= 0 || off.checked_add(len).is_none() {
        b.errors.fetch_add(1, Ordering::Relaxed);
        let _ = send(info, off, len, None);
        return;
    }
    let request = Request::register(
        (info.TransferKey, info.RequestKey),
        off..(off + len).min(info.FileSize),
    );
    let result = std::panic::catch_unwind(|| fetch(backend(), info, &request));
    if !matches!(result, Ok(Ok(()))) {
        let failed = request.reject_remaining(|r| {
            let _ = send(info, r.start, r.end - r.start, None);
        });
        if failed && b.errors.fetch_add(1, Ordering::Relaxed) < 4 {
            eprintln!("Read failure: {result:?}");
        }
    }
}

pub(super) unsafe extern "system" fn cancel_callback(
    i: *const CF_CALLBACK_INFO,
    p: *const CF_CALLBACK_PARAMETERS,
) {
    if i.is_null() || p.is_null() {
        return;
    }
    let info = unsafe { &*i };
    let r = unsafe { (*p).Anonymous.Cancel.Anonymous.FetchData };
    let Some(cut) = cancelled_pages(r.FileOffset, r.Length, info.FileSize) else {
        return;
    };
    cancel((info.TransferKey, info.RequestKey), cut);
}

fn cancelled_pages(off: i64, len: i64, size: i64) -> Option<Range<i64>> {
    if off < 0 || len <= 0 {
        return None;
    }
    // CfExecute needs whole pages except at EOF. Retain any boundary page
    // still needed by the non-cancelled part of this request.
    let start = off.checked_add(PAGE - 1)? & !(PAGE - 1);
    let end = off.saturating_add(len);
    let end = if end >= size { size } else { end & !(PAGE - 1) };
    (start < end).then_some(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_matches_both_keys_and_drop_removes_only_one_registration() {
        let key = (11, 12);
        let active = Request::register(key, 0..4 * PAGE);
        let other_file = Request::register((22, 12), 0..4 * PAGE);
        let other_read = Request::register((11, 23), 0..4 * PAGE);
        let sibling = Request::register(key, 6 * PAGE..7 * PAGE);
        cancel(key, 0..5 * PAGE);
        assert!(active.next(i64::MAX).is_none());
        assert_eq!(other_file.next(i64::MAX), Some(0..4 * PAGE));
        assert_eq!(other_read.next(i64::MAX), Some(0..4 * PAGE));
        drop(active);
        assert_eq!(sibling.next(i64::MAX), Some(6 * PAGE..7 * PAGE));
        cancel(key, 6 * PAGE..7 * PAGE);
        assert!(sibling.next(i64::MAX).is_none());
        drop(sibling);
        assert!(!lock(&ACTIVE).iter().any(|(k, _)| *k == key));
    }

    #[test]
    fn cancellation_during_decode_preserves_both_sides() -> Result<()> {
        let key = (31, 32);
        let request = Request::register(key, PAGE..7 * PAGE);
        let mut sent = vec![];
        request.transfer(
            |off, buf| {
                assert_eq!(off, PAGE);
                for (i, chunk) in buf.chunks_mut(PAGE as usize).enumerate() {
                    chunk.fill(i as u8);
                }
                cancel(key, 2 * PAGE..4 * PAGE);
                cancel(key, 3 * PAGE..5 * PAGE);
                Ok(())
            },
            |off, buf| {
                sent.push((off, buf.len() as i64, buf[0]));
                Ok(())
            },
        )?;
        assert_eq!(sent, [(PAGE, PAGE, 0), (5 * PAGE, 2 * PAGE, 4)]);
        assert!(!request.reject_remaining(|_| panic!("Already complete")));
        Ok(())
    }

    #[test]
    fn failure_rejects_only_pending_bytes_and_reuses_buffer() {
        let key = (41, 42);
        let request = Request::register(key, 0..2 * CHUNK);
        let mut ptr = None;
        let result = request.transfer(
            |_, buf| {
                if let Some(first) = ptr.replace(buf.as_ptr()) {
                    assert_eq!(first, buf.as_ptr());
                }
                Ok(())
            },
            |off, _| {
                if off == CHUNK {
                    anyhow::bail!("transfer failed");
                }
                Ok(())
            },
        );
        assert!(result.is_err());
        cancel(key, CHUNK + PAGE..CHUNK + 2 * PAGE);
        let mut rejected = vec![];
        assert!(request.reject_remaining(|range| rejected.push(range)));
        assert_eq!(rejected, [CHUNK..CHUNK + PAGE, CHUNK + 2 * PAGE..2 * CHUNK]);
    }

    #[test]
    fn cancelled_read_is_not_reported_as_corruption() -> Result<()> {
        let key = (51, 52);
        let request = Request::register(key, 0..2 * CHUNK);
        request.transfer(
            |_, _| {
                cancel(key, 0..2 * CHUNK);
                anyhow::bail!("cancelled during read")
            },
            |_, _| panic!("Cancelled bytes"),
        )?;
        assert!(!request.reject_remaining(|_| panic!("Cancelled range")));
        Ok(())
    }

    #[test]
    fn cancellation_retains_shared_pages_except_at_eof() {
        let size = 4 * PAGE + 3;
        assert_eq!(cancelled_pages(1, 2 * PAGE, size), Some(PAGE..2 * PAGE));
        assert_eq!(cancelled_pages(4 * PAGE, 3, size), Some(4 * PAGE..size));
        assert_eq!(cancelled_pages(1, PAGE, size), None);
        assert_eq!(cancelled_pages(-1, PAGE, size), None);
        assert_eq!(cancelled_pages(0, 0, size), None);
    }
}
