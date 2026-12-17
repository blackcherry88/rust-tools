//! SHA-256 content digests.

use std::fmt;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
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

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl Serialize for Digest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Digest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

impl FromStr for Digest {
    type Err = anyhow::Error;

    /// Parses 64 hex digits (either case).
    fn from_str(hex: &str) -> Result<Self> {
        if hex.len() != 64 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!("expected 64 hex digits, got {hex:?}");
        }
        let mut bytes = [0u8; 32];
        for (byte, pair) in bytes.iter_mut().zip(hex.as_bytes().chunks_exact(2)) {
            let pair = std::str::from_utf8(pair).expect("input checked to be ASCII");
            *byte = u8::from_str_radix(pair, 16)
                .with_context(|| format!("invalid hex digits {pair:?}"))?;
        }
        Ok(Self(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn displays_as_lowercase_hex() {
        assert_eq!(Digest::of_bytes(b"").to_string(), EMPTY_SHA256);
    }

    #[test]
    fn round_trips_through_hex() {
        let digest = Digest::of_bytes(b"hello");
        assert_eq!(digest.to_string().parse::<Digest>().unwrap(), digest);
    }

    #[test]
    fn parses_uppercase_hex() {
        let parsed: Digest = EMPTY_SHA256.to_uppercase().parse().unwrap();
        assert_eq!(parsed, Digest::of_bytes(b""));
    }

    #[test]
    fn rejects_malformed_hex() {
        assert!("abc".parse::<Digest>().is_err());
        assert!("zz".repeat(32).parse::<Digest>().is_err());
        assert!("+1".repeat(32).parse::<Digest>().is_err());
    }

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
