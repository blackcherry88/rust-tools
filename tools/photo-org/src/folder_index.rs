//! Per-folder JSON index of content hashes and file timestamps.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use tempfile::NamedTempFile;

use crate::digest::Digest;
use crate::media::is_hidden;
use crate::signature::{FileStamp, Signature};

/// Name of the signature file kept in each folder.
pub const INDEX_FILE_NAME: &str = ".sha256.json";

/// The content digests of the files in one folder, keyed by file name.
#[derive(Debug)]
pub struct FolderIndex {
    dir: PathBuf,
    entries: BTreeMap<String, Signature>,
    /// Built on the first duplicate check so `index` only needs the filename map.
    lookup: OnceLock<ContentLookup>,
    /// Whether `entries` differs from what is on disk.
    dirty: bool,
}

#[derive(Debug, Default)]
struct ContentLookup {
    sizes: HashSet<u64>,
    names: HashMap<(u64, Digest), String>,
}

impl ContentLookup {
    fn record(&mut self, name: &str, signature: &Signature) {
        let size = signature.size_bytes();
        self.sizes.insert(size);
        // Keep the first filename when the destination already contains duplicates.
        self.names
            .entry((size, signature.sha256))
            .or_insert_with(|| name.to_owned());
    }
}

/// What bringing an index up to date with its folder involved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReconcileStats {
    /// Files hashed because they were new, changed, or explicitly rebuilt.
    pub hashed: usize,
    /// Index entries whose file no longer exists.
    pub dropped: usize,
}

impl ReconcileStats {
    /// Whether reconciliation reused every entry without changes.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self == Self::default()
    }
}

impl FolderIndex {
    /// Opens the index of `dir` and brings it up to date with the folder.
    ///
    /// Hashes new and changed files and drops entries for deleted files.
    /// A folder without a JSON index starts from scratch, even if it still
    /// contains a legacy `.sha256` file.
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
            lookup: OnceLock::new(),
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
        let entries =
            serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        Ok(Self {
            entries,
            ..Self::empty(dir)
        })
    }

    /// Refreshes stale entries and drops entries for files that are gone.
    fn reconcile(&mut self) -> Result<ReconcileStats> {
        let present = indexable_file_names(&self.dir)?;

        self.lookup.take();
        let before = self.entries.len();
        self.entries.retain(|name, _| present.contains(name));
        let dropped = before - self.entries.len();

        let mut hashed = 0;
        for name in present {
            let path = self.dir.join(&name);
            let file = FileStamp::read(&path)?;
            if self
                .entries
                .get(&name)
                .is_some_and(|known| known.matches(file))
            {
                continue;
            }
            self.entries.insert(name, file.hash(&path)?);
            hashed += 1;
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

    fn content_lookup(&self) -> &ContentLookup {
        self.lookup.get_or_init(|| {
            let mut lookup = ContentLookup::default();
            for (name, signature) in &self.entries {
                lookup.record(name, signature);
            }
            lookup
        })
    }

    /// Whether any file in this folder has `size_bytes` bytes.
    #[must_use]
    pub fn has_size(&self, size_bytes: u64) -> bool {
        self.content_lookup().sizes.contains(&size_bytes)
    }

    /// The name of a file in this folder whose contents have `digest`, if any.
    #[must_use]
    pub fn find(&self, digest: &Digest) -> Option<&str> {
        self.entries
            .iter()
            .find_map(|(name, known)| (known.sha256 == *digest).then_some(name.as_str()))
    }

    /// The name of a file in this folder with both `size_bytes` and `digest`, if any.
    #[must_use]
    pub fn find_with_size(&self, size_bytes: u64, digest: &Digest) -> Option<&str> {
        self.content_lookup()
            .names
            .get(&(size_bytes, *digest))
            .map(String::as_str)
    }

    /// Whether `name` is unused, both in the index and on disk.
    #[must_use]
    pub fn is_name_free(&self, name: &str) -> bool {
        !self.entries.contains_key(name) && !self.dir.join(name).exists()
    }

    /// Records a copied file or reserves its name and digest during a dry run.
    pub(crate) fn insert(&mut self, name: String, signature: Signature) {
        if let Some(lookup) = self.lookup.get_mut() {
            lookup.record(&name, &signature);
        }
        if self.entries.insert(name, signature).is_some() {
            // Replacing a signature may remove the last file of its old size.
            self.lookup.take();
        }
        self.dirty = true;
    }

    /// Whether saving would create or replace the signature file.
    pub(crate) fn needs_save(&self) -> bool {
        self.dirty
    }

    /// Writes the signature file if the index changed since it was loaded.
    ///
    /// The file is replaced atomically, so an interrupted save never leaves a
    /// truncated signature file behind.
    pub fn save(&mut self) -> Result<()> {
        if !self.needs_save() {
            return Ok(());
        }
        let path = self.signature_path();
        let mut json = serde_json::to_vec_pretty(&self.entries)
            .with_context(|| format!("encoding {}", path.display()))?;
        json.push(b'\n');
        let mut staging = NamedTempFile::new_in(&self.dir)
            .with_context(|| format!("staging {}", path.display()))?;
        staging
            .write_all(&json)
            .with_context(|| format!("writing {}", path.display()))?;
        staging
            .persist(&path)
            .with_context(|| format!("replacing {}", path.display()))?;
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
fn indexable_file_names(dir: &Path) -> Result<BTreeSet<String>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error).with_context(|| format!("listing {}", dir.display())),
    };

    let mut names = BTreeSet::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("listing {}", dir.display()))?;
        let kind = entry
            .file_type()
            .with_context(|| format!("reading type of {}", entry.path().display()))?;
        if !kind.is_file() || is_hidden(&entry.file_name()) {
            continue;
        }
        if let Ok(name) = entry.file_name().into_string() {
            names.insert(name);
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests {
    use std::fs::FileTimes;
    use std::time::{Duration, SystemTime};

    use chrono::{DateTime, Utc};

    use super::*;
    use crate::file_times::set_times;

    const EARLIER: u64 = 1_600_000_000;
    const LATER: u64 = 1_700_000_000;

    fn write_dated(dir: &Path, contents: &str, seconds: u64) {
        write(dir, "a.jpg", contents);
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        set_times(&dir.join("a.jpg"), FileTimes::new().set_modified(modified)).unwrap();
    }

    fn write(dir: &Path, name: &str, contents: &str) {
        fs::write(dir.join(name), contents).unwrap();
    }

    #[test]
    fn missing_folder_has_empty_index() {
        let root = tempfile::tempdir().unwrap();
        let (index, stats) = FolderIndex::open(&root.path().join("2024/01")).unwrap();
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
        let json: serde_json::Value = serde_json::from_str(&saved).unwrap();
        let entry = &json["a.jpg"];
        assert_eq!(entry["sha256"], Digest::of_bytes(b"a").to_string());
        assert_eq!(entry["size_bytes"], 1);
        let modified: DateTime<Utc> = fs::metadata(dir.path().join("a.jpg"))
            .unwrap()
            .modified()
            .unwrap()
            .into();
        assert_eq!(entry["modified_at"], serde_json::json!(modified));
        assert!(serde_json::from_value::<DateTime<Utc>>(entry["checked_at"].clone()).is_ok());
    }

    #[test]
    fn leaves_legacy_signatures_untouched_and_hashes_current_contents() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.jpg", "new");
        let legacy = format!("{}  a.jpg\n", Digest::of_bytes(b"old"));
        write(dir.path(), ".sha256", &legacy);

        let (mut index, stats) = FolderIndex::open(dir.path()).unwrap();
        assert_eq!(stats.hashed, 1);
        assert_eq!(index.find(&Digest::of_bytes(b"new")), Some("a.jpg"));
        index.save().unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join(".sha256")).unwrap(),
            legacy
        );
        assert!(FolderIndex::open(dir.path()).unwrap().1.is_empty());
    }

    #[test]
    fn preserves_unchanged_signatures_across_runs() {
        let dir = tempfile::tempdir().unwrap();
        let name = "trip 01.jpg";
        write(dir.path(), name, "photo");
        FolderIndex::open(dir.path()).unwrap().0.save().unwrap();
        let path = dir.path().join(INDEX_FILE_NAME);
        let original = fs::read(&path).unwrap();

        let (mut index, stats) = FolderIndex::open(dir.path()).unwrap();
        assert!(stats.is_empty());
        assert!(!index.needs_save());
        assert_eq!(index.find(&Digest::of_bytes(b"photo")), Some(name));
        index.save().unwrap();
        assert_eq!(fs::read(path).unwrap(), original);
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
    fn rehashes_same_size_edits_even_when_the_timestamp_moves_backwards() {
        let dir = tempfile::tempdir().unwrap();
        write_dated(dir.path(), "old", EARLIER);
        write(dir.path(), "unchanged.jpg", "untouched");
        FolderIndex::open(dir.path()).unwrap().0.save().unwrap();

        for (contents, time) in [("new", LATER), ("old", EARLIER)] {
            write_dated(dir.path(), contents, time);
            let (mut index, stats) = FolderIndex::open(dir.path()).unwrap();
            assert_eq!(stats.hashed, 1);
            assert_eq!(
                index.find(&Digest::of_bytes(contents.as_bytes())),
                Some("a.jpg")
            );
            index.save().unwrap();
            assert!(FolderIndex::open(dir.path()).unwrap().1.is_empty());
        }
    }

    #[test]
    fn rehashes_size_changes_with_preserved_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        write_dated(dir.path(), "before", EARLIER);
        FolderIndex::open(dir.path()).unwrap().0.save().unwrap();
        write_dated(dir.path(), "after", EARLIER);

        let (index, stats) = FolderIndex::open(dir.path()).unwrap();
        assert_eq!(stats.hashed, 1);
        assert_eq!(index.find(&Digest::of_bytes(b"after")), Some("a.jpg"));
    }

    #[test]
    fn rebuild_detects_edits_that_preserve_size_and_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        write_dated(dir.path(), "old", EARLIER);
        FolderIndex::open(dir.path()).unwrap().0.save().unwrap();
        write_dated(dir.path(), "new", EARLIER);

        assert!(FolderIndex::open(dir.path()).unwrap().1.is_empty());
        let (rebuilt, stats) = FolderIndex::rebuild(dir.path()).unwrap();
        assert_eq!(stats.hashed, 1);
        assert_eq!(rebuilt.find(&Digest::of_bytes(b"new")), Some("a.jpg"));
    }

    #[test]
    fn reports_invalid_json_and_allows_an_explicit_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.jpg", "photo");
        write(dir.path(), INDEX_FILE_NAME, "invalid");
        let error = FolderIndex::open(dir.path()).unwrap_err();
        assert!(format!("{error:#}").contains(INDEX_FILE_NAME));
        assert_eq!(
            fs::read_to_string(dir.path().join(INDEX_FILE_NAME)).unwrap(),
            "invalid"
        );

        FolderIndex::rebuild(dir.path()).unwrap().0.save().unwrap();
        assert!(FolderIndex::open(dir.path()).unwrap().1.is_empty());
    }

    #[test]
    fn name_is_taken_by_unindexed_files_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let (index, _) = FolderIndex::open(dir.path()).unwrap();
        write(dir.path(), "late.jpg", "x");
        assert!(!index.is_name_free("late.jpg"));
        assert!(index.is_name_free("other.jpg"));
    }

    #[test]
    fn checks_size_before_matching_digest() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.jpg", "photo");
        write(dir.path(), "b.jpg", "film");
        let (index, _) = FolderIndex::open(dir.path()).unwrap();
        let digest = Digest::of_bytes(b"photo");

        assert!(index.has_size(5));
        assert!(index.has_size(4));
        assert!(!index.has_size(3));
        assert_eq!(index.find_with_size(5, &digest), Some("a.jpg"));
        assert_eq!(index.find_with_size(4, &digest), None);
        assert_eq!(index.find_with_size(5, &Digest::of_bytes(b"other")), None);
    }

    #[test]
    fn updates_duplicate_lookups_when_a_signature_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.jpg");
        write(dir.path(), "a.jpg", "photo");
        let (mut index, _) = FolderIndex::open(dir.path()).unwrap();
        assert!(index.has_size(5));

        write(dir.path(), "a.jpg", "film");
        let signature = FileStamp::read(&path).unwrap().hash(&path).unwrap();
        index.insert("a.jpg".to_owned(), signature);

        assert!(!index.has_size(5));
        assert_eq!(index.find_with_size(5, &Digest::of_bytes(b"photo")), None);
        assert_eq!(index.find_with_size(4, &signature.sha256), Some("a.jpg"));
    }
}
