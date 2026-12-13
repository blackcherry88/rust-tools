//! Carrying a file's timestamps over to its copy.
//!
//! File timestamps are copied as-is, as exact instants. They are deliberately
//! independent of the capture date that picks the destination folder (see
//! `capture_date`): metadata dates and the configured time zone never change
//! a copy's timestamps.

use std::fs::{self, File, FileTimes, Metadata};
use std::io;
use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context, Result};

/// Gives `to` the same modified time as `from` and, where the platform allows
/// setting it (macOS, Windows), the same creation time.
///
/// The accessed time is left alone: reading the source to hash it has already
/// changed it, so there is no original value left to keep.
pub fn copy_times(from: &Path, to: &Path) -> Result<()> {
    let metadata = fs::metadata(from).with_context(|| format!("reading {}", from.display()))?;
    let times = original_times(&metadata)
        .with_context(|| format!("reading times of {}", from.display()))?;
    set_times(to, times)
}

/// Sets the given timestamps on `path`, even if the file is read-only.
pub fn set_times(path: &Path, times: FileTimes) -> Result<()> {
    open_for_set_times(path)
        .and_then(|file| file.set_times(times))
        .with_context(|| format!("setting times of {}", path.display()))
}

fn original_times(metadata: &Metadata) -> io::Result<FileTimes> {
    let times = FileTimes::new().set_modified(metadata.modified()?);
    Ok(match metadata.created() {
        Ok(created) => with_created(times, created),
        // Not every file system records a creation time.
        Err(_) => times,
    })
}

#[cfg(target_os = "macos")]
fn with_created(times: FileTimes, created: SystemTime) -> FileTimes {
    use std::os::macos::fs::FileTimesExt;
    times.set_created(created)
}

#[cfg(windows)]
fn with_created(times: FileTimes, created: SystemTime) -> FileTimes {
    use std::os::windows::fs::FileTimesExt;
    times.set_created(created)
}

/// Other platforms (e.g. Linux) offer no way to set a file's creation time.
#[cfg(not(any(target_os = "macos", windows)))]
fn with_created(times: FileTimes, _created: SystemTime) -> FileTimes {
    times
}

/// Windows needs an explicit attribute-write right; asking for full write
/// access would fail on read-only files.
#[cfg(windows)]
fn open_for_set_times(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
    File::options()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .open(path)
}

/// Unix only requires owning the file to change its times, not write access,
/// so a read-only handle works even on read-only files.
#[cfg(not(windows))]
fn open_for_set_times(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// A whole-second time well in the past, so no file system rounds it.
    fn past(seconds_after_2020: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_836_800 + seconds_after_2020)
    }

    fn two_files() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("from.jpg"), dir.path().join("to.jpg"));
        fs::write(&from, "a").unwrap();
        fs::write(&to, "a").unwrap();
        (dir, from, to)
    }

    #[test]
    fn copies_modified_time() {
        let (_dir, from, to) = two_files();
        set_times(&from, FileTimes::new().set_modified(past(3600))).unwrap();

        copy_times(&from, &to).unwrap();

        assert_eq!(fs::metadata(&to).unwrap().modified().unwrap(), past(3600));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn copies_created_time() {
        let (_dir, from, to) = two_files();
        let times = with_created(FileTimes::new().set_modified(past(3600)), past(0));
        set_times(&from, times).unwrap();

        copy_times(&from, &to).unwrap();

        assert_eq!(fs::metadata(&to).unwrap().created().unwrap(), past(0));
    }

    #[test]
    fn sets_times_on_read_only_files() {
        let (_dir, from, to) = two_files();
        set_times(&from, FileTimes::new().set_modified(past(0))).unwrap();
        let mut permissions = fs::metadata(&to).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&to, permissions).unwrap();

        copy_times(&from, &to).unwrap();

        assert_eq!(fs::metadata(&to).unwrap().modified().unwrap(), past(0));
    }
}
