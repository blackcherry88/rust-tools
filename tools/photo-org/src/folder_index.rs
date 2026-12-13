//! The per-folder signature file: the SHA-256 digest of every file in one folder.
//!
//! The file is named [`INDEX_FILE_NAME`] and uses the `sha256sum` text format,
//! so it can be verified independently with `shasum -a 256 -c .sha256`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::digest::Digest;
use crate::media::is_hidden;

/// Name of the signature file kept in each folder.
pub const INDEX_FILE_NAME: &str = ".sha256";

/// The content digests of the files in one folder, keyed by file name.
#[derive(Debug)]
pub struct FolderIndex {
    dir: PathBuf,
    entries: BTreeMap<String, Digest>,
    /// Whether `entries` differs from what is on disk.
    dirty: bool,
}

/// What bringing an index up to date with its folder involved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReconcileStats {
    /// Files that were not yet in the index and had to be hashed.
    pub hashed: usize,
    /// Index entries whose file no longer exists.
    pub dropped: usize,
}

impl ReconcileStats {
    #[must_use]
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }
}

impl FolderIndex {
    /// Opens the index of `dir` and brings it up to date with the folder.
    ///
    /// Files missing from the signature file are hashed and entries for deleted
    /// files are dropped. A folder without a signature file — or one that does
    /// not exist yet — starts from an empty index.
    pub fn open(dir: &Path) -> Result<(Self, ReconcileStats)> {
        let mut index = Self::load(dir)?;
        let stats = index.reconcile()?;
        Ok((index, stats))
    }

    /// Builds the index of `dir` from scratch, rehashing every file and
    /// ignoring any existing signature file.
    pub fn rebuild(dir: &Path) -> Result<(Self, ReconcileStats)> {
        let mut index = Self::empty(dir);
        let stats = index.reconcile()?;
        index.dirty = index.signature_path().exists() || !index.entries.is_empty();
        Ok((index, stats))
    }

    fn empty(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            entries: BTreeMap::new(),
            dirty: false,
        }
    }

    fn load(dir: &Path) -> Result<Self> {
        let path = dir.join(INDEX_FILE_NAME);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::empty(dir)),
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        };
        let entries = parse(&text).with_context(|| format!("parsing {}", path.display()))?;
        Ok(Self {
            dir: dir.to_path_buf(),
            entries,
            dirty: false,
        })
    }

    /// Hashes files missing from the index and drops entries for files that are gone.
    fn reconcile(&mut self) -> Result<ReconcileStats> {
        let present = indexable_file_names(&self.dir)?;

        let before = self.entries.len();
        self.entries.retain(|name, _| present.contains(name));
        let dropped = before - self.entries.len();

        let mut hashed = 0;
        for name in present {
            if !self.entries.contains_key(&name) {
                let digest = Digest::of_file(&self.dir.join(&name))?;
                self.entries.insert(name, digest);
                hashed += 1;
            }
        }

        let stats = ReconcileStats { hashed, dropped };
        self.dirty |= !stats.is_empty();
        Ok(stats)
    }

    /// The folder this index describes.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Number of files in the index.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the index lists no files.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The name of a file in this folder whose contents have `digest`, if any.
    #[must_use]
    pub fn find(&self, digest: &Digest) -> Option<&str> {
        self.entries
            .iter()
            .find_map(|(name, known)| (known == digest).then_some(name.as_str()))
    }

    /// Whether `name` is unused, both in the index and on disk.
    #[must_use]
    pub fn is_name_free(&self, name: &str) -> bool {
        !self.entries.contains_key(name) && !self.dir.join(name).exists()
    }

    /// Records that the folder now holds `name` with contents `digest`.
    pub fn insert(&mut self, name: String, digest: Digest) {
        self.entries.insert(name, digest);
        self.dirty = true;
    }

    /// Writes the signature file if the index changed since it was loaded.
    ///
    /// The file is replaced atomically, so an interrupted save never leaves a
    /// truncated signature file behind.
    pub fn save(&mut self) -> Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let path = self.signature_path();
        let staging = self.dir.join(format!("{INDEX_FILE_NAME}.tmp"));
        fs::write(&staging, format(&self.entries))
            .with_context(|| format!("writing {}", staging.display()))?;
        fs::rename(&staging, &path).with_context(|| format!("replacing {}", path.display()))?;
        self.dirty = false;
        Ok(())
    }

    fn signature_path(&self) -> PathBuf {
        self.dir.join(INDEX_FILE_NAME)
    }
}

/// Names of the regular, visible files directly inside `dir`.
///
/// A missing directory has no files. Symlinks, subdirectories, hidden files,
/// and names that are not valid UTF-8 are not indexed.
fn indexable_file_names(dir: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("listing {}", dir.display())),
    };

    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("listing {}", dir.display()))?;
        let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
        if !is_file || is_hidden(&entry.file_name()) {
            continue;
        }
        if let Ok(name) = entry.file_name().into_string() {
            names.push(name);
        }
    }
    Ok(names)
}

/// Parses `sha256sum` output: one `<hex digest>  <file name>` line per file.
///
/// The binary-mode marker (`<hex digest> *<file name>`) is accepted too.
fn parse(text: &str) -> Result<BTreeMap<String, Digest>> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(number, line)| {
            parse_line(line).with_context(|| format!("line {}: {line:?}", number + 1))
        })
        .collect()
}

fn parse_line(line: &str) -> Result<(String, Digest)> {
    let (hex, rest) = line
        .split_once(' ')
        .context("expected `<digest>  <name>`")?;
    let name = rest
        .strip_prefix([' ', '*'])
        .context("expected `<digest>  <name>`")?;
    Ok((name.to_owned(), hex.parse()?))
}

fn format(entries: &BTreeMap<String, Digest>) -> String {
    let mut text = String::new();
    for (name, digest) in entries {
        writeln!(text, "{digest}  {name}").expect("writing to a String never fails");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, contents: &str) {
        fs::write(dir.join(name), contents).unwrap();
    }

    #[test]
    fn formats_and_parses_sha256sum_lines() {
        let entries = BTreeMap::from([
            ("a b.jpg".to_owned(), Digest::of_bytes(b"a")),
            ("c.mov".to_owned(), Digest::of_bytes(b"c")),
        ]);
        assert_eq!(parse(&format(&entries)).unwrap(), entries);
    }

    #[test]
    fn parses_binary_mode_marker() {
        let line = format!("{} *photo.jpg", Digest::of_bytes(b"x"));
        let entries = parse(&line).unwrap();
        assert_eq!(entries["photo.jpg"], Digest::of_bytes(b"x"));
    }

    #[test]
    fn reports_malformed_lines() {
        let error = parse("not-a-digest").unwrap_err();
        assert!(format!("{error:#}").contains("line 1"));
    }

    #[test]
    fn missing_folder_has_empty_index() {
        let root = tempfile::tempdir().unwrap();
        let (index, stats) = FolderIndex::open(&root.path().join("2024-01-01")).unwrap();
        assert_eq!(index.len(), 0);
        assert!(stats.is_empty());
    }

    #[test]
    fn creates_signature_file_for_unindexed_folder() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.jpg", "a");
        write(dir.path(), ".DS_Store", "ignored");

        let (mut index, stats) = FolderIndex::open(dir.path()).unwrap();
        index.save().unwrap();

        assert_eq!(
            stats,
            ReconcileStats {
                hashed: 1,
                dropped: 0
            }
        );
        let saved = fs::read_to_string(dir.path().join(INDEX_FILE_NAME)).unwrap();
        assert_eq!(saved, format!("{}  a.jpg\n", Digest::of_bytes(b"a")));
    }

    #[test]
    fn reconciles_added_and_deleted_files() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "old.jpg", "old");
        FolderIndex::open(dir.path()).unwrap().0.save().unwrap();

        fs::remove_file(dir.path().join("old.jpg")).unwrap();
        write(dir.path(), "new.jpg", "new");
        let (index, stats) = FolderIndex::open(dir.path()).unwrap();

        assert_eq!(
            stats,
            ReconcileStats {
                hashed: 1,
                dropped: 1
            }
        );
        assert_eq!(index.find(&Digest::of_bytes(b"new")), Some("new.jpg"));
        assert_eq!(index.find(&Digest::of_bytes(b"old")), None);
    }

    #[test]
    fn trusts_existing_entries_until_rebuilt() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.jpg", "before");
        FolderIndex::open(dir.path()).unwrap().0.save().unwrap();
        write(dir.path(), "a.jpg", "after");

        let (reopened, _) = FolderIndex::open(dir.path()).unwrap();
        assert_eq!(reopened.find(&Digest::of_bytes(b"before")), Some("a.jpg"));

        let (rebuilt, stats) = FolderIndex::rebuild(dir.path()).unwrap();
        assert_eq!(stats.hashed, 1);
        assert_eq!(rebuilt.find(&Digest::of_bytes(b"after")), Some("a.jpg"));
    }

    #[test]
    fn name_is_taken_by_unindexed_files_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let (index, _) = FolderIndex::open(dir.path()).unwrap();
        write(dir.path(), "late.jpg", "x");
        assert!(!index.is_name_free("late.jpg"));
        assert!(index.is_name_free("other.jpg"));
    }
}
