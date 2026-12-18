//! SHA-256 content digests.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

use anyhow::{Context, Result};
use sha2::{Digest as _, Sha256};

/// The SHA-256 digest of a file's contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Digest([u8; 32]);

impl Digest {
    /// Hashes the file at `path`, streaming its contents.
    pub fn of_file(path: &Path) -> Result<Self> {
        let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let (digest, _) = Self::copy_and_hash(&mut file, &mut io::sink())
            .with_context(|| format!("reading {}", path.display()))?;
        Ok(digest)
    }

    /// Copies every byte from `reader` into `writer`, returning the SHA-256 of
    /// the copied bytes and how many bytes were copied.
    pub fn copy_and_hash(
        reader: &mut impl io::Read,
        writer: &mut impl io::Write,
    ) -> io::Result<(Self, u64)> {
        let mut target = HashingWriter {
            writer,
            hasher: Sha256::new(),
        };
        let copied = io::copy(reader, &mut target)?;
        Ok((Self(target.hasher.finalize().into()), copied))
    }

    /// Hashes an in-memory byte slice.
    #[cfg(test)]
    #[must_use]
    pub fn of_bytes(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }
}

/// Forwards writes to an inner writer while hashing every byte actually written.
struct HashingWriter<W> {
    writer: W,
    hasher: Sha256,
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.writer.write(bytes)?;
        self.hasher.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_file_contents() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"hello").unwrap();
        assert_eq!(
            Digest::of_file(file.path()).unwrap(),
            Digest::of_bytes(b"hello")
        );
    }

    #[test]
    fn copies_and_hashes_across_partial_writes() {
        struct ShortWriter {
            buf: Vec<u8>,
            max_chunk: usize,
        }

        impl Write for ShortWriter {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                let take = bytes.len().min(self.max_chunk);
                self.buf.extend_from_slice(&bytes[..take]);
                Ok(take)
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let payload = b"hello streaming world";
        let mut reader = &payload[..];
        let mut writer = ShortWriter {
            buf: Vec::new(),
            max_chunk: 2,
        };

        let (digest, copied) = Digest::copy_and_hash(&mut reader, &mut writer).unwrap();

        assert_eq!(copied, payload.len() as u64);
        assert_eq!(writer.buf, payload);
        assert_eq!(digest, Digest::of_bytes(payload));
    }
}
