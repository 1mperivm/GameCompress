#![no_std]
#![forbid(unsafe_code)]
//! Range planning for a single file in a GVA1 archive.
//!
//! Validate the logical index once. Each read then locates its first record
//! by binary search and visits only intersecting records. The caller handles
//! physical offsets, decoding, verification and the destination buffer.
//!
//! ```
//! use gamevault_core::{FileId, Layout};
//!
//! // Each tuple contains a logical start and a decoded length.
//! let parts = [(0u64, 3usize), (3, 5)];
//! let file = Layout::new(FileId(42), 8, &parts[..]).unwrap();
//! let records: [&[u8]; 2] = [b"abc", b"defgh"];
//! let mut output = [0; 4];
//! let plan = file.plan(2, output.len()).unwrap();
//! assert_eq!(plan.len_bytes(), 4);
//! for piece in plan {
//!     let block = records[piece.index];
//!     output[piece.dst..piece.dst + piece.len]
//!         .copy_from_slice(&block[piece.skip..piece.skip + piece.len]);
//! }
//! assert_eq!(&output, b"cdef");
//! ```

use core::{fmt, iter::FusedIterator, ops::Deref, slice};

/// Stable within the index that owns the file.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(transparent)]
pub struct FileId(pub u64);

/// A decoded record in logical file order. Values must remain stable for the
/// lifetime of the layout, even when the underlying storage is shared.
pub trait Extent {
    fn start(&self) -> u64;
    fn length(&self) -> usize;
}

/// Adapts the existing GVA1 list of (logical start, record descriptor) pairs.
pub trait BlockLength {
    fn length(&self) -> usize;
}

impl BlockLength for usize {
    fn length(&self) -> usize {
        *self
    }
}

impl<B: BlockLength> Extent for (u64, B) {
    fn start(&self) -> u64 {
        self.0
    }

    fn length(&self) -> usize {
        self.1.length()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    EmptyExtent(usize),
    Gap(usize),
    Overlap(usize),
    SizeMismatch { declared: u64, covered: u64 },
    Overflow,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyExtent(i) => write!(f, "Empty extent at index {i}"),
            Self::Gap(i) => write!(f, "Gap before extent {i}"),
            Self::Overlap(i) => write!(f, "Overlapping extent at index {i}"),
            Self::SizeMismatch { declared, covered } => {
                write!(f, "Extents cover {covered} bytes, file declares {declared}")
            }
            Self::Overflow => f.write_str("File range overflow"),
        }
    }
}

impl core::error::Error for Error {}

/// Owns its supplied container, which may be a borrowed slice or an existing
/// vector. No index is copied. The container must always dereference to the
/// same immutable sequence of extents.
#[derive(Debug)]
pub struct Layout<S> {
    id: FileId,
    size: u64,
    records: S,
}

impl<T: Extent, S: Deref<Target = [T]>> Layout<S> {
    pub fn new(id: FileId, size: u64, records: S) -> Result<Self, Error> {
        let mut covered = 0u64;
        for (i, record) in records.iter().enumerate() {
            let length = u64::try_from(record.length()).map_err(|_| Error::Overflow)?;
            if length == 0 {
                return Err(Error::EmptyExtent(i));
            }
            match record.start().cmp(&covered) {
                core::cmp::Ordering::Less => return Err(Error::Overlap(i)),
                core::cmp::Ordering::Greater => return Err(Error::Gap(i)),
                core::cmp::Ordering::Equal => {}
            }
            covered = covered.checked_add(length).ok_or(Error::Overflow)?;
        }
        if covered != size {
            return Err(Error::SizeMismatch {
                declared: size,
                covered,
            });
        }
        Ok(Self { id, size, records })
    }

    pub fn file_id(&self) -> FileId {
        self.id
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn extents(&self) -> &[T] {
        &self.records
    }

    /// Reads starting at or beyond EOF are empty. Otherwise the requested end
    /// must fit in u64, and the result is clipped to the logical file size.
    pub fn plan(&self, offset: u64, requested: usize) -> Result<ReadPlan<'_, T>, Error> {
        let (index, total) = if requested == 0 || offset >= self.size {
            (self.records.len(), 0)
        } else {
            let count = u64::try_from(requested).map_err(|_| Error::Overflow)?;
            let end = offset.checked_add(count).ok_or(Error::Overflow)?;
            let total = (end.min(self.size) - offset) as usize;
            // A nonempty layout starts at zero and covers every offset below EOF.
            let index = self.records.partition_point(|r| r.start() <= offset) - 1;
            (index, total)
        };
        Ok(ReadPlan {
            records: &self.records,
            file_id: self.id,
            index,
            offset,
            total,
            dst: 0,
        })
    }
}

impl<S: Deref> Deref for Layout<S> {
    type Target = S::Target;

    fn deref(&self) -> &Self::Target {
        &self.records
    }
}

impl<'a, T: 'a, S: Deref<Target = [T]>> IntoIterator for &'a Layout<S> {
    type Item = &'a T;
    type IntoIter = slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.records.iter()
    }
}

impl<S: IntoIterator> IntoIterator for Layout<S> {
    type Item = S::Item;
    type IntoIter = S::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.records.into_iter()
    }
}

/// A nonempty transfer from one verified, decoded block into a read buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Piece {
    pub file_id: FileId,
    /// Index into Layout::extents().
    pub index: usize,
    /// Absolute logical offset in the file.
    pub offset: u64,
    /// Offset in the decoded block.
    pub skip: usize,
    /// Offset in the caller's destination buffer.
    pub dst: usize,
    pub len: usize,
}

#[derive(Debug)]
pub struct ReadPlan<'a, T> {
    records: &'a [T],
    file_id: FileId,
    index: usize,
    offset: u64,
    total: usize,
    dst: usize,
}

impl<T> ReadPlan<'_, T> {
    /// Total bytes for the complete read, including pieces already visited.
    pub fn len_bytes(&self) -> usize {
        self.total
    }
}

impl<T: Extent> Iterator for ReadPlan<'_, T> {
    type Item = Piece;

    fn next(&mut self) -> Option<Piece> {
        if self.dst == self.total {
            return None;
        }
        let record = &self.records[self.index];
        // Validation guarantees that skip is strictly less than the decoded
        // length (usize), and that advancing by len cannot pass EOF.
        let skip = (self.offset - record.start()) as usize;
        let len = (record.length() - skip).min(self.total - self.dst);
        let piece = Piece {
            file_id: self.file_id,
            index: self.index,
            offset: self.offset,
            skip,
            dst: self.dst,
            len,
        };
        self.index += 1;
        self.offset += len as u64;
        self.dst += len;
        Some(piece)
    }
}

impl<T: Extent> FusedIterator for ReadPlan<'_, T> {}
