//! Which contents a destination already holds, for duplicate checks.
//!
//! Two files can only have the same content if they have the same size, and a
//! size costs one `stat` while a hash costs a full read. So an index is built
//! from sizes only, and a size's files are hashed the first time another file
//! of that size arrives. When sizes rarely collide, most files are never read.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::digest::Digest;
use crate::file_stamp::FileStamp;
use crate::media::is_hidden;
use crate::walk::visible_tree;

/// A set of files grouped by size and hashed only on demand.
#[derive(Debug, Default)]
pub struct ContentIndex {
    by_size: HashMap<u64, SizeGroup>,
}

/// The files of one size: hashed once a second file of that size was checked.
#[derive(Debug, Default)]
struct SizeGroup {
    /// The first path seen for each digest.
    hashed: HashMap<Digest, PathBuf>,
    /// In scan order, so the first of several identical files is the one reported.
    unhashed: Vec<KnownFile>,
}

/// An indexed file whose contents have not been needed yet.
#[derive(Debug)]
struct KnownFile {
    /// Where the file is, or will be, in the destination.
    path: PathBuf,
    /// Where its bytes can be read: the file itself, or its source in a dry run.
    contents_at: PathBuf,
}

/// The outcome of checking a file against the index.
#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    /// An indexed file, at this path, has the same contents.
    Duplicate(PathBuf),
    /// No indexed file has the same contents. The digest is known only if
    /// another file of the same size forced hashing.
    Unique(Option<Digest>),
}

/// The contents of a file added to the index.
#[derive(Debug)]
pub enum Contents {
    /// Already hashed, for example while being copied.
    Hashed(Digest),
    /// Not hashed yet; the bytes can be read from this path when needed.
    Unhashed(PathBuf),
}

impl ContentIndex {
    /// Indexes the files directly in `dir` by size, without reading them.
    ///
    /// A missing folder is empty. Hidden files, symlinks, and subdirectories
    /// are ignored.
    pub fn of_folder(dir: &Path) -> Result<Self> {
        let mut index = Self::default();
        for (path, size) in visible_files(dir)? {
            index.insert_unhashed(path, size);
        }
        Ok(index)
    }

    /// Indexes every file under `root`, in any subfolder, by size, without
    /// reading them.
    ///
    /// A missing `root` is empty. Hidden files and folders, symlinks, and the
    /// folder `skip` are ignored. Entries that cannot be listed are passed to
    /// `on_unreadable` and left out; everything else is still indexed.
    pub fn of_tree(
        root: &Path,
        skip: Option<&Path>,
        mut on_unreadable: impl FnMut(PathBuf, anyhow::Error),
    ) -> Self {
        let mut index = Self::default();
        for entry in visible_tree(root, skip) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) if error.depth() == 0 && is_not_found(&error) => break,
                Err(error) => {
                    let path = error.path().unwrap_or(root).to_path_buf();
                    on_unreadable(path, error.into());
                    continue;
                }
            };
            if !entry.file_type().is_file() {
                continue;
            }
            match entry.metadata() {
                Ok(metadata) => index.insert_unhashed(entry.into_path(), metadata.len()),
                Err(error) => on_unreadable(entry.into_path(), error.into()),
            }
        }
        index
    }

    /// Checks whether the file at `path`, last seen as `stamp`, is indexed.
    ///
    /// The file is hashed only when the index holds another file of its size,
    /// and those files are hashed too the first time that happens.
    pub fn check(&mut self, path: &Path, stamp: FileStamp) -> Result<Check> {
        let Some(group) = self.by_size.get_mut(&stamp.size_bytes()) else {
            return Ok(Check::Unique(None));
        };
        group.hash_all()?;
        let digest = stamp.hash(path)?;
        Ok(match group.hashed.get(&digest) {
            Some(existing) => Check::Duplicate(existing.clone()),
            None => Check::Unique(Some(digest)),
        })
    }

    /// Records a file added at `path`, so later files are checked against it.
    pub fn add(&mut self, path: PathBuf, size_bytes: u64, contents: Contents) {
        let group = self.group(size_bytes);
        match contents {
            Contents::Hashed(digest) => {
                group.hashed.entry(digest).or_insert(path);
            }
            Contents::Unhashed(contents_at) => {
                group.unhashed.push(KnownFile { path, contents_at });
            }
        }
    }

    fn insert_unhashed(&mut self, path: PathBuf, size_bytes: u64) {
        self.group(size_bytes).unhashed.push(KnownFile {
            contents_at: path.clone(),
            path,
        });
    }

    fn group(&mut self, size_bytes: u64) -> &mut SizeGroup {
        self.by_size.entry(size_bytes).or_default()
    }
}

impl SizeGroup {
    /// Hashes every unhashed file, leaving the group unchanged if any read fails.
    fn hash_all(&mut self) -> Result<()> {
        let digests = self
            .unhashed
            .iter()
            .map(|file| Digest::of_file(&file.contents_at))
            .collect::<Result<Vec<_>>>()?;
        for (file, digest) in self.unhashed.drain(..).zip(digests) {
            self.hashed.entry(digest).or_insert(file.path);
        }
        Ok(())
    }
}

fn is_not_found(error: &walkdir::Error) -> bool {
    error
        .io_error()
        .is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
}

/// The regular, visible files directly inside `dir` and their sizes, by name.
fn visible_files(dir: &Path) -> Result<Vec<(PathBuf, u64)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("listing {}", dir.display())),
    };

    let mut files = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("listing {}", dir.display()))?;
        if is_hidden(&entry.file_name()) {
            continue;
        }
        let metadata = entry
            .metadata()
            .with_context(|| format!("reading metadata of {}", entry.path().display()))?;
        if metadata.is_file() {
            files.push((entry.path(), metadata.len()));
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, relative: &str, contents: &str) -> PathBuf {
        let path = dir.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    fn check(index: &mut ContentIndex, path: &Path) -> Check {
        index.check(path, FileStamp::read(path).unwrap()).unwrap()
    }

    fn unhashed_count(index: &ContentIndex, size: u64) -> usize {
        index.by_size[&size].unhashed.len()
    }

    fn tree(root: &Path, skip: Option<&Path>) -> ContentIndex {
        ContentIndex::of_tree(root, skip, |path, error| {
            panic!("unexpected error at {}: {error:#}", path.display())
        })
    }

    #[test]
    fn missing_folder_is_empty() {
        let root = tempfile::tempdir().unwrap();
        let index = ContentIndex::of_folder(&root.path().join("2024/01")).unwrap();
        assert!(index.by_size.is_empty());
    }

    #[test]
    fn folder_index_ignores_hidden_files_and_subdirectories() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".sha256.json", "{}");
        write(dir.path(), "nested/a.jpg", "photo");

        let index = ContentIndex::of_folder(dir.path()).unwrap();

        assert!(index.by_size.is_empty());
    }

    #[test]
    fn tree_index_finds_duplicates_in_any_subfolder() {
        let root = tempfile::tempdir().unwrap();
        let existing = write(root.path(), "2019/05/a.jpg", "same");
        write(root.path(), "2024/07/b.jpg", "diff");
        let source = tempfile::tempdir().unwrap();
        let incoming = write(source.path(), "c.jpg", "same");
        let mut index = tree(root.path(), None);

        assert_eq!(check(&mut index, &incoming), Check::Duplicate(existing));
    }

    #[test]
    fn tree_index_ignores_hidden_entries_and_the_skipped_folder() {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), ".Trash/a.jpg", "photo");
        write(root.path(), "2024/07/.b.jpg", "photo");
        write(root.path(), "inbox/c.jpg", "photo");

        let index = tree(root.path(), Some(&root.path().join("inbox")));

        assert!(index.by_size.is_empty());
    }

    #[test]
    fn missing_tree_is_empty() {
        let root = tempfile::tempdir().unwrap();
        let index = tree(&root.path().join("missing"), None);
        assert!(index.by_size.is_empty());
    }

    #[test]
    fn file_with_a_new_size_is_unique_without_hashing_anything() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.jpg", "existing");
        let source = tempfile::tempdir().unwrap();
        let incoming = write(source.path(), "b.jpg", "new");
        let mut index = ContentIndex::of_folder(dir.path()).unwrap();

        assert_eq!(check(&mut index, &incoming), Check::Unique(None));
        assert_eq!(unhashed_count(&index, 8), 1);
    }

    #[test]
    fn hashes_a_size_group_on_its_first_collision() {
        let dir = tempfile::tempdir().unwrap();
        let existing = write(dir.path(), "a.jpg", "same");
        write(dir.path(), "b.jpg", "longer");
        let source = tempfile::tempdir().unwrap();
        let duplicate = write(source.path(), "a.jpg", "same");
        let distinct = write(source.path(), "c.jpg", "diff");
        let mut index = ContentIndex::of_folder(dir.path()).unwrap();

        assert_eq!(check(&mut index, &duplicate), Check::Duplicate(existing));
        assert_eq!(
            check(&mut index, &distinct),
            Check::Unique(Some(Digest::of_bytes(b"diff")))
        );
        assert_eq!(unhashed_count(&index, 4), 0);
        assert_eq!(unhashed_count(&index, 6), 1);
    }

    #[test]
    fn reports_the_first_name_among_identical_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "b.jpg", "same");
        let first = write(dir.path(), "a.jpg", "same");
        let source = tempfile::tempdir().unwrap();
        let incoming = write(source.path(), "c.jpg", "same");
        let mut index = ContentIndex::of_folder(dir.path()).unwrap();

        assert_eq!(check(&mut index, &incoming), Check::Duplicate(first));
    }

    #[test]
    fn reads_unhashed_additions_from_their_source() {
        let dir = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let reserved = write(source.path(), "a.jpg", "photo");
        let incoming = write(source.path(), "b.jpg", "photo");
        let mut index = ContentIndex::of_folder(dir.path()).unwrap();
        let target = dir.path().join("a.jpg");

        index.add(target.clone(), 5, Contents::Unhashed(reserved));

        assert_eq!(check(&mut index, &incoming), Check::Duplicate(target));
    }

    #[test]
    fn keeps_files_unhashed_when_a_read_fails() {
        let dir = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let incoming = write(source.path(), "b.jpg", "photo");
        let mut index = ContentIndex::of_folder(dir.path()).unwrap();
        let missing = source.path().join("missing.jpg");
        index.add(dir.path().join("a.jpg"), 5, Contents::Unhashed(missing));

        assert!(
            index
                .check(&incoming, FileStamp::read(&incoming).unwrap())
                .is_err()
        );
        assert_eq!(unhashed_count(&index, 5), 1);
    }
}
