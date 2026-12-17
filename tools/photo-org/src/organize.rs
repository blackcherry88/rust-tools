//! The `organize` command: copy photos and videos into `yyyy/mm` folders,
//! skipping any file whose content is already in its destination folder.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use chrono_tz::Tz;
use walkdir::{DirEntry, WalkDir};

use crate::capture_date::{DEFAULT_TIME_ZONE, DateReader, DateSource};
use crate::digest::Digest;
use crate::file_times;
use crate::folder_index::{FolderIndex, ReconcileStats};
use crate::media::{is_hidden, is_media};
use crate::signature::{FileStamp, Signature};

/// Number of successful copies between signature saves by default.
pub const DEFAULT_SAVE_EVERY: NonZeroUsize = NonZeroUsize::new(100).expect("100 is nonzero");

/// How to run [`organize`].
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Report what would happen without creating or copying anything.
    pub dry_run: bool,
    /// The time zone that decides which `yyyy/mm` folder a file belongs in.
    pub time_zone: Tz,
    /// Save all changed indexes after this many successful copies across folders.
    pub save_every: NonZeroUsize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            dry_run: false,
            time_zone: DEFAULT_TIME_ZONE,
            save_every: DEFAULT_SAVE_EVERY,
        }
    }
}

/// Something that happened while organizing, reported as it happens.
#[derive(Debug)]
pub enum Event {
    /// An existing destination folder's index was reconciled in memory.
    Indexed { dir: PathBuf, stats: ReconcileStats },
    /// A file was copied (or, in a dry run, would be copied).
    Copied {
        from: PathBuf,
        to: PathBuf,
        date_source: DateSource,
    },
    /// A file was skipped because its content already exists in the destination folder.
    Duplicate { from: PathBuf, existing: PathBuf },
    /// A file or folder could not be processed; organizing continued without it.
    Failed { path: PathBuf, error: anyhow::Error },
}

/// Totals for a whole run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub copied: usize,
    pub duplicates: usize,
    pub failed: usize,
}

impl Summary {
    fn record(&mut self, event: &Event) {
        match event {
            Event::Indexed { .. } => {}
            Event::Copied { .. } => self.copied += 1,
            Event::Duplicate { .. } => self.duplicates += 1,
            Event::Failed { .. } => self.failed += 1,
        }
    }
}

/// Copies every photo and video under `source` into `dest/yyyy/mm/`.
///
/// - The date comes from the file's embedded metadata when possible, otherwise
///   from its file-system timestamps.
/// - A file is skipped when its byte length and SHA-256 match a file in its
///   date folder. A new length allows hashing during the copy.
/// - Name clashes with different content get a numeric suffix (`IMG_1_1.jpg`);
///   existing media files in `dest` are preserved.
/// - Changed indexes are saved every [`Options::save_every`] successful copies
///   and once more at the end, unless this is a dry run.
///
/// Per-file problems are reported as [`Event::Failed`] and do not stop the run.
pub fn organize(
    source: &Path,
    dest: &Path,
    options: Options,
    on_event: impl FnMut(Event),
) -> Result<Summary> {
    ensure!(source.is_dir(), "{} is not a directory", source.display());
    if !options.dry_run {
        fs::create_dir_all(dest).with_context(|| format!("creating {}", dest.display()))?;
    }

    let mut organizer = Organizer {
        dest,
        options,
        dates: DateReader::new(options.time_zone),
        folders: HashMap::new(),
        reporter: Reporter {
            on_event,
            summary: Summary::default(),
        },
    };
    organizer.copy_tree(source);
    organizer.save_indexes();
    Ok(organizer.reporter.summary)
}

struct Organizer<'a, F> {
    dest: &'a Path,
    options: Options,
    dates: DateReader,
    /// Destination folders opened so far, so each is indexed once per run.
    folders: HashMap<PathBuf, DestinationFolder>,
    reporter: Reporter<F>,
}

/// A source file reserved during a dry run whose contents have not needed hashing yet.
struct PendingCopy {
    dest_name: String,
    source_path: PathBuf,
    stamp: FileStamp,
}

/// Whether a non-duplicate source file has already been hashed.
#[derive(Clone, Copy)]
enum UniqueFile {
    /// Size collided with an entry in the folder, so the file was hashed and proved distinct.
    Hashed(Signature),
    /// No file in the folder shares this byte size, so hashing was skipped.
    Unhashed,
}

/// Result of checking whether a source file duplicates anything in a folder.
enum DuplicateCheck {
    Duplicate(PathBuf),
    Unique(UniqueFile),
}

/// One destination folder's reconciled index plus any unhashed dry-run reservations.
struct DestinationFolder {
    index: FolderIndex,
    /// Only the first dry-run copy of a given size can remain unhashed.
    pending_by_size: HashMap<u64, PendingCopy>,
    pending_names: HashSet<String>,
}

impl DestinationFolder {
    fn new(index: FolderIndex) -> Self {
        Self {
            index,
            pending_by_size: HashMap::new(),
            pending_names: HashSet::new(),
        }
    }

    fn dir(&self) -> &Path {
        self.index.dir()
    }

    fn is_name_free(&self, name: &str) -> bool {
        !self.pending_names.contains(name) && self.index.is_name_free(name)
    }

    /// Checks whether `path` duplicates any file in this folder.
    ///
    /// Files whose byte size does not appear in the folder cannot be duplicates
    /// and are not hashed here.
    fn check_duplicate(&mut self, path: &Path, stamp: FileStamp) -> Result<DuplicateCheck> {
        let size = stamp.size_bytes();
        self.hash_pending_copy(size)?;
        if !self.index.has_size(size) {
            return Ok(DuplicateCheck::Unique(UniqueFile::Unhashed));
        }
        let signature = stamp.hash(path)?;
        if let Some(existing) = self.index.find_with_size(size, &signature.sha256) {
            return Ok(DuplicateCheck::Duplicate(self.dir().join(existing)));
        }
        Ok(DuplicateCheck::Unique(UniqueFile::Hashed(signature)))
    }

    /// On the first size collision, hash the earlier dry-run copy for this and
    /// all subsequent comparisons. Keep its reservation intact if hashing fails.
    fn hash_pending_copy(&mut self, size: u64) -> Result<()> {
        if let Entry::Occupied(entry) = self.pending_by_size.entry(size) {
            let pending = entry.get();
            let signature = pending.stamp.hash(&pending.source_path)?;
            let name = entry.remove().dest_name;
            self.pending_names.remove(&name);
            self.index.insert(name, signature);
        }
        Ok(())
    }

    /// Reserves a destination name during a dry run so later duplicates and name
    /// clashes are detected without hashing unique-size files up front.
    fn reserve_dry_run(
        &mut self,
        dest_name: String,
        source_path: &Path,
        stamp: FileStamp,
        unique: UniqueFile,
    ) {
        match unique {
            UniqueFile::Hashed(signature) => self.index.insert(dest_name, signature),
            UniqueFile::Unhashed => {
                self.pending_names.insert(dest_name.clone());
                self.pending_by_size.insert(
                    stamp.size_bytes(),
                    PendingCopy {
                        dest_name,
                        source_path: source_path.to_path_buf(),
                        stamp,
                    },
                );
            }
        }
    }
}

impl<F: FnMut(Event)> Organizer<'_, F> {
    fn copy_tree(&mut self, source: &Path) {
        // Never organize the destination into itself when it lives inside the source.
        let dest = fs::canonicalize(self.dest).ok();
        let should_visit = |entry: &DirEntry| {
            entry.depth() == 0
                || (!is_hidden(entry.file_name()) && !is_same_dir(entry, dest.as_deref()))
        };

        for entry in WalkDir::new(source)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(should_visit)
        {
            match entry {
                Ok(entry) if entry.file_type().is_file() && is_media(entry.path()) => {
                    self.copy_file(entry.path());
                }
                Ok(_) => {}
                Err(error) => {
                    let path = error.path().unwrap_or(source).to_path_buf();
                    self.reporter.emit(Event::Failed {
                        path,
                        error: error.into(),
                    });
                }
            }
        }
    }

    fn copy_file(&mut self, path: &Path) {
        if let Err(error) = self.try_copy_file(path) {
            self.reporter.emit(Event::Failed {
                path: path.to_path_buf(),
                error,
            });
        }
    }

    fn try_copy_file(&mut self, path: &Path) -> Result<()> {
        let original_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("file name is not valid UTF-8")?;
        let captured = self.dates.read(path)?;
        let folder = self.dest.join(captured.folder_name());
        let destination = open_folder(&mut self.folders, folder, &mut self.reporter)?;
        let stamp = FileStamp::read(path)?;

        let unique = match destination.check_duplicate(path, stamp)? {
            DuplicateCheck::Duplicate(existing) => {
                self.reporter.emit(Event::Duplicate {
                    from: path.to_path_buf(),
                    existing,
                });
                return Ok(());
            }
            DuplicateCheck::Unique(unique) => unique,
        };

        let name = candidate_names(original_name)
            .find(|name| destination.is_name_free(name))
            .expect("candidate names are unbounded");
        let target = destination.dir().join(&name);

        if self.options.dry_run {
            destination.reserve_dry_run(name, path, stamp, unique);
        } else {
            fs::create_dir_all(destination.dir())
                .with_context(|| format!("creating {}", destination.dir().display()))?;
            let copied = match unique {
                UniqueFile::Hashed(signature) => copy_atomically(path, &target, signature)?,
                UniqueFile::Unhashed => copy_and_hash_atomically(path, &target, stamp)?,
            };
            destination.index.insert(name, copied);
        }

        let date_source = captured.source;
        self.reporter.emit(Event::Copied {
            from: path.to_path_buf(),
            to: target,
            date_source,
        });
        if !self.options.dry_run && self.reporter.summary.copied % self.options.save_every == 0 {
            self.save_indexes();
        }
        Ok(())
    }

    fn save_indexes(&mut self) {
        if self.options.dry_run {
            return;
        }
        for folder in self.folders.values_mut() {
            debug_assert!(folder.pending_by_size.is_empty());
            if let Err(error) = folder.index.save() {
                self.reporter.emit(Event::Failed {
                    path: folder.dir().to_path_buf(),
                    error,
                });
            }
        }
    }
}

/// Returns the destination state of `folder`, opening and reconciling its index on first use.
fn open_folder<'m, F: FnMut(Event)>(
    folders: &'m mut HashMap<PathBuf, DestinationFolder>,
    folder: PathBuf,
    reporter: &mut Reporter<F>,
) -> Result<&'m mut DestinationFolder> {
    match folders.entry(folder) {
        Entry::Occupied(entry) => Ok(entry.into_mut()),
        Entry::Vacant(entry) => {
            let (index, stats) = FolderIndex::open(entry.key())?;
            if !stats.is_empty() {
                reporter.emit(Event::Indexed {
                    dir: entry.key().clone(),
                    stats,
                });
            }
            Ok(entry.insert(DestinationFolder::new(index)))
        }
    }
}

/// Forwards events to the caller while keeping the run's totals.
struct Reporter<F> {
    on_event: F,
    summary: Summary,
}

impl<F: FnMut(Event)> Reporter<F> {
    fn emit(&mut self, event: Event) {
        self.summary.record(&event);
        (self.on_event)(event);
    }
}

fn is_same_dir(entry: &DirEntry, dir: Option<&Path>) -> bool {
    dir.is_some_and(|dir| {
        entry.file_type().is_dir() && fs::canonicalize(entry.path()).is_ok_and(|path| path == dir)
    })
}

/// Names to try for a copied file, in order: `IMG.jpg`, `IMG_1.jpg`, `IMG_2.jpg`, …
fn candidate_names(original: &str) -> impl Iterator<Item = String> + '_ {
    let (stem, extension) = match original.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, Some(extension)),
        _ => (original, None),
    };
    let numbered = (1u32..).map(move |n| match extension {
        Some(extension) => format!("{stem}_{n}.{extension}"),
        None => format!("{stem}_{n}"),
    });
    std::iter::once(original.to_owned()).chain(numbered)
}

/// Copies `from` to `to`, keeping its original timestamps.
///
/// The copy is staged under a hidden name and renamed into place, so `to`
/// never exists half-written.
fn copy_atomically(from: &Path, to: &Path, signature: Signature) -> Result<Signature> {
    let dir = to.parent().context("copy target has no parent")?;
    let staging = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("staging copy of {}", from.display()))?
        .into_temp_path();
    fs::copy(from, &staging)
        .with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
    finalize_staged_copy(from, to, staging, signature)
}

/// Copies `from` to `to` while hashing its contents in a single pass.
///
/// Used when no file in the destination folder has the same byte size, so the
/// file cannot be a duplicate and does not need a separate pre-hash read.
fn copy_and_hash_atomically(from: &Path, to: &Path, stamp: FileStamp) -> Result<Signature> {
    let dir = to.parent().context("copy target has no parent")?;
    let mut source = File::open(from).with_context(|| format!("opening {}", from.display()))?;
    let permissions = source
        .metadata()
        .with_context(|| format!("reading metadata of {}", from.display()))?
        .permissions();

    let mut staging = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("staging copy of {}", from.display()))?;
    let (sha256, bytes_copied) = Digest::copy_and_hash(&mut source, &mut staging)
        .with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
    drop(source);

    ensure!(
        bytes_copied == stamp.size_bytes(),
        "{} changed while being copied",
        from.display()
    );
    staging
        .as_file()
        .set_permissions(permissions)
        .with_context(|| format!("setting permissions of {}", to.display()))?;
    let staging = staging.into_temp_path();

    finalize_staged_copy(from, to, staging, stamp.with_digest(sha256))
}

fn finalize_staged_copy(
    from: &Path,
    to: &Path,
    staging: tempfile::TempPath,
    signature: Signature,
) -> Result<Signature> {
    file_times::copy_times(from, &staging)?;
    signature.ensure_unchanged(from)?;
    let copied = signature.for_copy(&staging)?;
    staging
        .persist_noclobber(to)
        .with_context(|| format!("moving copy into {}", to.display()))?;
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use std::fs::FileTimes;
    use std::time::SystemTime;

    use super::*;
    use crate::folder_index::INDEX_FILE_NAME;

    /// A source and destination tree in a temporary directory.
    struct Fixture {
        _root: tempfile::TempDir,
        source: PathBuf,
        dest: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let source = root.path().join("source");
            let dest = root.path().join("dest");
            fs::create_dir(&source).unwrap();
            Self {
                source,
                dest,
                _root: root,
            }
        }

        fn add_source(&self, relative: &str, contents: &str) {
            let path = self.source.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }

        fn run(&self, options: Options) -> Summary {
            organize(&self.source, &self.dest, options, |_| {}).unwrap()
        }

        /// The single date folder all test files land in (they have no metadata,
        /// so they are dated by their creation time: the current month, in the default zone).
        fn date_folder(&self) -> PathBuf {
            self.dest.join(
                chrono::Utc::now()
                    .with_timezone(&DEFAULT_TIME_ZONE)
                    .format("%Y/%m")
                    .to_string(),
            )
        }

        fn date_folder_files(&self) -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(self.date_folder())
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    #[test]
    fn copies_media_recursively_into_date_folder() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "a");
        fixture.add_source("trip/b.mov", "b");
        fixture.add_source("notes.txt", "not media");

        let summary = fixture.run(Options::default());

        assert_eq!(
            summary,
            Summary {
                copied: 2,
                duplicates: 0,
                failed: 0
            }
        );
        assert_eq!(
            fixture.date_folder_files(),
            [INDEX_FILE_NAME, "a.jpg", "b.mov"]
        );
    }

    #[test]
    fn skips_files_whose_content_is_already_present() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "same");
        fixture.add_source("copy-of-a.jpg", "same");

        let summary = fixture.run(Options::default());

        assert_eq!(
            summary,
            Summary {
                copied: 1,
                duplicates: 1,
                failed: 0
            }
        );
        assert_eq!(fixture.date_folder_files(), [INDEX_FILE_NAME, "a.jpg"]);
    }

    #[test]
    fn is_idempotent_across_runs() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "a");

        fixture.run(Options::default());
        let second = fixture.run(Options::default());

        assert_eq!(
            second,
            Summary {
                copied: 0,
                duplicates: 1,
                failed: 0
            }
        );
    }

    #[test]
    fn notices_an_edited_destination_before_skipping_duplicates() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "original");
        fixture.run(Options::default());
        let dir = fixture.date_folder();
        assert!(FolderIndex::open(&dir).unwrap().1.is_empty());
        fs::write(dir.join("a.jpg"), "edited").unwrap();

        let summary = fixture.run(Options::default());

        assert_eq!(summary.copied, 1);
        assert_eq!(fs::read(dir.join("a.jpg")).unwrap(), b"edited");
        assert_eq!(fs::read(dir.join("a_1.jpg")).unwrap(), b"original");
        assert!(FolderIndex::open(&dir).unwrap().1.is_empty());
    }

    #[test]
    fn refuses_to_publish_a_copy_if_the_source_changed_after_hashing() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "original");
        let source = fixture.source.join("a.jpg");
        let signature = FileStamp::read(&source).unwrap().hash(&source).unwrap();
        fixture.add_source("a.jpg", "edited");
        let target = fixture.source.join("copy.jpg");

        assert!(copy_atomically(&source, &target, signature).is_err());
        assert!(!target.exists());
    }

    #[test]
    fn refuses_to_publish_a_streaming_copy_if_the_source_changed() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "original");
        let source = fixture.source.join("a.jpg");
        let stamp = FileStamp::read(&source).unwrap();
        fixture.add_source("a.jpg", "edited");
        let target = fixture.source.join("copy.jpg");

        assert!(copy_and_hash_atomically(&source, &target, stamp).is_err());
        assert!(!target.exists());
    }

    #[test]
    fn same_size_files_with_different_content_are_both_copied_and_indexed() {
        let fixture = Fixture::new();
        fixture.add_source("01/IMG.jpg", "first");
        fixture.add_source("02/IMG.jpg", "hello");
        fixture.add_source("03/dup.jpg", "hello");

        let summary = fixture.run(Options::default());

        assert_eq!(
            summary,
            Summary {
                copied: 2,
                duplicates: 1,
                failed: 0
            }
        );
        assert_eq!(
            fixture.date_folder_files(),
            [INDEX_FILE_NAME, "IMG.jpg", "IMG_1.jpg"]
        );
        let (index, stats) = FolderIndex::open(&fixture.date_folder()).unwrap();
        assert!(stats.is_empty());
        assert_eq!(index.find(&Digest::of_bytes(b"first")), Some("IMG.jpg"));
        assert_eq!(index.find(&Digest::of_bytes(b"hello")), Some("IMG_1.jpg"));
    }

    #[test]
    fn dry_run_skips_hashing_until_a_size_collision_occurs() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "first");
        fixture.add_source("b.jpg", "longer");
        fixture.add_source("c.jpg", "first");

        let (index, _) = FolderIndex::open(&fixture.date_folder()).unwrap();
        let mut destination = DestinationFolder::new(index);

        let a = fixture.source.join("a.jpg");
        let a_stamp = FileStamp::read(&a).unwrap();
        assert!(matches!(
            destination.check_duplicate(&a, a_stamp).unwrap(),
            DuplicateCheck::Unique(UniqueFile::Unhashed)
        ));
        destination.reserve_dry_run("a.jpg".to_owned(), &a, a_stamp, UniqueFile::Unhashed);

        let b = fixture.source.join("b.jpg");
        let b_stamp = FileStamp::read(&b).unwrap();
        assert!(matches!(
            destination.check_duplicate(&b, b_stamp).unwrap(),
            DuplicateCheck::Unique(UniqueFile::Unhashed)
        ));
        destination.reserve_dry_run("b.jpg".to_owned(), &b, b_stamp, UniqueFile::Unhashed);

        // Neither unique-size file was hashed yet.
        assert!(destination.index.is_empty());
        assert_eq!(destination.pending_by_size.len(), 2);

        // A second 5-byte file materializes only `a.jpg` and detects the duplicate.
        let c = fixture.source.join("c.jpg");
        let c_stamp = FileStamp::read(&c).unwrap();
        match destination.check_duplicate(&c, c_stamp).unwrap() {
            DuplicateCheck::Duplicate(existing) => {
                assert_eq!(existing, fixture.date_folder().join("a.jpg"));
            }
            DuplicateCheck::Unique(_) => panic!("expected duplicate"),
        }
        assert_eq!(destination.index.len(), 1);
        assert_eq!(destination.pending_by_size.len(), 1);
        assert_eq!(
            destination.pending_by_size[&b_stamp.size_bytes()].dest_name,
            "b.jpg"
        );
    }

    #[test]
    fn dry_run_handles_name_clashes_and_same_size_collisions_without_writing() {
        let fixture = Fixture::new();
        fixture.add_source("01/IMG.jpg", "short");
        fixture.add_source("02/IMG.jpg", "longer");
        fixture.add_source("03/a.jpg", "alpha");
        fixture.add_source("04/b.jpg", "bravo");
        fixture.add_source("05/c.jpg", "alpha");

        let mut copied_names = Vec::new();
        let mut duplicate_targets = Vec::new();
        let summary = organize(
            &fixture.source,
            &fixture.dest,
            Options {
                dry_run: true,
                save_every: NonZeroUsize::MIN,
                ..Options::default()
            },
            |event| match event {
                Event::Copied { to, .. } => {
                    copied_names.push(to.file_name().unwrap().to_string_lossy().into_owned());
                }
                Event::Duplicate { existing, .. } => {
                    duplicate_targets
                        .push(existing.file_name().unwrap().to_string_lossy().into_owned());
                }
                Event::Indexed { .. } | Event::Failed { .. } => {}
            },
        )
        .unwrap();

        assert_eq!(
            summary,
            Summary {
                copied: 4,
                duplicates: 1,
                failed: 0
            }
        );
        assert_eq!(copied_names, ["IMG.jpg", "IMG_1.jpg", "a.jpg", "b.jpg"]);
        assert_eq!(duplicate_targets, ["a.jpg"]);
        assert!(!fixture.dest.exists());
    }

    #[test]
    fn dry_run_and_copy_agree_on_existing_and_new_duplicates() {
        let fixture = Fixture::new();
        let dir = fixture.date_folder();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.jpg"), "same").unwrap();
        fs::write(dir.join("b.jpg"), "same").unwrap();
        FolderIndex::open(&dir).unwrap().0.save().unwrap();

        fixture.add_source("01/a.jpg", "diff");
        fixture.add_source("02/a.jpg", "");
        fixture.add_source("03/c.jpg", "same");
        fixture.add_source("04/d.jpg", "");
        fixture.add_source("05/e.jpg", "diff");

        for dry_run in [true, false] {
            let mut duplicates = Vec::new();
            let options = Options {
                dry_run,
                save_every: NonZeroUsize::MIN,
                ..Options::default()
            };
            let summary = organize(&fixture.source, &fixture.dest, options, |event| {
                if let Event::Duplicate { existing, .. } = event {
                    duplicates.push(existing);
                }
            })
            .unwrap();

            assert_eq!(summary.copied, 2);
            assert_eq!(summary.failed, 0);
            assert_eq!(
                duplicates,
                [dir.join("a.jpg"), dir.join("a_2.jpg"), dir.join("a_1.jpg")]
            );
            if dry_run {
                assert_eq!(
                    fixture.date_folder_files(),
                    [INDEX_FILE_NAME, "a.jpg", "b.jpg"]
                );
            }
        }
        assert_eq!(fs::read(dir.join("a_1.jpg")).unwrap(), b"diff");
        assert_eq!(fs::read(dir.join("a_2.jpg")).unwrap(), b"");
    }

    #[test]
    fn detects_duplicates_in_existing_unindexed_folder() {
        let fixture = Fixture::new();
        fixture.add_source("new-name.jpg", "photo");
        fs::create_dir_all(fixture.date_folder()).unwrap();
        fs::write(fixture.date_folder().join("old-name.jpg"), "photo").unwrap();

        let summary = fixture.run(Options::default());

        assert_eq!(summary.duplicates, 1);
        assert!(fixture.date_folder().join(INDEX_FILE_NAME).exists());
    }

    #[test]
    fn renames_on_name_clash_with_different_content() {
        let fixture = Fixture::new();
        fixture.add_source("one/IMG.jpg", "first");
        fixture.add_source("two/IMG.jpg", "second");

        fixture.run(Options::default());

        assert_eq!(
            fixture.date_folder_files(),
            [INDEX_FILE_NAME, "IMG.jpg", "IMG_1.jpg"]
        );
        let renamed = fs::read_to_string(fixture.date_folder().join("IMG_1.jpg")).unwrap();
        assert_eq!(renamed, "second");
    }

    #[test]
    fn saves_all_changed_months_every_two_copies_and_the_remainder_at_the_end() {
        let fixture = Fixture::new();
        let january = fixture.dest.join("2019/01").join(INDEX_FILE_NAME);
        let february = fixture.dest.join("2019/02").join(INDEX_FILE_NAME);
        let march = fixture.dest.join("2019/03").join(INDEX_FILE_NAME);
        for (name, date) in [
            ("a.jpg", "2019:01:01 12:00:00"),
            ("b.jpg", "2019:02:01 12:00:00"),
            ("c.jpg", "2019:03:01 12:00:00"),
        ] {
            fs::write(fixture.source.join(name), jpeg_with_exif_date(date)).unwrap();
        }
        let options = Options {
            save_every: NonZeroUsize::new(2).unwrap(),
            ..Options::default()
        };

        let summary = organize(&fixture.source, &fixture.dest, options, |event| {
            if let Event::Copied { from, .. } = event {
                if from.ends_with("a.jpg") {
                    assert!(!january.exists());
                }
                if from.ends_with("c.jpg") {
                    assert!(january.exists());
                    assert!(february.exists());
                    assert!(!march.exists());
                }
            }
        })
        .unwrap();

        assert_eq!(summary.copied, 3);
        assert!(march.exists());
        for (month, name) in [("01", "a.jpg"), ("02", "b.jpg"), ("03", "c.jpg")] {
            let dir = fixture.dest.join("2019").join(month);
            let (index, stats) = FolderIndex::open(&dir).unwrap();
            assert!(stats.is_empty());
            assert_eq!(index.len(), 1);
            assert_eq!(
                index.find(&Digest::of_file(&dir.join(name)).unwrap()),
                Some(name)
            );
        }
    }

    #[test]
    fn duplicates_and_failures_do_not_trigger_a_save() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "same");
        fixture.add_source("b.jpg", "same");
        let blocked = fixture.dest.join("1999/07");
        fs::create_dir_all(&blocked).unwrap();
        fs::write(blocked.join(INDEX_FILE_NAME), "invalid").unwrap();
        fs::write(
            fixture.source.join("c.jpg"),
            jpeg_with_exif_date("1999:07:01 12:00:00"),
        )
        .unwrap();
        fixture.add_source("d.jpg", "same");
        let index = fixture.date_folder().join(INDEX_FILE_NAME);
        let options = Options {
            save_every: NonZeroUsize::new(2).unwrap(),
            ..Options::default()
        };

        let summary = organize(&fixture.source, &fixture.dest, options, |_| {
            assert!(!index.exists());
        })
        .unwrap();

        assert_eq!(
            summary,
            Summary {
                copied: 1,
                duplicates: 2,
                failed: 1
            }
        );
        assert!(index.exists());
    }

    #[test]
    fn dry_run_changes_nothing() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "a");
        fixture.add_source("b.jpg", "a");

        let summary = fixture.run(Options {
            dry_run: true,
            save_every: NonZeroUsize::MIN,
            ..Options::default()
        });

        assert_eq!(
            summary,
            Summary {
                copied: 1,
                duplicates: 1,
                failed: 0
            }
        );
        assert!(!fixture.dest.exists());
    }

    #[test]
    fn ignores_destination_nested_inside_source() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "a");
        let nested_dest = fixture.source.join("organized");

        organize(&fixture.source, &nested_dest, Options::default(), |_| {}).unwrap();
        let second = organize(&fixture.source, &nested_dest, Options::default(), |_| {}).unwrap();

        assert_eq!(
            second,
            Summary {
                copied: 0,
                duplicates: 1,
                failed: 0
            }
        );
    }

    /// Runs `organize` and returns where the single source file was copied.
    fn organize_one(fixture: &Fixture, options: Options) -> PathBuf {
        let mut copied_to = None;
        organize(&fixture.source, &fixture.dest, options, |event| {
            if let Event::Copied { to, .. } = event {
                copied_to = Some(to);
            }
        })
        .unwrap();
        copied_to.expect("one file copied")
    }

    #[test]
    fn preserves_original_timestamps() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "a");
        let source = fixture.source.join("a.jpg");
        let past = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
        file_times::set_times(&source, FileTimes::new().set_modified(past)).unwrap();
        let original = fs::metadata(&source).unwrap();

        // Moving mtime back can also move the creation date back (macOS does this),
        // so take the destination from the report rather than assuming today.
        let copied = fs::metadata(organize_one(&fixture, Options::default())).unwrap();

        assert_eq!(copied.modified().unwrap(), past);
        if cfg!(any(target_os = "macos", windows)) {
            assert_eq!(copied.created().unwrap(), original.created().unwrap());
        }
    }

    /// A minimal JPEG whose only content is an EXIF `DateTimeOriginal`
    /// (`YYYY:MM:DD HH:MM:SS`).
    fn jpeg_with_exif_date(date: &str) -> Vec<u8> {
        const DATE_TIME_ORIGINAL: u16 = 0x9003;
        const EXIF_IFD_POINTER: u16 = 0x8769;
        const ASCII: u16 = 2;
        const LONG: u16 = 4;
        let date = [date.as_bytes(), b"\0"].concat();

        // Little-endian TIFF: header, IFD0 (one entry pointing at the EXIF IFD),
        // the EXIF IFD (one date entry), then the date string itself.
        let entry = |tag: u16, kind: u16, count: u32, value: u32| {
            [
                &1u16.to_le_bytes()[..],
                &tag.to_le_bytes(),
                &kind.to_le_bytes(),
            ]
            .concat()
            .into_iter()
            .chain(count.to_le_bytes())
            .chain(value.to_le_bytes())
            .chain(0u32.to_le_bytes()) // no next IFD
            .collect::<Vec<u8>>()
        };
        let ifd_len = 18; // entry count + one 12-byte entry + next-IFD offset
        let exif_ifd_offset = 8 + ifd_len;
        let date_offset = exif_ifd_offset + ifd_len;
        let date_len = u32::try_from(date.len()).unwrap();
        let tiff = [
            &b"II*\0"[..],
            &8u32.to_le_bytes(),
            &entry(EXIF_IFD_POINTER, LONG, 1, exif_ifd_offset),
            &entry(DATE_TIME_ORIGINAL, ASCII, date_len, date_offset),
            &date,
        ]
        .concat();

        let app1 = [&b"Exif\0\0"[..], &tiff].concat();
        let app1_len = u16::try_from(app1.len() + 2).unwrap();
        // nom-exif reads in blocks and gives up on files shorter than one, so pad
        // after EOI the way real photos are padded by their image data.
        let padding = [0u8; 4096];
        [
            &[0xFF, 0xD8, 0xFF, 0xE1][..],
            &app1_len.to_be_bytes(),
            &app1,
            &[0xFF, 0xD9],
            &padding,
        ]
        .concat()
    }

    #[test]
    fn folder_date_and_file_timestamps_are_independent() {
        let fixture = Fixture::new();
        let source = fixture.source.join("IMG.jpg");
        fs::write(&source, jpeg_with_exif_date("2019:05:17 08:30:00")).unwrap();
        let file_time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_672_531_200);
        file_times::set_times(&source, FileTimes::new().set_modified(file_time)).unwrap();
        let original = fs::metadata(&source).unwrap();

        let options = Options {
            time_zone: chrono_tz::Asia::Tokyo,
            ..Options::default()
        };
        let copied_to = organize_one(&fixture, options);

        // The folder follows the photo's metadata...
        assert_eq!(
            copied_to,
            fixture.dest.join("2019").join("05").join("IMG.jpg")
        );
        // ...while the copy keeps the source file's own timestamps, untouched by
        // the metadata date or the time zone.
        let copied = fs::metadata(&copied_to).unwrap();
        assert_eq!(copied.modified().unwrap(), file_time);
        if cfg!(any(target_os = "macos", windows)) {
            assert_eq!(copied.created().unwrap(), original.created().unwrap());
        }
    }

    #[test]
    fn groups_files_from_different_days_in_the_same_month_folder() {
        let fixture = Fixture::new();
        fs::write(
            fixture.source.join("early.jpg"),
            jpeg_with_exif_date("2019:05:01 08:30:00"),
        )
        .unwrap();
        fs::write(
            fixture.source.join("late.jpg"),
            jpeg_with_exif_date("2019:05:28 18:00:00"),
        )
        .unwrap();

        let summary = fixture.run(Options::default());

        assert_eq!(
            summary,
            Summary {
                copied: 2,
                duplicates: 0,
                failed: 0
            }
        );
        let mut names: Vec<String> = fs::read_dir(fixture.dest.join("2019").join("05"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, [INDEX_FILE_NAME, "early.jpg", "late.jpg"]);
    }

    #[test]
    fn copies_read_only_source_files() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "a");
        let source = fixture.source.join("a.jpg");
        let mut permissions = fs::metadata(&source).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&source, permissions).unwrap();

        let copied = organize_one(&fixture, Options::default());

        assert_eq!(fs::read_to_string(copied).unwrap(), "a");
    }

    #[test]
    fn numbers_candidate_names_before_the_extension() {
        let names: Vec<String> = candidate_names("IMG.final.jpg").take(3).collect();
        assert_eq!(
            names,
            ["IMG.final.jpg", "IMG.final_1.jpg", "IMG.final_2.jpg"]
        );
    }

    #[test]
    fn numbers_candidate_names_without_extension() {
        let names: Vec<String> = candidate_names("README").take(2).collect();
        assert_eq!(names, ["README", "README_1"]);
    }
}
