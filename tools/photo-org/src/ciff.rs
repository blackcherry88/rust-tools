//! Reading the capture time from Canon CRW files.
//!
//! CRW is the RAW format of Canon cameras from about 1999 to 2004 (EOS D30 to
//! 300D, `PowerShot` Pro models). It stores metadata in CIFF rather than TIFF,
//! so EXIF readers cannot parse it.
//!
//! A CIFF file is a short header followed by a *heap*: a block of record data
//! whose last four bytes give the offset of a table describing the records.
//! Each record either holds a value or is itself a nested heap. Only the
//! capture-time record is needed here, so this reads the record tables and
//! nothing else, whatever the size of the image data.

use std::io::{self, Read, Seek, SeekFrom};

use chrono::{DateTime, NaiveDateTime};

/// The signature at [`SIGNATURE_OFFSET`] that marks a CIFF file.
const SIGNATURE: &[u8; 8] = b"HEAPCCDR";
/// Where the signature starts: after the byte order mark and the header length.
const SIGNATURE_OFFSET: u64 = 6;

/// The record ID of the capture time: seconds since 1970 by the camera's clock.
const CAPTURED_TIME_ID: u16 = 0x180e;
/// The bits of a record's type word that identify what the record is.
const ID_MASK: u16 = 0x3fff;
/// The bits of a record's type word that say where its value is stored.
const STORAGE_MASK: u16 = 0xc000;
/// Storage bits for a value kept in the record itself rather than in the heap.
const STORED_IN_RECORD: u16 = 0x4000;
/// The bits of a record's type word that give its data type.
const DATA_TYPE_MASK: u16 = 0x3800;
/// The two data types that mean a record is a nested heap.
const SUBDIRECTORY_TYPES: [u16; 2] = [0x2800, 0x3000];

/// Bytes in one record: a `u16` type word, then a `u32` length and a `u32` offset.
const RECORD_LEN: u64 = 10;
/// Bytes in the heap's trailing pointer to its record table.
const TABLE_POINTER_LEN: u64 = 4;
/// Real files nest heaps two or three deep; anything deeper is malformed.
const MAX_DEPTH: u8 = 8;

/// The camera-clock time a CRW file was captured, or `None` if it has no
/// capture-time record.
///
/// The camera stores its clock reading with no zone, like a naive EXIF time,
/// so it is returned as is.
///
/// # Errors
///
/// Fails if the data is not a well-formed CIFF file or cannot be read.
pub fn captured_time(mut file: impl Read + Seek) -> io::Result<Option<NaiveDateTime>> {
    let mut reader = CiffReader::open(&mut file)?;
    let root = reader.root_heap()?;
    let Some(seconds) = reader.find_captured_time(root, 0)? else {
        return Ok(None);
    };
    let time = DateTime::from_timestamp(i64::from(seconds), 0)
        .ok_or_else(|| malformed("capture time out of range"))?;
    Ok(Some(time.naive_utc()))
}

/// The order of bytes in a CIFF file's integers, given by its first two bytes.
#[derive(Clone, Copy)]
enum ByteOrder {
    LittleEndian,
    BigEndian,
}

/// A byte range of the file holding a heap.
#[derive(Clone, Copy)]
struct Heap {
    start: u64,
    end: u64,
}

impl Heap {
    fn new(start: u64, end: u64) -> io::Result<Self> {
        if end < start + TABLE_POINTER_LEN {
            return Err(malformed("heap too small"));
        }
        Ok(Self { start, end })
    }

    /// The nested heap `len` bytes long at `offset` from this heap's start.
    fn nested(self, offset: u32, len: u32) -> io::Result<Self> {
        let start = self.start + u64::from(offset);
        let end = start + u64::from(len);
        if end > self.end {
            return Err(malformed("nested heap extends past its parent"));
        }
        Self::new(start, end)
    }
}

/// One entry of a heap's record table.
struct Record {
    type_word: u16,
    /// The value's length in the heap, or the first four value bytes if it is stored in the record.
    len: u32,
    offset: u32,
}

impl Record {
    fn id(&self) -> u16 {
        self.type_word & ID_MASK
    }

    fn is_stored_in_record(&self) -> bool {
        self.type_word & STORAGE_MASK == STORED_IN_RECORD
    }

    fn is_subdirectory(&self) -> bool {
        !self.is_stored_in_record()
            && SUBDIRECTORY_TYPES.contains(&(self.type_word & DATA_TYPE_MASK))
    }
}

struct CiffReader<R> {
    file: R,
    order: ByteOrder,
}

impl<R: Read + Seek> CiffReader<R> {
    fn open(mut file: R) -> io::Result<Self> {
        let mut mark = [0; 2];
        file.seek(SeekFrom::Start(0))?;
        file.read_exact(&mut mark)?;
        let order = match &mark {
            b"II" => ByteOrder::LittleEndian,
            b"MM" => ByteOrder::BigEndian,
            _ => return Err(malformed("no byte order mark")),
        };
        let mut reader = Self { file, order };
        let mut signature = [0; SIGNATURE.len()];
        reader.file.seek(SeekFrom::Start(SIGNATURE_OFFSET))?;
        reader.file.read_exact(&mut signature)?;
        if &signature != SIGNATURE {
            return Err(malformed("missing HEAPCCDR signature"));
        }
        Ok(reader)
    }

    /// The heap that follows the header and runs to the end of the file.
    fn root_heap(&mut self) -> io::Result<Heap> {
        let header_len = u64::from(self.u32_at(2)?);
        let file_len = self.file.seek(SeekFrom::End(0))?;
        Heap::new(header_len, file_len)
    }

    /// Searches `heap` and the heaps nested in it for the capture-time value.
    fn find_captured_time(&mut self, heap: Heap, depth: u8) -> io::Result<Option<u32>> {
        if depth > MAX_DEPTH {
            return Err(malformed("heaps nested too deeply"));
        }
        for record in self.records(heap)? {
            if record.id() == CAPTURED_TIME_ID {
                return self.first_u32(heap, &record).map(Some);
            }
            if record.is_subdirectory() {
                let nested = heap.nested(record.offset, record.len)?;
                if let Some(seconds) = self.find_captured_time(nested, depth + 1)? {
                    return Ok(Some(seconds));
                }
            }
        }
        Ok(None)
    }

    /// Reads the record table that the last bytes of `heap` point to.
    fn records(&mut self, heap: Heap) -> io::Result<Vec<Record>> {
        let table_end = heap.end - TABLE_POINTER_LEN;
        let table = heap.start + u64::from(self.u32_at(table_end)?);
        let count = self.u16_at(table)?;
        let first = table + 2;
        if first + u64::from(count) * RECORD_LEN > table_end {
            return Err(malformed("record table extends past its heap"));
        }
        (0..u64::from(count))
            .map(|index| {
                let at = first + index * RECORD_LEN;
                Ok(Record {
                    type_word: self.u16_at(at)?,
                    len: self.u32_at(at + 2)?,
                    offset: self.u32_at(at + 6)?,
                })
            })
            .collect()
    }

    /// The first four bytes of `record`'s value, as an integer.
    fn first_u32(&mut self, heap: Heap, record: &Record) -> io::Result<u32> {
        if record.is_stored_in_record() {
            return Ok(record.len);
        }
        let start = heap.start + u64::from(record.offset);
        if record.len < 4 || start + u64::from(record.len) > heap.end {
            return Err(malformed("capture time record out of bounds"));
        }
        self.u32_at(start)
    }

    fn u16_at(&mut self, position: u64) -> io::Result<u16> {
        let bytes = self.bytes_at(position)?;
        Ok(match self.order {
            ByteOrder::LittleEndian => u16::from_le_bytes(bytes),
            ByteOrder::BigEndian => u16::from_be_bytes(bytes),
        })
    }

    fn u32_at(&mut self, position: u64) -> io::Result<u32> {
        let bytes = self.bytes_at(position)?;
        Ok(match self.order {
            ByteOrder::LittleEndian => u32::from_le_bytes(bytes),
            ByteOrder::BigEndian => u32::from_be_bytes(bytes),
        })
    }

    fn bytes_at<const N: usize>(&mut self, position: u64) -> io::Result<[u8; N]> {
        let mut bytes = [0; N];
        self.file.seek(SeekFrom::Start(position))?;
        self.file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}

fn malformed(reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("not a CIFF file: {reason}"),
    )
}

/// Builders for synthetic CRW files, shared with other modules' tests.
#[cfg(test)]
pub(crate) mod test_files {
    /// ID of the `ImageProps` heap, which holds the capture time in real files.
    pub const IMAGE_PROPS: u16 = 0x300a;

    /// Where a record's value lives.
    pub enum Value {
        InHeap(Vec<u8>),
        InRecord([u8; 8]),
    }

    /// A little-endian heap holding `records`, followed by its table and table pointer.
    pub fn heap(records: Vec<(u16, Value)>) -> Vec<u8> {
        let mut data = Vec::new();
        let mut table = u16::try_from(records.len()).unwrap().to_le_bytes().to_vec();
        for (type_word, value) in records {
            table.extend(type_word.to_le_bytes());
            match value {
                Value::InHeap(bytes) => {
                    table.extend(u32::try_from(bytes.len()).unwrap().to_le_bytes());
                    table.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
                    data.extend(bytes);
                }
                Value::InRecord(bytes) => table.extend(bytes),
            }
        }
        let table_offset = u32::try_from(data.len()).unwrap();
        data.extend(table);
        data.extend(table_offset.to_le_bytes());
        data
    }

    /// A CIFF file whose root heap is `root`.
    pub fn file(root: &[u8]) -> Vec<u8> {
        const HEADER_LEN: u32 = 26;
        let mut bytes = b"II".to_vec();
        bytes.extend(HEADER_LEN.to_le_bytes());
        bytes.extend(b"HEAPCCDR");
        bytes.extend(0x0001_0002_u32.to_le_bytes()); // version
        bytes.extend([0; 8]); // reserved
        bytes.extend(root);
        bytes
    }

    /// A CRW file laid out like a camera's, captured at `seconds` since 1970 on the camera clock.
    pub fn crw_captured_at(seconds: u32) -> Vec<u8> {
        let mut time = seconds.to_le_bytes().to_vec();
        time.extend([0; 8]); // zone code and zone info, unused here
        let image_props = heap(vec![(super::CAPTURED_TIME_ID, Value::InHeap(time))]);
        file(&heap(vec![
            (0x2005, Value::InHeap(vec![0xff; 64])), // stand-in for the raw image data
            (IMAGE_PROPS, Value::InHeap(image_props)),
        ]))
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::test_files::{IMAGE_PROPS, Value, crw_captured_at, file, heap};
    use super::*;

    const MAY_10_2003_NOON: u32 = 1_052_568_000;

    fn read(bytes: Vec<u8>) -> io::Result<Option<NaiveDateTime>> {
        captured_time(Cursor::new(bytes))
    }

    fn naive(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    #[test]
    fn reads_the_capture_time_from_a_nested_heap() {
        let time = read(crw_captured_at(MAY_10_2003_NOON)).unwrap();
        assert_eq!(time, Some(naive("2003-05-10 12:00:00")));
    }

    #[test]
    fn reads_a_capture_time_stored_in_its_record() {
        let mut value = [0; 8];
        value[..4].copy_from_slice(&MAY_10_2003_NOON.to_le_bytes());
        let bytes = file(&heap(vec![(
            CAPTURED_TIME_ID | STORED_IN_RECORD,
            Value::InRecord(value),
        )]));

        assert_eq!(read(bytes).unwrap(), Some(naive("2003-05-10 12:00:00")));
    }

    #[test]
    fn has_no_time_without_a_capture_time_record() {
        let bytes = file(&heap(vec![(0x2005, Value::InHeap(vec![1, 2, 3]))]));
        assert_eq!(read(bytes).unwrap(), None);
    }

    #[test]
    fn rejects_files_that_are_not_ciff() {
        for bytes in [b"not a crw file at all, just text".to_vec(), Vec::new()] {
            assert!(read(bytes).is_err());
        }
    }

    #[test]
    fn rejects_a_table_pointer_past_the_heap() {
        let mut bytes = crw_captured_at(MAY_10_2003_NOON);
        let pointer = bytes.len() - 4;
        bytes[pointer..].copy_from_slice(&u32::MAX.to_le_bytes());

        assert!(read(bytes).is_err());
    }

    #[test]
    fn rejects_a_nested_heap_larger_than_its_parent() {
        let mut root = heap(vec![(IMAGE_PROPS, Value::InHeap(heap(Vec::new())))]);
        // The table holds a count and one record; the record's length field
        // follows the count and the record's type word.
        let table = root.len() - 4 - 12;
        root[table + 4..table + 8].copy_from_slice(&u32::MAX.to_le_bytes());

        assert!(read(file(&root)).is_err());
    }
}
