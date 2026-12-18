//! The `organize` command: copy photos and videos into `yyyy/mm` folders,
//! skipping any file whose content is already in the destination.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use chrono_tz::Tz;

use crate::capture_date::{DEFAULT_TIME_ZONE, DateReader, DateSource};
use crate::content_index::{Check, ContentIndex, Contents};
use crate::digest::Digest;
use crate::file_stamp::FileStamp;
use crate::file_times;
use crate::media::MediaSelection;
use crate::walk::visible_tree;

/// How to run [`organize`].
#[derive(Clone, Debug)]
pub struct Options {
    /// Report what would happen without creating or copying anything.
    pub dry_run: bool,
    /// The time zone that decides which `yyyy/mm` folder a file belongs in.
    pub time_zone: Tz,
    /// Which source files to copy. Duplicate checks still compare against
    /// every destination file in scope, whatever its type.
    pub selection: MediaSelection,
    /// Where to look for an existing copy of each file.
    pub duplicate_scope: DuplicateScope,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            dry_run: false,
            time_zone: DEFAULT_TIME_ZONE,
            selection: MediaSelection::All,
            duplicate_scope: DuplicateScope::Library,
        }
    }
}

/// Which destination files a source file is compared against.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DuplicateScope {
    /// Every visible file anywhere under the destination, listed once before
    /// the first copy.
    #[default]
    Library,
    /// Only the files in the source file's own `yyyy/mm` folder, each folder
    /// listed the first time a file targets it.
    DateFolder,
}

/// Something that happened while organizing, reported as it happens.
#[derive(Debug)]
pub enum Event {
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
            Event::Copied { .. } => self.copied += 1,
            Event::Duplicate { .. } => self.duplicates += 1,
            Event::Failed { .. } => self.failed += 1,
        }
    }
}

/// Copies every photo and video under `source` that `options.selection`
/// selects into `dest/yyyy/mm/`.
///
/// - The date comes from the file's embedded metadata when possible, otherwise
///   from its file-system timestamps.
/// - A file is skipped when its byte length and SHA-256 match a file in
///   `options.duplicate_scope`. Files are hashed only when their size matches
///   another file's there; others are hashed while they are copied.
/// - Name clashes with different content get a numeric suffix (`IMG_1_1.jpg`);
///   existing files in `dest` are never replaced.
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

    let mut reporter = Reporter {
        on_event,
        summary: Summary::default(),
    };
    let index = DestinationIndex::new(options.duplicate_scope, source, dest, &mut reporter);
    let mut organizer = Organizer {
        dest,
        dates: DateReader::new(options.time_zone),
        options,
        index,
        claimed: ClaimedPaths::default(),
        reporter,
    };
    organizer.copy_tree(source);
    Ok(organizer.reporter.summary)
}

struct Organizer<'a, F> {
    dest: &'a Path,
    options: Options,
    dates: DateReader,
    index: DestinationIndex,
    claimed: ClaimedPaths,
    reporter: Reporter<F>,
}

impl<F: FnMut(Event)> Organizer<'_, F> {
    fn copy_tree(&mut self, source: &Path) {
        // Never organize the destination into itself when it lives inside the source.
        for entry in visible_tree(source, Some(self.dest)) {
            match entry {
                Ok(entry)
                    if entry.file_type().is_file()
                        && self.options.selection.selects(entry.path()) =>
                {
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
        match self.try_copy_file(path) {
            Ok(event) => self.reporter.emit(event),
            Err(error) => self.reporter.emit(Event::Failed {
                path: path.to_path_buf(),
                error,
            }),
        }
    }

    fn try_copy_file(&mut self, path: &Path) -> Result<Event> {
        let original_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("file name is not valid UTF-8")?;
        let captured = self.dates.read(path)?;
        let folder = self.dest.join(captured.folder_name());
        let index = self.index.for_folder(&folder)?;
        let stamp = FileStamp::read(path)?;

        let known_digest = match index.check(path, stamp)? {
            Check::Duplicate(existing) => {
                return Ok(Event::Duplicate {
                    from: path.to_path_buf(),
                    existing,
                });
            }
            Check::Unique(digest) => digest,
        };

        let target = candidate_names(original_name)
            .map(|name| folder.join(name))
            .find(|target| self.claimed.is_free(target))
            .expect("candidate names are unbounded");

        let contents = if self.options.dry_run {
            match known_digest {
                Some(digest) => Contents::Hashed(digest),
                None => Contents::Unhashed(path.to_path_buf()),
            }
        } else {
            fs::create_dir_all(&folder)
                .with_context(|| format!("creating {}", folder.display()))?;
            Contents::Hashed(match known_digest {
                Some(digest) => copy_atomically(path, &target, stamp).map(|()| digest)?,
                None => copy_and_hash_atomically(path, &target, stamp)?,
            })
        };
        index.add(target.clone(), stamp.size_bytes(), contents);
        self.claimed.claim(target.clone());

        Ok(Event::Copied {
            from: path.to_path_buf(),
            to: target,
            date_source: captured.source,
        })
    }
}

/// What the destination already holds, in the run's [`DuplicateScope`].
enum DestinationIndex {
    /// The whole library, listed before the first copy.
    Library(ContentIndex),
    /// One index per date folder. A folder has been listed exactly when it
    /// has an entry, so each is listed at most once per run.
    PerFolder(HashMap<PathBuf, ContentIndex>),
}

impl DestinationIndex {
    /// Prepares the index for `scope`. Library entries that cannot be listed
    /// are reported as failures and left out.
    fn new<F: FnMut(Event)>(
        scope: DuplicateScope,
        source: &Path,
        dest: &Path,
        reporter: &mut Reporter<F>,
    ) -> Self {
        match scope {
            // The source is skipped when it lives inside the destination, or
            // every source file would be its own duplicate.
            DuplicateScope::Library => {
                Self::Library(ContentIndex::of_tree(dest, Some(source), |path, error| {
                    reporter.emit(Event::Failed { path, error });
                }))
            }
            DuplicateScope::DateFolder => Self::PerFolder(HashMap::new()),
        }
    }

    /// The index that files headed for `folder` are checked against.
    fn for_folder(&mut self, folder: &Path) -> Result<&mut ContentIndex> {
        match self {
            Self::Library(index) => Ok(index),
            Self::PerFolder(folders) => Ok(match folders.entry(folder.to_path_buf()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    let index = ContentIndex::of_folder(entry.key())?;
                    entry.insert(index)
                }
            }),
        }
    }
}

/// Destination paths given to files in this run, which a dry run never
/// creates on disk.
#[derive(Debug, Default)]
struct ClaimedPaths(HashSet<PathBuf>);

impl ClaimedPaths {
    /// Whether `path` is unused, both on disk and by this run. The disk check
    /// also covers hidden files, which are never compared.
    fn is_free(&self, path: &Path) -> bool {
        !self.0.contains(path) && !path.exists()
    }

    fn claim(&mut self, path: PathBuf) {
        self.0.insert(path);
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
fn copy_atomically(from: &Path, to: &Path, stamp: FileStamp) -> Result<()> {
    let dir = to.parent().context("copy target has no parent")?;
    let staging = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("staging copy of {}", from.display()))?
        .into_temp_path();
    fs::copy(from, &staging)
        .with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
    finalize_staged_copy(from, to, staging, stamp)
}

/// Copies `from` to `to` while hashing its contents in a single pass.
///
/// Used when no file in the destination folder has the same byte size, so the
/// file cannot be a duplicate and does not need a separate pre-hash read.
fn copy_and_hash_atomically(from: &Path, to: &Path, stamp: FileStamp) -> Result<Digest> {
    let dir = to.parent().context("copy target has no parent")?;
    let mut source = File::open(from).with_context(|| format!("opening {}", from.display()))?;
    let permissions = source
        .metadata()
        .with_context(|| format!("reading metadata of {}", from.display()))?
        .permissions();

    let mut staging = tempfile::NamedTempFile::new_in(dir)
        .with_context(|| format!("staging copy of {}", from.display()))?;
    let (digest, _) = Digest::copy_and_hash(&mut source, &mut staging)
        .with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
    drop(source);

    staging
        .as_file()
        .set_permissions(permissions)
        .with_context(|| format!("setting permissions of {}", to.display()))?;
    finalize_staged_copy(from, to, staging.into_temp_path(), stamp)?;
    Ok(digest)
}

/// Gives the staged copy the source's timestamps and moves it into place,
/// unless the source changed since `stamp` was read or the copy is incomplete.
fn finalize_staged_copy(
    from: &Path,
    to: &Path,
    staging: tempfile::TempPath,
    stamp: FileStamp,
) -> Result<()> {
    file_times::copy_times(from, &staging)?;
    stamp.ensure_unchanged(from)?;
    let copied_bytes = fs::metadata(&staging)
        .with_context(|| format!("reading metadata of {}", staging.display()))?
        .len();
    ensure!(
        copied_bytes == stamp.size_bytes(),
        "unexpected copy size for {}",
        from.display()
    );
    staging
        .persist_noclobber(to)
        .with_context(|| format!("moving copy into {}", to.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs::FileTimes;
    use std::time::SystemTime;

    use super::*;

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

        /// The date folder for freshly written files without embedded dates.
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
        assert_eq!(fixture.date_folder_files(), ["a.jpg", "b.mov"]);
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
        assert_eq!(fixture.date_folder_files(), ["a.jpg"]);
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
        fs::write(dir.join("a.jpg"), "edited").unwrap();

        let summary = fixture.run(Options::default());

        assert_eq!(summary.copied, 1);
        assert_eq!(fs::read(dir.join("a.jpg")).unwrap(), b"edited");
        assert_eq!(fs::read(dir.join("a_1.jpg")).unwrap(), b"original");
    }

    #[test]
    fn refuses_to_publish_a_copy_if_the_source_changed_after_hashing() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "original");
        let source = fixture.source.join("a.jpg");
        let stamp = FileStamp::read(&source).unwrap();
        stamp.hash(&source).unwrap();
        fixture.add_source("a.jpg", "edited");
        let target = fixture.source.join("copy.jpg");

        assert!(copy_atomically(&source, &target, stamp).is_err());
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
    fn same_size_files_with_different_content_are_both_copied() {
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
        assert_eq!(fixture.date_folder_files(), ["IMG.jpg", "IMG_1.jpg"]);
        let read = |name: &str| fs::read(fixture.date_folder().join(name)).unwrap();
        assert_eq!(read("IMG.jpg"), b"first");
        assert_eq!(read("IMG_1.jpg"), b"hello");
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
                Event::Failed { .. } => {}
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

        fixture.add_source("01/a.jpg", "diff");
        fixture.add_source("02/a.jpg", "");
        fixture.add_source("03/c.jpg", "same");
        fixture.add_source("04/d.jpg", "");
        fixture.add_source("05/e.jpg", "diff");

        for dry_run in [true, false] {
            let mut duplicates = Vec::new();
            let options = Options {
                dry_run,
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
                assert_eq!(fixture.date_folder_files(), ["a.jpg", "b.jpg"]);
            }
        }
        assert_eq!(fs::read(dir.join("a_1.jpg")).unwrap(), b"diff");
        assert_eq!(fs::read(dir.join("a_2.jpg")).unwrap(), b"");
    }

    #[test]
    fn copies_only_selected_extensions() {
        let fixture = Fixture::new();
        for name in ["a.jpg", "b.GIF", "c.jpeg", "d.png", "e.mov"] {
            fixture.add_source(name, name);
        }

        let selection = MediaSelection::only(["jpg".parse().unwrap(), "gif".parse().unwrap()]);
        let summary = fixture.run(Options {
            selection,
            ..Options::default()
        });

        assert_eq!(summary.copied, 2);
        assert_eq!(fixture.date_folder_files(), ["a.jpg", "b.GIF"]);
    }

    #[test]
    fn selected_files_are_still_checked_against_every_destination_file() {
        let fixture = Fixture::new();
        let dir = fixture.date_folder();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("renamed.jpeg"), "same bytes").unwrap();
        fixture.add_source("photo.jpg", "same bytes");

        let selection = MediaSelection::only(["jpg".parse().unwrap()]);
        let summary = fixture.run(Options {
            selection,
            ..Options::default()
        });

        assert_eq!(summary.duplicates, 1);
        assert_eq!(fixture.date_folder_files(), ["renamed.jpeg"]);
    }

    #[test]
    fn detects_duplicates_already_in_the_destination() {
        let fixture = Fixture::new();
        fixture.add_source("new-name.jpg", "photo");
        fs::create_dir_all(fixture.date_folder()).unwrap();
        fs::write(fixture.date_folder().join("old-name.jpg"), "photo").unwrap();

        let summary = fixture.run(Options::default());

        assert_eq!(summary.duplicates, 1);
        assert_eq!(fixture.date_folder_files(), ["old-name.jpg"]);
    }

    fn date_folder_scope() -> Options {
        Options {
            duplicate_scope: DuplicateScope::DateFolder,
            ..Options::default()
        }
    }

    /// Puts `contents` at `relative` under the destination, as an earlier import would.
    fn add_to_library(fixture: &Fixture, relative: &str, contents: &str) -> PathBuf {
        let path = fixture.dest.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn skips_a_file_already_in_another_folder_of_the_library() {
        let fixture = Fixture::new();
        let existing = add_to_library(&fixture, "2001/01/old.jpg", "photo");
        fixture.add_source("new.jpg", "photo");

        let mut duplicates = Vec::new();
        let summary = organize(
            &fixture.source,
            &fixture.dest,
            Options::default(),
            |event| {
                if let Event::Duplicate { existing, .. } = event {
                    duplicates.push(existing);
                }
            },
        )
        .unwrap();

        assert_eq!(summary.copied, 0);
        assert_eq!(duplicates, [existing]);
        assert!(!fixture.date_folder().exists());
    }

    #[test]
    fn date_folder_scope_copies_a_file_found_only_in_another_folder() {
        let fixture = Fixture::new();
        add_to_library(&fixture, "2001/01/old.jpg", "photo");
        fixture.add_source("new.jpg", "photo");

        let summary = fixture.run(date_folder_scope());

        assert_eq!(summary.copied, 1);
        assert_eq!(fixture.date_folder_files(), ["new.jpg"]);
    }

    #[test]
    fn library_scope_ignores_hidden_folders_in_the_destination() {
        let fixture = Fixture::new();
        add_to_library(&fixture, ".Trash/old.jpg", "photo");
        fixture.add_source("new.jpg", "photo");

        let summary = fixture.run(Options::default());

        assert_eq!(summary.copied, 1);
    }

    #[test]
    fn copies_content_with_two_dates_once_per_scope() {
        let fixture = Fixture::new();
        for (name, seconds) in [("a.jpg", 1_600_000_000), ("b.jpg", 1_500_000_000)] {
            fixture.add_source(name, "same bytes");
            let modified = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
            let times = FileTimes::new().set_modified(modified);
            file_times::set_times(&fixture.source.join(name), times).unwrap();
        }

        for dry_run in [true, false] {
            let library = Options {
                dry_run,
                ..Options::default()
            };
            assert_eq!(fixture.run(library).copied, 1, "library, dry run {dry_run}");
        }
        assert!(fixture.dest.join("2020/09/a.jpg").exists());

        let summary = fixture.run(date_folder_scope());
        assert_eq!(summary.copied, 1);
        assert_eq!(summary.duplicates, 1);
        assert!(fixture.dest.join("2017/07/b.jpg").exists());
    }

    #[test]
    fn library_scope_does_not_count_a_source_inside_the_destination() {
        let fixture = Fixture::new();
        let inbox = fixture.dest.join("inbox");
        fs::create_dir_all(&inbox).unwrap();
        fs::write(inbox.join("a.jpg"), "a").unwrap();

        let summary = organize(&inbox, &fixture.dest, Options::default(), |_| {}).unwrap();

        assert_eq!(summary.copied, 1);
        assert_eq!(fixture.date_folder_files(), ["a.jpg"]);
    }

    #[test]
    fn paths_are_taken_by_files_on_disk_and_by_claims() {
        let dir = tempfile::tempdir().unwrap();
        let hidden = dir.path().join(".hidden.jpg");
        fs::write(&hidden, "on disk but never compared").unwrap();
        let mut claimed = ClaimedPaths::default();
        claimed.claim(dir.path().join("claimed.jpg"));

        assert!(!claimed.is_free(&hidden));
        assert!(!claimed.is_free(&dir.path().join("claimed.jpg")));
        assert!(claimed.is_free(&dir.path().join("free.jpg")));
    }

    #[test]
    fn ignores_and_preserves_old_signature_files() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "photo");
        let dir = fixture.date_folder();
        fs::create_dir_all(&dir).unwrap();
        for name in [".sha256.json", ".sha256"] {
            fs::write(dir.join(name), "not valid").unwrap();
        }

        let summary = fixture.run(Options::default());

        assert_eq!(summary.copied, 1);
        assert_eq!(
            fixture.date_folder_files(),
            [".sha256", ".sha256.json", "a.jpg"]
        );
        assert_eq!(fs::read(dir.join(".sha256.json")).unwrap(), b"not valid");
    }

    #[test]
    fn renames_on_name_clash_with_different_content() {
        let fixture = Fixture::new();
        fixture.add_source("one/IMG.jpg", "first");
        fixture.add_source("two/IMG.jpg", "second");

        fixture.run(Options::default());

        assert_eq!(fixture.date_folder_files(), ["IMG.jpg", "IMG_1.jpg"]);
        let renamed = fs::read_to_string(fixture.date_folder().join("IMG_1.jpg")).unwrap();
        assert_eq!(renamed, "second");
    }

    #[test]
    fn dry_run_changes_nothing() {
        let fixture = Fixture::new();
        fixture.add_source("a.jpg", "a");
        fixture.add_source("b.jpg", "a");

        let summary = fixture.run(Options {
            dry_run: true,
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

        let copied_to = organize_one(&fixture, Options::default());
        assert_eq!(copied_to, fixture.dest.join("2020/09/a.jpg"));

        let copied = fs::metadata(copied_to).unwrap();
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
        assert_eq!(names, ["early.jpg", "late.jpg"]);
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
