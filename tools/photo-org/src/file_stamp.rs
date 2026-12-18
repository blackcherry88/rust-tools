//! A file's size and modification time, used to detect changes while a file is
//! being hashed or copied.

use std::fs;
use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context, Result, ensure};

use crate::digest::Digest;

/// A file's size and full-resolution modification time at one moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    modified_at: SystemTime,
    size_bytes: u64,
}

impl FileStamp {
    /// Reads the file's current size and modification time.
    pub(crate) fn read(path: &Path) -> Result<Self> {
        let metadata = fs::metadata(path)
            .with_context(|| format!("reading metadata of {}", path.display()))?;
        let modified_at = metadata
            .modified()
            .with_context(|| format!("reading modification time of {}", path.display()))?;
        Ok(Self {
            modified_at,
            size_bytes: metadata.len(),
        })
    }

    /// The file's length in bytes when this stamp was read.
    pub(crate) fn size_bytes(self) -> u64 {
        self.size_bytes
    }

    /// Hashes the file, rejecting changes observed during the read.
    pub(crate) fn hash(self, path: &Path) -> Result<Digest> {
        let digest = Digest::of_file(path)?;
        self.ensure_unchanged(path)?;
        Ok(digest)
    }

    /// Fails if the file's size or modification time differ from this stamp.
    ///
    /// Comparing exact timestamps also catches replacement by an older file.
    pub(crate) fn ensure_unchanged(self, path: &Path) -> Result<()> {
        ensure!(
            Self::read(path)? == self,
            "{} changed while being processed",
            path.display()
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs::FileTimes;
    use std::time::Duration;

    use super::*;
    use crate::file_times::set_times;

    #[test]
    fn hashes_an_unchanged_file() {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), "photo").unwrap();

        let digest = FileStamp::read(file.path()).unwrap().hash(file.path());

        assert_eq!(digest.unwrap(), Digest::of_bytes(b"photo"));
    }

    #[test]
    fn detects_a_same_size_edit_that_moves_the_timestamp_backwards() {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), "new").unwrap();
        let stamp = FileStamp::read(file.path()).unwrap();

        fs::write(file.path(), "old").unwrap();
        let earlier = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        set_times(file.path(), FileTimes::new().set_modified(earlier)).unwrap();

        assert!(stamp.ensure_unchanged(file.path()).is_err());
    }
}
