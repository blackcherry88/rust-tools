//! A content hash and the file metadata observed when it was computed.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::digest::Digest;

/// Metadata used to decide whether a cached hash can be reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileStamp {
    modified_at: DateTime<Utc>,
    size_bytes: u64,
}

/// A file's SHA-256 and the UTC time at which its contents were last hashed.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct Signature {
    /// The hash of the file's contents.
    pub(crate) sha256: Digest,
    checked_at: DateTime<Utc>,
    #[serde(flatten)]
    file: FileStamp,
}

impl FileStamp {
    /// Reads the file's size and full-resolution modification time.
    pub(crate) fn read(path: &Path) -> Result<Self> {
        let metadata = fs::metadata(path)
            .with_context(|| format!("reading metadata of {}", path.display()))?;
        let modified = metadata
            .modified()
            .with_context(|| format!("reading modification time of {}", path.display()))?;
        Ok(Self {
            modified_at: modified.into(),
            size_bytes: metadata.len(),
        })
    }

    /// The file's length in bytes when this stamp was read.
    pub(crate) fn size_bytes(self) -> u64 {
        self.size_bytes
    }

    /// Pairs this stamp with a digest just computed from the file's contents.
    pub(crate) fn with_digest(self, sha256: Digest) -> Signature {
        Signature {
            sha256,
            checked_at: Utc::now(),
            file: self,
        }
    }

    /// Hashes the file, rejecting changes observed during the read.
    pub(crate) fn hash(self, path: &Path) -> Result<Signature> {
        let signature = self.with_digest(Digest::of_file(path)?);
        signature.ensure_unchanged(path)?;
        Ok(signature)
    }
}

impl Signature {
    /// The file's length in bytes when it was hashed.
    pub(crate) fn size_bytes(&self) -> u64 {
        self.file.size_bytes
    }

    /// Comparing exact timestamps also catches replacements with older files.
    pub(crate) fn matches(&self, file: FileStamp) -> bool {
        self.file == file
    }

    /// Fails if the file has changed since hashing began.
    pub(crate) fn ensure_unchanged(&self, path: &Path) -> Result<()> {
        ensure!(
            self.matches(FileStamp::read(path)?),
            "{} changed while being processed",
            path.display()
        );
        Ok(())
    }

    /// Keeps the hash but accounts for timestamp rounding on the destination filesystem.
    pub(crate) fn for_copy(self, path: &Path) -> Result<Self> {
        let file = FileStamp::read(path)?;
        ensure!(
            file.size_bytes == self.file.size_bytes,
            "unexpected copy size for {}",
            path.display()
        );
        Ok(Self { file, ..self })
    }
}
