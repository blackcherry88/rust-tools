//! Working out the day a photo or video was taken.
//!
//! Folder dates must not depend on the computer the tool runs on, so every
//! timestamp that pins down an instant is converted to one configured time
//! zone rather than the machine's local zone.
//!
//! This only decides the folder. A copied file's own timestamps are carried
//! over unchanged by `file_times`; file-system times are merely read here as
//! the last-resort fallback for files with no embedded date.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader};
use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context, Result};
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use chrono_tz::Tz;
use nom_exif::{
    EntryValue, Exif, ExifDateTime, ExifTag, MediaKind, MediaParser, MediaSource, TrackInfoTag,
};

use crate::ciff;
use crate::media::MediaExtension;

/// The time zone folder dates are computed in unless the user picks another.
pub const DEFAULT_TIME_ZONE: Tz = chrono_tz::America::Los_Angeles;

/// The calendar day a file was captured, and where that knowledge came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureDate {
    pub date: NaiveDate,
    pub source: DateSource,
}

impl CaptureDate {
    /// The relative destination path for this date, e.g. `2024/07`.
    #[must_use]
    pub fn folder_name(&self) -> String {
        self.date.format("%Y/%m").to_string()
    }
}

/// Where a [`CaptureDate`] was read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateSource {
    /// EXIF, CIFF (Canon CRW) or video container metadata embedded in the file.
    Embedded,
    /// The file system's creation (birth) time.
    FileCreated,
    /// The file system's last-modified time.
    FileModified,
}

impl fmt::Display for DateSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Embedded => "metadata",
            Self::FileCreated => "file created time",
            Self::FileModified => "file modified time",
        })
    }
}

/// Reads capture dates, reusing one metadata parser (and its buffer) across files.
pub struct DateReader {
    parser: MediaParser,
    time_zone: Tz,
}

impl DateReader {
    /// A reader that computes calendar days in `time_zone`.
    #[must_use]
    pub fn new(time_zone: Tz) -> Self {
        Self {
            parser: MediaParser::new(),
            time_zone,
        }
    }

    /// Returns the day `path` was captured.
    ///
    /// Prefers metadata embedded in the file. Falls back to the earliest
    /// available filesystem creation or modification time.
    pub fn read(&mut self, path: &Path) -> Result<CaptureDate> {
        if let Some(date) = self.embedded_date(path) {
            return Ok(CaptureDate {
                date,
                source: DateSource::Embedded,
            });
        }
        file_system_date(path, self.time_zone)
    }

    /// The capture date recorded inside the file, if any can be found.
    ///
    /// Unreadable or unsupported files simply have no embedded date; the caller
    /// falls back to file-system times.
    fn embedded_date(&mut self, path: &Path) -> Option<NaiveDate> {
        let time = if MediaExtension::of(path) == Some(MediaExtension::CANON_CRW) {
            canon_crw_time(path)
        } else {
            self.exif_or_track_time(path)
        }?;
        Some(time.date())
    }

    /// The capture time in a file's EXIF data, or in its video container.
    fn exif_or_track_time(&mut self, path: &Path) -> Option<NaiveDateTime> {
        let zone = self.time_zone;
        let source = MediaSource::open(path).ok()?;
        match source.kind() {
            MediaKind::Image => {
                let exif: Exif = self.parser.parse_exif(source).ok()?.into();
                [ExifTag::DateTimeOriginal, ExifTag::CreateDate]
                    .into_iter()
                    .find_map(|tag| exif.get(tag).and_then(|value| wall_clock(value, zone)))
            }
            MediaKind::Track => {
                let track = self.parser.parse_track(source).ok()?;
                track
                    .get(TrackInfoTag::CreateDate)
                    .and_then(|value| wall_clock(value, zone))
            }
        }
    }
}

/// The capture time in a Canon CRW file's CIFF metadata, which EXIF readers cannot parse.
///
/// Like a naive EXIF time, it is the camera's clock reading and is used as is.
fn canon_crw_time(path: &Path) -> Option<NaiveDateTime> {
    let file = BufReader::new(File::open(path).ok()?);
    ciff::captured_time(file)
        .ok()?
        .filter(|time| !is_placeholder(*time))
}

/// The wall-clock time a metadata timestamp corresponds to in `zone`.
///
/// - Timestamps that pin down an instant — with a UTC offset (Apple's
///   `QuickTime` creation date, EXIF with `OffsetTimeOriginal`) or in UTC (the
///   MP4 `mvhd` box) — are converted to `zone`.
/// - Naive EXIF times are only a reading of the camera's clock, with no zone to
///   convert from, so they are used as is.
fn wall_clock(value: &EntryValue, zone: Tz) -> Option<NaiveDateTime> {
    let time = value.as_datetime()?;
    if is_placeholder(time.into_naive()) {
        return None;
    }
    Some(match time {
        ExifDateTime::Naive(naive) => naive,
        ExifDateTime::Aware(aware) => aware.with_timezone(&zone).naive_local(),
    })
}

/// Unix timestamps of the zero values encoders write when no time was set.
const PLACEHOLDER_TIMESTAMPS: [i64; 2] = [
    -2_082_844_800, // 1904-01-01, the `QuickTime` epoch
    0,              // 1970-01-01, the Unix epoch
];

fn is_placeholder(time: NaiveDateTime) -> bool {
    PLACEHOLDER_TIMESTAMPS.contains(&time.and_utc().timestamp())
}

/// The earliest available filesystem timestamp as a calendar day in `zone`.
fn file_system_date(path: &Path, zone: Tz) -> Result<CaptureDate> {
    let metadata =
        fs::metadata(path).with_context(|| format!("reading metadata of {}", path.display()))?;
    let (time, source) = earliest_file_time(metadata.created().ok(), metadata.modified())
        .with_context(|| format!("reading modified time of {}", path.display()))?;
    Ok(CaptureDate {
        date: date_in(time, zone),
        source,
    })
}

fn earliest_file_time(
    created: Option<SystemTime>,
    modified: io::Result<SystemTime>,
) -> io::Result<(SystemTime, DateSource)> {
    match (created, modified) {
        (Some(created), Ok(modified)) if modified < created => {
            Ok((modified, DateSource::FileModified))
        }
        (Some(created), _) => Ok((created, DateSource::FileCreated)),
        (None, modified) => modified.map(|time| (time, DateSource::FileModified)),
    }
}

fn date_in(time: SystemTime, zone: Tz) -> NaiveDate {
    DateTime::<Utc>::from(time)
        .with_timezone(&zone)
        .date_naive()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono_tz::{Asia, Europe};

    use super::*;

    fn naive(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    fn aware(rfc3339: &str) -> EntryValue {
        EntryValue::DateTime(DateTime::parse_from_rfc3339(rfc3339).unwrap())
    }

    #[test]
    fn nests_the_zero_padded_month_under_the_year() {
        let date = CaptureDate {
            date: NaiveDate::from_ymd_opt(2024, 7, 3).unwrap(),
            source: DateSource::Embedded,
        };
        assert_eq!(date.folder_name(), "2024/07");
    }

    #[test]
    fn keeps_naive_exif_time_in_any_zone() {
        let value = EntryValue::NaiveDateTime(naive("2024-07-03 23:30:00"));
        for zone in [DEFAULT_TIME_ZONE, Asia::Tokyo] {
            assert_eq!(wall_clock(&value, zone), Some(naive("2024-07-03 23:30:00")));
        }
    }

    #[test]
    fn converts_utc_timestamps_to_the_zone() {
        let value = aware("2024-07-03T05:00:00Z");
        assert_eq!(
            wall_clock(&value, DEFAULT_TIME_ZONE),
            Some(naive("2024-07-02 22:00:00"))
        );
        assert_eq!(
            wall_clock(&value, Asia::Tokyo),
            Some(naive("2024-07-03 14:00:00"))
        );
    }

    #[test]
    fn converts_offset_timestamps_to_the_zone() {
        let shot_in_tokyo = aware("2024-07-03T08:00:00+09:00");
        assert_eq!(
            wall_clock(&shot_in_tokyo, DEFAULT_TIME_ZONE),
            Some(naive("2024-07-02 16:00:00"))
        );
    }

    #[test]
    fn follows_daylight_saving_time() {
        let winter = aware("2024-01-15T07:30:00Z"); // PST, UTC-8
        let summer = aware("2024-07-15T07:30:00Z"); // PDT, UTC-7
        assert_eq!(
            wall_clock(&winter, DEFAULT_TIME_ZONE),
            Some(naive("2024-01-14 23:30:00"))
        );
        assert_eq!(
            wall_clock(&summer, DEFAULT_TIME_ZONE),
            Some(naive("2024-07-15 00:30:00"))
        );
    }

    #[test]
    fn ignores_placeholder_timestamps() {
        assert_eq!(
            wall_clock(&aware("1904-01-01T00:00:00Z"), DEFAULT_TIME_ZONE),
            None
        );
        let unix_epoch = EntryValue::NaiveDateTime(naive("1970-01-01 00:00:00"));
        assert_eq!(wall_clock(&unix_epoch, DEFAULT_TIME_ZONE), None);
    }

    #[test]
    fn ignores_non_time_values() {
        assert_eq!(
            wall_clock(&EntryValue::Text("hello".into()), DEFAULT_TIME_ZONE),
            None
        );
    }

    #[test]
    fn dates_file_system_times_in_the_zone() {
        // 2024-07-03 05:00 UTC: still July 2 in Pacific time, July 3 in London.
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_719_982_800);
        assert_eq!(
            date_in(time, DEFAULT_TIME_ZONE),
            NaiveDate::from_ymd_opt(2024, 7, 2).unwrap()
        );
        assert_eq!(
            date_in(time, Europe::London),
            NaiveDate::from_ymd_opt(2024, 7, 3).unwrap()
        );
    }

    #[test]
    fn picks_the_earlier_file_time_with_creation_winning_ties() {
        let earlier = SystemTime::UNIX_EPOCH;
        let later = earlier + Duration::from_secs(1);

        for (created, modified, source) in [
            (later, earlier, DateSource::FileModified),
            (earlier, later, DateSource::FileCreated),
            (earlier, earlier, DateSource::FileCreated),
        ] {
            assert_eq!(
                earliest_file_time(Some(created), Ok(modified)).unwrap(),
                (earlier, source)
            );
        }
    }

    #[test]
    fn uses_the_available_file_time_when_one_is_missing() {
        let time = SystemTime::UNIX_EPOCH;
        assert_eq!(
            earliest_file_time(None, Ok(time)).unwrap(),
            (time, DateSource::FileModified)
        );
        assert_eq!(
            earliest_file_time(Some(time), Err(io::ErrorKind::Unsupported.into())).unwrap(),
            (time, DateSource::FileCreated)
        );
    }

    #[test]
    fn reads_the_capture_date_of_a_canon_crw_file() {
        const MAY_10_2003_NOON: u32 = 1_052_568_000;
        let file = tempfile::Builder::new().suffix(".CRW").tempfile().unwrap();
        std::fs::write(
            file.path(),
            crate::ciff::test_files::crw_captured_at(MAY_10_2003_NOON),
        )
        .unwrap();

        // The camera clock has no zone, so the zone must not shift the day.
        let date = DateReader::new(Asia::Tokyo).read(file.path()).unwrap();

        assert_eq!(date.source, DateSource::Embedded);
        assert_eq!(date.date, NaiveDate::from_ymd_opt(2003, 5, 10).unwrap());
    }

    #[test]
    fn falls_back_to_file_system_time_for_a_crw_without_a_capture_time() {
        let file = tempfile::Builder::new().suffix(".crw").tempfile().unwrap();
        std::fs::write(file.path(), crate::ciff::test_files::crw_captured_at(0)).unwrap();

        let date = DateReader::new(DEFAULT_TIME_ZONE)
            .read(file.path())
            .unwrap();

        assert_ne!(date.source, DateSource::Embedded);
    }

    #[test]
    fn falls_back_to_file_system_time_without_metadata() {
        let file = tempfile::Builder::new().suffix(".jpg").tempfile().unwrap();
        std::fs::write(file.path(), b"not really a jpeg").unwrap();

        let date = DateReader::new(DEFAULT_TIME_ZONE)
            .read(file.path())
            .unwrap();

        assert_ne!(date.source, DateSource::Embedded);
        assert_eq!(date.date, date_in(SystemTime::now(), DEFAULT_TIME_ZONE));
    }
}
