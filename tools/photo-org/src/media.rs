//! Recognizing photo and video files, and choosing which of them to copy.

use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

/// Lowercase extensions of still-image formats, including common camera RAW formats.
const PHOTO_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "heic", "heif", "avif", "webp", "gif", "tif", "tiff", "dng", "crw",
    "cr2", "cr3", "nef", "arw", "raf", "orf", "rw2",
];

/// Lowercase extensions of video formats.
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mov", "m4v", "3gp", "avi", "mkv", "mts", "m2ts"];

/// A supported photo or video file extension, in lowercase and without the dot.
///
/// Every value is one of the supported extensions, so holding one proves the
/// extension is supported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MediaExtension(&'static str);

impl MediaExtension {
    /// Canon's RAW format before CR2, which keeps its metadata in CIFF rather than EXIF.
    pub const CANON_CRW: Self = Self("crw");

    /// Every supported extension: photos first, then videos.
    pub fn all() -> impl Iterator<Item = Self> {
        PHOTO_EXTENSIONS
            .iter()
            .chain(VIDEO_EXTENSIONS)
            .map(|&extension| Self(extension))
    }

    /// The extension of `path`, if it is a supported one (compared case-insensitively).
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        path.extension()?.to_str()?.parse().ok()
    }

    /// The extension in lowercase, without the dot.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.0
    }
}

impl FromStr for MediaExtension {
    type Err = UnsupportedExtension;

    /// Parses an extension such as `jpg`, `JPG` or `.jpg`.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let wanted = text.strip_prefix('.').unwrap_or(text);
        Self::all()
            .find(|extension| extension.0.eq_ignore_ascii_case(wanted))
            .ok_or_else(|| UnsupportedExtension(text.to_owned()))
    }
}

impl fmt::Display for MediaExtension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// An extension that is not a supported photo or video format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnsupportedExtension(String);

impl fmt::Display for UnsupportedExtension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let supported: Vec<&str> = MediaExtension::all().map(MediaExtension::as_str).collect();
        write!(
            f,
            "unsupported extension {:?}; supported: {}",
            self.0,
            supported.join(" ")
        )
    }
}

impl Error for UnsupportedExtension {}

/// Which media files a run copies.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MediaSelection {
    /// Every supported photo and video.
    #[default]
    All,
    /// Only files with one of these extensions.
    ///
    /// Matching is exact: selecting `jpg` does not select `jpeg`.
    Only(BTreeSet<MediaExtension>),
}

impl MediaSelection {
    /// Selects only `extensions`, or every media file if there are none.
    #[must_use]
    pub fn only(extensions: impl IntoIterator<Item = MediaExtension>) -> Self {
        let extensions: BTreeSet<_> = extensions.into_iter().collect();
        if extensions.is_empty() {
            Self::All
        } else {
            Self::Only(extensions)
        }
    }

    /// Returns whether `path` is a media file this selection copies, judged by its extension.
    #[must_use]
    pub fn selects(&self, path: &Path) -> bool {
        MediaExtension::of(path).is_some_and(|extension| match self {
            Self::All => true,
            Self::Only(extensions) => extensions.contains(&extension),
        })
    }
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

    fn extensions(names: &[&str]) -> Vec<MediaExtension> {
        names.iter().map(|name| name.parse().unwrap()).collect()
    }

    #[test]
    fn recognizes_photos_and_videos_case_insensitively() {
        for name in [
            "a.jpg", "b.JPEG", "c.HEIC", "d.Cr3", "e.mov", "f.MP4", "g.CRW",
        ] {
            assert!(MediaSelection::All.selects(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn rejects_other_files() {
        for name in ["notes.txt", "archive.zip", "no_extension", ".sha256"] {
            assert!(!MediaSelection::All.selects(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn parses_extensions_with_any_case_or_a_leading_dot() {
        assert_eq!(extensions(&["jpg", "JPG", ".Jpg"]), extensions(&["jpg"; 3]));
        assert_eq!(
            MediaExtension::of(Path::new("old.CRW")),
            Some(MediaExtension::CANON_CRW)
        );
    }

    #[test]
    fn refuses_unsupported_extensions() {
        for text in ["txt", "", ".", "jpg,gif"] {
            let error = text.parse::<MediaExtension>().unwrap_err();
            assert!(error.to_string().contains("supported: jpg jpeg"), "{error}");
        }
    }

    #[test]
    fn selects_only_the_listed_extensions_exactly() {
        let selection = MediaSelection::only(extensions(&["jpg", "gif"]));

        for name in ["a.jpg", "b.JPG", "c.gif"] {
            assert!(selection.selects(Path::new(name)), "{name}");
        }
        for name in ["d.jpeg", "e.png", "f.txt"] {
            assert!(!selection.selects(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn selecting_no_extensions_means_all_media() {
        assert_eq!(MediaSelection::only([]), MediaSelection::All);
    }

    #[test]
    fn detects_hidden_names() {
        assert!(is_hidden(".DS_Store".as_ref()));
        assert!(!is_hidden("IMG_0001.jpg".as_ref()));
    }
}
