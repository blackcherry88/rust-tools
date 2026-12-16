//! The `index` command: create or refresh the signature file of every folder in a tree.

use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use walkdir::WalkDir;

use crate::folder_index::{FolderIndex, ReconcileStats};
use crate::media::is_hidden;

/// How to treat signature files that already exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Hash new and changed files and drop entries for deleted files.
    Update,
    /// Ignore existing entries and rehash every file.
    Rebuild,
}

/// Something that happened while indexing, reported as it happens.
#[derive(Debug)]
pub enum Event {
    /// A folder's signatures were reconciled, in memory only during a preview.
    Indexed {
        dir: PathBuf,
        files: usize,
        stats: ReconcileStats,
    },
    /// A folder could not be indexed; indexing continued with the others.
    Failed { path: PathBuf, error: anyhow::Error },
}

/// Totals for a whole run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub folders: usize,
    pub failed: usize,
}

/// Creates or refreshes the signature file of `root` and of every visible
/// folder below it that contains files.
pub fn reindex(root: &Path, mode: Mode, on_event: impl FnMut(Event)) -> Result<Summary> {
    run(root, mode, false, on_event)
}

/// Performs the same scans and hashes as [`reindex`] without writing any files.
pub fn preview(root: &Path, mode: Mode, on_event: impl FnMut(Event)) -> Result<Summary> {
    run(root, mode, true, on_event)
}

fn run(root: &Path, mode: Mode, dry_run: bool, mut on_event: impl FnMut(Event)) -> Result<Summary> {
    ensure!(root.is_dir(), "{} is not a directory", root.display());

    let mut summary = Summary::default();
    let folders = WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|entry| entry.depth() == 0 || !is_hidden(entry.file_name()));

    for folder in folders {
        let event = match folder {
            Ok(folder) if folder.file_type().is_dir() => {
                match index_folder(folder.path(), mode, dry_run) {
                    Ok(Some(event)) => event,
                    Ok(None) => continue,
                    Err(error) => Event::Failed {
                        path: folder.into_path(),
                        error,
                    },
                }
            }
            Ok(_) => continue,
            Err(error) => {
                let path = error.path().unwrap_or(root).to_path_buf();
                Event::Failed {
                    path,
                    error: error.into(),
                }
            }
        };
        match event {
            Event::Indexed { .. } => summary.folders += 1,
            Event::Failed { .. } => summary.failed += 1,
        }
        on_event(event);
    }
    Ok(summary)
}

/// Skips empty folders unless their index needs to be updated.
fn index_folder(dir: &Path, mode: Mode, dry_run: bool) -> Result<Option<Event>> {
    let (mut index, stats) = match mode {
        Mode::Update => FolderIndex::open(dir)?,
        Mode::Rebuild => FolderIndex::rebuild(dir)?,
    };
    if index.is_empty() && !index.needs_save() {
        return Ok(None);
    }
    if !dry_run {
        index.save()?;
    }

    Ok(Some(Event::Indexed {
        dir: dir.to_path_buf(),
        files: index.len(),
        stats,
    }))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::folder_index::INDEX_FILE_NAME;

    #[test]
    fn indexes_every_folder_with_files() {
        let root = tempfile::tempdir().unwrap();
        let year = root.path().join("2024");
        for month in ["01", "02"] {
            let dir = year.join(month);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("a.jpg"), month).unwrap();
        }
        fs::create_dir(root.path().join("empty")).unwrap();

        let summary = reindex(root.path(), Mode::Update, |_| {}).unwrap();

        assert_eq!(
            summary,
            Summary {
                folders: 2,
                failed: 0
            }
        );
        assert!(year.join("01").join(INDEX_FILE_NAME).exists());
        assert!(year.join("02").join(INDEX_FILE_NAME).exists());
        assert!(!year.join(INDEX_FILE_NAME).exists());
        assert!(!root.path().join("empty").join(INDEX_FILE_NAME).exists());
        assert!(!root.path().join(INDEX_FILE_NAME).exists());
    }

    #[test]
    fn update_hashes_only_new_files() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("a.jpg"), "a").unwrap();
        reindex(root.path(), Mode::Update, |_| {}).unwrap();
        fs::write(root.path().join("b.jpg"), "b").unwrap();

        let mut hashed = Vec::new();
        reindex(root.path(), Mode::Update, |event| {
            if let Event::Indexed { stats, .. } = event {
                hashed.push(stats.hashed);
            }
        })
        .unwrap();

        assert_eq!(hashed, [1]);
    }

    #[test]
    fn preview_reports_changes_without_creating_or_replacing_indexes() {
        let root = tempfile::tempdir().unwrap();
        let index = root.path().join(INDEX_FILE_NAME);
        let photo = root.path().join("a.jpg");
        fs::write(&photo, "original").unwrap();

        let mut hashed = Vec::new();
        let mut record = |event| {
            if let Event::Indexed { stats, .. } = event {
                hashed.push(stats.hashed);
            }
        };
        preview(root.path(), Mode::Update, &mut record).unwrap();
        assert!(!index.exists());

        reindex(root.path(), Mode::Update, |_| {}).unwrap();
        let original = fs::read(&index).unwrap();
        fs::write(photo, "edited").unwrap();
        preview(root.path(), Mode::Update, &mut record).unwrap();
        assert_eq!(fs::read(index).unwrap(), original);
        assert_eq!(hashed, [1, 1]);
    }

    #[test]
    fn previews_rebuilding_a_stale_index_in_an_empty_folder() {
        let root = tempfile::tempdir().unwrap();
        let index = root.path().join(INDEX_FILE_NAME);
        fs::write(&index, "invalid").unwrap();

        let summary = preview(root.path(), Mode::Rebuild, |_| {}).unwrap();

        assert_eq!(summary.folders, 1);
        assert_eq!(fs::read_to_string(index).unwrap(), "invalid");
    }

    #[test]
    fn rebuild_rehashes_everything() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("a.jpg"), "a").unwrap();
        fs::write(root.path().join("b.jpg"), "b").unwrap();
        reindex(root.path(), Mode::Update, |_| {}).unwrap();

        let mut hashed = Vec::new();
        reindex(root.path(), Mode::Rebuild, |event| {
            if let Event::Indexed { stats, .. } = event {
                hashed.push(stats.hashed);
            }
        })
        .unwrap();

        assert_eq!(hashed, [2]);
    }
}
