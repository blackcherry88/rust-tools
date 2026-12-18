//! What one destination folder already holds, for duplicate checks.
//!
//! Two files can only have the same content if they have the same size, and a
//! size costs one `stat` while a hash costs a full read. So a folder is scanned
//! for sizes only, and a size's files are hashed the first time another file of
//! that size arrives. When sizes rarely collide, most files are never read.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::digest::Digest;
use crate::file_stamp::FileStamp;
use crate::media::is_hidden;

/// The files in one folder, grouped by size and hashed only on demand.
#[derive(Debug)]
pub struct FolderContents {
    dir: PathBuf,
    by_size: HashMap<u64, SizeGroup>,
    /// Names added during this run, which a dry run never creates on disk.
    added_names: HashSet<String>,
}

/// The files of one size: hashed once a second file of that size was checked.
#[derive(Debug, Default)]
struct SizeGroup {
    /// The first file name seen for each digest.
    hashed: HashMap<Digest, PathBuf>,
    /// In name order, so the first of several identical files is the one reported.
    unhashed: Vec<KnownFile>,
}

/// A file of the folder whose contents have not been needed yet.
#[derive(Debug)]
struct KnownFile {
    /// Where the file is, or will be, in the folder.
    path: PathBuf,
    /// Where its bytes can be read: the file itself, or its source in a dry run.
    contents_at: PathBuf,
}

/// The outcome of checking a file against the folder.
#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    /// A file already in the folder, at this path, has the same contents.
    Duplicate(PathBuf),
    /// No file in the folder has the same contents. The digest is known only
    /// if another file of the same size forced hashing.
    Unique(Option<Digest>),
}

/// The contents of a file added to the folder.
#[derive(Debug)]
pub enum Contents {
    /// Already hashed, for example while being copied.
    Hashed(Digest),
    /// Not hashed yet; the bytes can be read from this path when needed.
    Unhashed(PathBuf),
}

impl FolderContents {
    /// Lists the files directly in `dir` and their sizes, without reading them.
    ///
    /// A missing folder is empty. Hidden files, symlinks, and subdirectories
    /// are ignored.
    pub fn scan(dir: &Path) -> Result<Self> {
        let mut contents = Self {
            dir: dir.to_path_buf(),
            by_size: HashMap::new(),
            added_names: HashSet::new(),
        };
        for (path, size) in visible_files(dir)? {
            contents.group(size).unhashed.push(KnownFile {
                contents_at: path.clone(),
                path,
            });
        }
        Ok(contents)
    }

    /// The folder these contents describe.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Checks whether the file at `path`, last seen as `stamp`, is already here.
    ///
    /// The file is hashed only when the folder holds another file of its size,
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

    /// Whether `name` is unused, both on disk and by files added in this run.
    #[must_use]
    pub fn is_name_free(&self, name: &str) -> bool {
        !self.added_names.contains(name) && !self.dir.join(name).exists()
    }

    /// Records a file added to the folder as `name`, so later files are
    /// checked against it.
    pub fn add(&mut self, name: String, size_bytes: u64, contents: Contents) {
        let path = self.dir.join(&name);
        self.added_names.insert(name);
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

    fn write(dir: &Path, name: &str, contents: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, contents).unwrap();
        path
    }

    fn check(folder: &mut FolderContents, path: &Path) -> Check {
        folder.check(path, FileStamp::read(path).unwrap()).unwrap()
    }

    fn unhashed_count(folder: &FolderContents, size: u64) -> usize {
        folder.by_size[&size].unhashed.len()
    }

    #[test]
    fn missing_folder_is_empty() {
        let root = tempfile::tempdir().unwrap();
        let folder = FolderContents::scan(&root.path().join("2024/01")).unwrap();
        assert!(folder.by_size.is_empty());
    }

    #[test]
    fn ignores_hidden_files_and_subdirectories() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".sha256.json", "{}");
        fs::create_dir(dir.path().join("nested")).unwrap();

        let folder = FolderContents::scan(dir.path()).unwrap();

        assert!(folder.by_size.is_empty());
    }

    #[test]
    fn file_with_a_new_size_is_unique_without_hashing_anything() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.jpg", "existing");
        let source = tempfile::tempdir().unwrap();
        let incoming = write(source.path(), "b.jpg", "new");
        let mut folder = FolderContents::scan(dir.path()).unwrap();

        assert_eq!(check(&mut folder, &incoming), Check::Unique(None));
        assert_eq!(unhashed_count(&folder, 8), 1);
    }

    #[test]
    fn hashes_a_size_group_on_its_first_collision() {
        let dir = tempfile::tempdir().unwrap();
        let existing = write(dir.path(), "a.jpg", "same");
        write(dir.path(), "b.jpg", "longer");
        let source = tempfile::tempdir().unwrap();
        let duplicate = write(source.path(), "a.jpg", "same");
        let distinct = write(source.path(), "c.jpg", "diff");
        let mut folder = FolderContents::scan(dir.path()).unwrap();

        assert_eq!(check(&mut folder, &duplicate), Check::Duplicate(existing));
        assert_eq!(
            check(&mut folder, &distinct),
            Check::Unique(Some(Digest::of_bytes(b"diff")))
        );
        assert_eq!(unhashed_count(&folder, 4), 0);
        assert_eq!(unhashed_count(&folder, 6), 1);
    }

    #[test]
    fn reports_the_first_name_among_identical_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "b.jpg", "same");
        let first = write(dir.path(), "a.jpg", "same");
        let source = tempfile::tempdir().unwrap();
        let incoming = write(source.path(), "c.jpg", "same");
        let mut folder = FolderContents::scan(dir.path()).unwrap();

        assert_eq!(check(&mut folder, &incoming), Check::Duplicate(first));
    }

    #[test]
    fn reads_unhashed_additions_from_their_source() {
        let dir = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let reserved = write(source.path(), "a.jpg", "photo");
        let incoming = write(source.path(), "b.jpg", "photo");
        let mut folder = FolderContents::scan(dir.path()).unwrap();

        folder.add("a.jpg".to_owned(), 5, Contents::Unhashed(reserved));

        assert_eq!(
            check(&mut folder, &incoming),
            Check::Duplicate(dir.path().join("a.jpg"))
        );
    }

    #[test]
    fn keeps_files_unhashed_when_a_read_fails() {
        let dir = tempfile::tempdir().unwrap();
        let source = tempfile::tempdir().unwrap();
        let incoming = write(source.path(), "b.jpg", "photo");
        let mut folder = FolderContents::scan(dir.path()).unwrap();
        let missing = source.path().join("missing.jpg");
        folder.add("a.jpg".to_owned(), 5, Contents::Unhashed(missing));

        assert!(
            folder
                .check(&incoming, FileStamp::read(&incoming).unwrap())
                .is_err()
        );
        assert_eq!(unhashed_count(&folder, 5), 1);
    }

    #[test]
    fn names_are_taken_by_files_on_disk_and_additions() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".hidden.jpg", "on disk but never compared");
        let mut folder = FolderContents::scan(dir.path()).unwrap();
        folder.add(
            "added.jpg".to_owned(),
            1,
            Contents::Hashed(Digest::of_bytes(b"a")),
        );

        assert!(!folder.is_name_free(".hidden.jpg"));
        assert!(!folder.is_name_free("added.jpg"));
        assert!(folder.is_name_free("free.jpg"));
    }
}
