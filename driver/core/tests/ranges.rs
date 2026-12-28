use gamevault_core::{BlockLength, Error, Extent, FileId, Layout, Piece};
use std::cell::Cell;

const ID: FileId = FileId(0x1_0000_0007);

#[test]
fn borrowed_layout_crosses_partial_and_whole_records() {
    let records = [(0u64, 5usize), (5, 4), (9, 7), (16, 2)];
    let file = Layout::new(ID, 18, &records[..]).unwrap();
    assert_eq!(file.file_id(), ID);
    assert_eq!(file.size(), 18);
    assert_eq!(file.extents().as_ptr(), records.as_ptr());
    let mut plan = file.plan(3, 10).unwrap();
    assert_eq!(plan.len_bytes(), 10);
    for (index, offset, skip, dst, len) in [(0, 3, 3, 0, 2), (1, 5, 0, 2, 4), (2, 9, 0, 6, 4)] {
        assert_eq!(
            plan.next(),
            Some(Piece {
                file_id: ID,
                index,
                offset,
                skip,
                dst,
                len,
            })
        );
    }
    assert_eq!(plan.len_bytes(), 10);
    assert_eq!(plan.next(), None);
    assert_eq!(plan.next(), None);
}

#[test]
fn vector_of_descriptors_keeps_the_existing_index() {
    struct Descriptor {
        decoded: usize,
        stored: usize,
    }
    impl BlockLength for Descriptor {
        fn length(&self) -> usize {
            self.decoded
        }
    }
    let records = vec![
        (
            0u64,
            Descriptor {
                decoded: 50,
                stored: 7,
            },
        ),
        (
            50,
            Descriptor {
                decoded: 80,
                stored: 9,
            },
        ),
    ];
    let ptr = records.as_ptr();
    let layout = Layout::new(ID, 130, records).unwrap();
    assert_eq!(layout.as_ptr(), ptr);
    assert_eq!(layout[1].1.stored, 9);
    let mut stored = 0;
    for (_, part) in &layout {
        stored += part.stored;
    }
    assert_eq!(stored, 16);
    let mut plan = layout.plan(50, 500).unwrap();
    assert_eq!(plan.len_bytes(), 80);
    assert_eq!(plan.next().unwrap().index, 1);
    assert!(plan.next().is_none());
    assert_eq!(layout.into_iter().map(|(_, p)| p.stored).sum::<usize>(), 16);
}

#[test]
fn all_short_reads_match_bytewise_ranges() {
    let records = [(0u64, 1usize), (1, 3), (4, 8), (12, 1), (13, 6)];
    let file = Layout::new(ID, 19, &records[..]).unwrap();
    for off in 0..=22 {
        for requested in 0..=24 {
            let plan = file.plan(off, requested).unwrap();
            let expected = requested.min(file.size().saturating_sub(off) as usize);
            assert_eq!(plan.len_bytes(), expected);
            let mut copied = 0;
            for piece in plan {
                let (start, length) = file[piece.index];
                assert!(piece.len > 0 && piece.skip + piece.len <= length);
                assert_eq!(piece.dst, copied);
                assert_eq!(piece.offset, off + copied as u64);
                for i in 0..piece.len {
                    assert_eq!(start + (piece.skip + i) as u64, off + copied as u64);
                    copied += 1;
                }
            }
            assert_eq!(copied, expected);
        }
    }
}

#[test]
fn eof_and_empty_files_touch_no_block() {
    let empty: &[(u64, usize)] = &[];
    let file = Layout::new(ID, 0, empty).unwrap();
    assert_eq!(file.plan(0, 4096).unwrap().next(), None);
    let file = Layout::new(ID, 3, &[(0u64, 3usize)][..]).unwrap();
    for (offset, count) in [(0, 0), (3, 2), (17, 7), (u64::MAX, usize::MAX)] {
        let plan = file.plan(offset, count).unwrap();
        assert_eq!(plan.len_bytes(), 0);
        assert_eq!(plan.count(), 0);
    }
}

#[test]
fn invalid_indices_fail_before_any_read() {
    let bad = |size, parts: &[(u64, usize)]| Layout::new(ID, size, parts).unwrap_err();
    assert_eq!(bad(2, &[(1, 1)]), Error::Gap(0));
    assert_eq!(bad(5, &[(0, 2), (3, 2)]), Error::Gap(1));
    assert_eq!(bad(4, &[(0, 3), (2, 2)]), Error::Overlap(1));
    assert_eq!(bad(1, &[(0, 1), (1, 0)]), Error::EmptyExtent(1));
    for (declared, covered) in [(9, 0), (7, 5), (3, 6)] {
        let parts = [(0u64, covered as usize)];
        let slice = if covered == 0 { &[][..] } else { &parts[..] };
        assert_eq!(
            bad(declared, slice),
            Error::SizeMismatch { declared, covered }
        );
    }
}

#[test]
fn offsets_cross_four_gibibytes_without_truncating_file_id() {
    let boundary = 1u64 << 32;
    let records = [(0, 1usize << 31), (1u64 << 31, 1usize << 31), (boundary, 9)];
    let file = Layout::new(ID, boundary + 9, &records[..]).unwrap();
    let mut plan = file.plan(boundary - 2, 17).unwrap();
    assert_eq!(plan.len_bytes(), 11);
    let a = plan.next().unwrap();
    let b = plan.next().unwrap();
    assert_eq!((a.offset, a.len), (boundary - 2, 2));
    assert_eq!((b.file_id, b.offset, b.dst, b.len), (ID, boundary, 2, 9));
    assert!(plan.next().is_none());
}

#[test]
#[cfg(target_pointer_width = "64")]
fn overflowing_indices_and_requests_cannot_wrap() {
    let records = [(0u64, usize::MAX), (u64::MAX, 1)];
    assert_eq!(
        Layout::new(ID, u64::MAX, &records[..]).unwrap_err(),
        Error::Overflow
    );
    let file = Layout::new(ID, u64::MAX, &records[..1]).unwrap();
    assert_eq!(file.plan(u64::MAX - 1, 2).unwrap_err(), Error::Overflow);
    let last = file.plan(u64::MAX - 1, 1).unwrap().next().unwrap();
    assert_eq!(last.skip, usize::MAX - 1);
    assert_eq!(last.len, 1);
}

#[test]
fn lookup_does_not_rescan_the_index() {
    struct Record<'a>(u64, &'a Cell<usize>);
    impl Extent for Record<'_> {
        fn start(&self) -> u64 {
            self.1.set(self.1.get() + 1);
            self.0
        }
        fn length(&self) -> usize {
            1
        }
    }
    let calls = Cell::new(0);
    let records: Vec<_> = (0..4096).map(|i| Record(i, &calls)).collect();
    let file = Layout::new(ID, 4096, records).unwrap();
    calls.set(0);
    assert_eq!(file.plan(3071, 2).unwrap().count(), 2);
    assert!(calls.get() < 32);
}
