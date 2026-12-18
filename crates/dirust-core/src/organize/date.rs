//! Effective date of a file (spec §7.3): EXIF or video creation time, then
//! filesystem birth time, then modification time. Media headers are read
//! through a byte budget, and a parser panic counts as "no metadata".

use std::io::{self, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::SystemTime;

use jiff::Timestamp;
use jiff::civil::{Date, date};
use jiff::tz::TimeZone;
use nom_exif::{EntryValue, ExifTag, MediaKind, MediaParser, MediaSource, TrackInfoTag};
use serde::Serialize;

use super::scan::ScannedFile;
use crate::classify::Category;

/// Where an effective date came from.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum DateSource {
    /// EXIF `DateTimeOriginal`.
    Exif,
    /// Video container creation time.
    Video,
    /// Filesystem birth time.
    Created,
    /// Filesystem modification time.
    Modified,
    /// Captured from the file name by a template rule.
    Name,
}

/// Most bytes the media parser may read from one file.
pub const MAX_METADATA_READ: u64 = 8 * 1024 * 1024;

/// A reader that fails once `limit` bytes have been read in total.
#[derive(Debug)]
pub struct BoundedReader<R> {
    inner: R,
    read: u64,
    limit: u64,
}

impl<R> BoundedReader<R> {
    /// Wrap `inner` with a total read budget of `limit` bytes.
    pub fn new(inner: R, limit: u64) -> BoundedReader<R> {
        BoundedReader {
            inner,
            read: 0,
            limit,
        }
    }
}

impl<R: Read> Read for BoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.limit.saturating_sub(self.read);
        if remaining == 0 && !buf.is_empty() {
            return Err(io::Error::other("metadata read limit reached"));
        }
        let cap = usize::try_from(remaining)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let n = self.inner.read(&mut buf[..cap])?;
        self.read += n as u64;
        Ok(n)
    }
}

impl<R: Seek> Seek for BoundedReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// The first candidate dated from 1970-01-01 up to `today + 1 day`.
pub fn pick_date(
    candidates: &[(Option<Date>, DateSource)],
    today: Date,
) -> Option<(Date, DateSource)> {
    let earliest = date(1970, 1, 1);
    let latest = today.tomorrow().unwrap_or(today);
    candidates.iter().find_map(|(d, source)| {
        d.filter(|d| *d >= earliest && *d <= latest)
            .map(|d| (d, *source))
    })
}

/// Effective date of `file` in time zone `tz`: the media date when valid,
/// else the earlier valid one of birth and modification time; `None` when
/// no source gives a valid date.
pub fn effective_date(
    file: &ScannedFile,
    category: Category,
    tz: &TimeZone,
    now: Timestamp,
) -> Option<(Date, DateSource)> {
    let today = now.to_zoned_datetime(tz.clone()).date();
    let civil = |t: io::Result<SystemTime>| {
        t.ok()
            .and_then(|t| Timestamp::try_from(t).ok())
            .map(|t| t.to_zoned_datetime(tz.clone()).date())
    };
    let media = match category {
        Category::Image => Some((exif_date(file), DateSource::Exif)),
        Category::Video => Some((video_date(file, tz), DateSource::Video)),
        _ => None,
    };
    if let Some(found) = media.and_then(|m| pick_date(&[m], today)) {
        return Some(found);
    }
    // Copies, unzips and backup restores keep the modification time but get
    // a new birth time, so the earlier valid one of the two is the file's
    // real date (ties go to birth time).
    let created = pick_date(&[(civil(file.meta.created()), DateSource::Created)], today);
    let modified = pick_date(
        &[(civil(file.meta.modified()), DateSource::Modified)],
        today,
    );
    match (created, modified) {
        (Some(c), Some(m)) => Some(if m.0 < c.0 { m } else { c }),
        (c, m) => c.or(m),
    }
}

fn open_source(file: &ScannedFile) -> Option<MediaSource<BoundedReader<std::fs::File>>> {
    let handle = std::fs::File::open(&file.path).ok()?;
    MediaSource::seekable(BoundedReader::new(handle, MAX_METADATA_READ)).ok()
}

/// Run a media parse, treating errors and panics alike as "no metadata".
fn guarded<T>(parse: impl FnOnce() -> Option<T>) -> Option<T> {
    catch_unwind(AssertUnwindSafe(parse)).ok().flatten()
}

/// The date part of an EXIF datetime as written (wall time, no zone).
fn exif_date(file: &ScannedFile) -> Option<Date> {
    guarded(|| {
        let source = open_source(file)?;
        if source.kind() != MediaKind::Image {
            return None;
        }
        let exif: nom_exif::Exif = MediaParser::new().parse_exif(source).ok()?.into();
        match exif.get(ExifTag::DateTimeOriginal)? {
            EntryValue::NaiveDateTime(dt) => leading_date(&dt.to_string()),
            EntryValue::DateTime(dt) => leading_date(&dt.to_string()),
            _ => None,
        }
    })
}

/// Video creation time (UTC) converted to `tz`.
fn video_date(file: &ScannedFile, tz: &TimeZone) -> Option<Date> {
    guarded(|| {
        let source = open_source(file)?;
        if source.kind() != MediaKind::Track {
            return None;
        }
        let track = MediaParser::new().parse_track(source).ok()?;
        let seconds = match track.get(TrackInfoTag::CreateDate)? {
            EntryValue::DateTime(dt) => dt.timestamp(),
            _ => return None,
        };
        let instant = Timestamp::from_second(seconds).ok()?;
        Some(instant.to_zoned_datetime(tz.clone()).date())
    })
}

/// `YYYY-MM-DD` at the start of a rendered datetime.
fn leading_date(text: &str) -> Option<Date> {
    text.get(..10)?.parse::<Date>().ok()
}
