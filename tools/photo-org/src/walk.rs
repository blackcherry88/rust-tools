//! Walking a folder tree the way `organize` sees it.

use std::fs;
use std::path::Path;

use walkdir::{DirEntry, WalkDir};

use crate::media::is_hidden;

/// Every entry under `root`, sorted by name, skipping hidden files and
/// folders and the folder `skip` (compared by canonical path).
///
/// `root` itself is always visited, even if it is hidden or is `skip`.
/// Symlinks are reported but never followed.
pub(crate) fn visible_tree(
    root: &Path,
    skip: Option<&Path>,
) -> impl Iterator<Item = Result<DirEntry, walkdir::Error>> {
    let skip = skip.and_then(|dir| fs::canonicalize(dir).ok());
    WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(move |entry| {
            entry.depth() == 0
                || (!is_hidden(entry.file_name()) && !is_same_dir(entry, skip.as_deref()))
        })
}

fn is_same_dir(entry: &DirEntry, dir: Option<&Path>) -> bool {
    dir.is_some_and(|dir| {
        entry.file_type().is_dir() && fs::canonicalize(entry.path()).is_ok_and(|path| path == dir)
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn visible_files(root: &Path, skip: Option<&Path>) -> Vec<PathBuf> {
        visible_tree(root, skip)
            .map(Result::unwrap)
            .filter(|entry| entry.file_type().is_file())
            .map(|entry| entry.path().strip_prefix(root).unwrap().to_path_buf())
            .collect()
    }

    #[test]
    fn lists_files_in_name_order_skipping_hidden_entries_and_the_skipped_folder() {
        let root = tempfile::tempdir().unwrap();
        for relative in ["b.jpg", "a/x.jpg", ".hidden/y.jpg", ".z.jpg", "skip/w.jpg"] {
            let path = root.path().join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }

        let files = visible_files(root.path(), Some(&root.path().join("skip")));

        assert_eq!(files, [Path::new("a/x.jpg"), Path::new("b.jpg")]);
    }

    #[test]
    fn always_visits_the_root_even_when_it_is_the_skipped_folder() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("a.jpg"), "").unwrap();

        let files = visible_files(root.path(), Some(root.path()));

        assert_eq!(files, [Path::new("a.jpg")]);
    }
}
