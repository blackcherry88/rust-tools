//! Recognizing photo and video files.

use std::path::Path;

/// Lowercase extensions of still-image formats, including common camera RAW formats.
const PHOTO_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "heic", "heif", "avif", "webp", "gif", "tif", "tiff", "dng", "cr2",
    "cr3", "nef", "arw", "raf", "orf", "rw2",
];

/// Lowercase extensions of video formats.
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mov", "m4v", "3gp", "avi", "mkv", "mts", "m2ts"];

/// Returns whether `path` looks like a photo or video, judged by its extension.
#[must_use]
pub fn is_media(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    let extension = extension.to_ascii_lowercase();
    PHOTO_EXTENSIONS.contains(&extension.as_str()) || VIDEO_EXTENSIONS.contains(&extension.as_str())
}

/// Returns whether a file or directory name is hidden (dot-prefixed).
///
/// Hidden entries — `.DS_Store`, the signature file, in-progress copies — are
/// never organized or indexed.
#[must_use]
pub fn is_hidden(name: &std::ffi::OsStr) -> bool {
    name.as_encoded_bytes().first() == Some(&b'.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_photos_and_videos_case_insensitively() {
        for name in ["a.jpg", "b.JPEG", "c.HEIC", "d.Cr3", "e.mov", "f.MP4"] {
            assert!(is_media(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn rejects_other_files() {
        for name in ["notes.txt", "archive.zip", "no_extension", ".sha256"] {
            assert!(!is_media(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn detects_hidden_names() {
        assert!(is_hidden(".DS_Store".as_ref()));
        assert!(!is_hidden("IMG_0001.jpg".as_ref()));
    }
}
