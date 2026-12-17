#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, SystemTime};

use common::media::{MP4_EPOCH_OFFSET, jpeg_with_exif_date, mp4_with_creation};
use dirust_core::classify::Category;
use dirust_core::organize::date::{
    BoundedReader, DateSource, MAX_METADATA_READ, effective_date, pick_date,
};
use dirust_core::organize::scan::ScannedFile;
use dirust_core::plan::FileStamp;
use jiff::Timestamp;
use jiff::civil::{Date, date};
use jiff::tz::TimeZone;

fn scanned(path: &Path) -> ScannedFile {
    let meta = fs::symlink_metadata(path).unwrap();
    let stamp = FileStamp::from_metadata(&meta).unwrap();
    ScannedFile {
        path: path.to_path_buf(),
        meta,
        stamp,
    }
}

fn write_old(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    // 2001-09-09: far from any date the media carries.
    let when = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

fn eff(path: &Path, category: Category) -> Option<(Date, DateSource)> {
    effective_date(&scanned(path), category, &TimeZone::UTC, Timestamp::now())
}

#[test]
fn exif_date_wins_for_images() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.jpg");
    write_old(&path, &jpeg_with_exif_date("2019:07:14 10:00:00"));
    assert_eq!(
        eff(&path, Category::Image),
        Some((date(2019, 7, 14), DateSource::Exif))
    );
}

#[test]
fn video_creation_time_is_used() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.mp4");
    // 2021-05-01T12:00:00Z
    let unix = 1_619_870_400u32;
    write_old(&path, &mp4_with_creation(unix + MP4_EPOCH_OFFSET));
    assert_eq!(
        eff(&path, Category::Video),
        Some((date(2021, 5, 1), DateSource::Video))
    );
}

#[test]
fn zero_video_creation_falls_through() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.mp4");
    write_old(&path, &mp4_with_creation(0));
    let (_, source) = eff(&path, Category::Video).unwrap();
    assert_ne!(source, DateSource::Video);
}

#[test]
fn absurd_exif_falls_through() {
    let dir = tempfile::tempdir().unwrap();
    for dt in ["9999:01:01 00:00:00", "0000:00:00 00:00:00"] {
        let path = dir.path().join("a.jpg");
        write_old(&path, &jpeg_with_exif_date(dt));
        let (_, source) = eff(&path, Category::Image).unwrap();
        assert_ne!(source, DateSource::Exif, "{dt}");
    }
}

#[test]
fn truncated_or_garbage_media_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let full = jpeg_with_exif_date("2019:07:14 10:00:00");
    let cases: [(&str, Vec<u8>); 2] = [
        ("t.jpg", full[..20].to_vec()),
        ("g.jpg", vec![0xFF; 1 << 20]),
    ];
    for (name, bytes) in cases {
        let path = dir.path().join(name);
        write_old(&path, &bytes);
        let (_, source) = eff(&path, Category::Image).unwrap();
        assert!(
            matches!(source, DateSource::Created | DateSource::Modified),
            "{name}: {source:?}"
        );
    }
}

#[test]
fn documents_use_the_earlier_filesystem_time() {
    // A restored or copied file keeps its old mtime but gets a new birth
    // time: the earlier of the two is the file's real date.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.pdf");
    write_old(&path, b"%PDF-1.4");
    let (day, source) = eff(&path, Category::Document).unwrap();
    assert_eq!(day, date(2001, 9, 9));
    // macOS pulls the birth time back to an earlier mtime, so there the tie
    // goes to birth time; elsewhere the mtime wins.
    if cfg!(target_os = "macos") {
        assert!(matches!(source, DateSource::Created | DateSource::Modified));
    } else {
        assert_eq!(source, DateSource::Modified);
    }
}

#[test]
fn birth_time_wins_when_it_is_earlier() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("b.pdf");
    fs::write(&path, b"%PDF-1.4").unwrap();
    let meta = fs::metadata(&path).unwrap();
    let Ok(created) = meta.created() else {
        return; // no birth time on this filesystem
    };
    // mtime in the future-but-valid window is later than birth time.
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(created + Duration::from_secs(3600 * 20))
        .unwrap();
    let (_, source) = eff(&path, Category::Document).unwrap();
    assert_eq!(source, DateSource::Created);
}

#[test]
fn pick_date_validity_table() {
    let today = date(2026, 12, 16);
    assert_eq!(
        pick_date(
            &[
                (Some(date(1969, 12, 31)), DateSource::Exif),
                (Some(date(2020, 1, 1)), DateSource::Created)
            ],
            today
        ),
        Some((date(2020, 1, 1), DateSource::Created))
    );
    assert_eq!(
        pick_date(
            &[
                (Some(date(2026, 12, 18)), DateSource::Created),
                (None, DateSource::Modified)
            ],
            today
        ),
        None
    );
    assert_eq!(
        pick_date(&[(Some(date(2026, 12, 17)), DateSource::Modified)], today),
        Some((date(2026, 12, 17), DateSource::Modified))
    );
    assert_eq!(
        pick_date(&[(Some(date(1970, 1, 1)), DateSource::Video)], today),
        Some((date(1970, 1, 1), DateSource::Video))
    );
}

#[test]
fn date_sources_are_ordered() {
    assert!(DateSource::Exif < DateSource::Video);
    assert!(DateSource::Created < DateSource::Modified);
    assert_eq!(
        serde_json::to_value(DateSource::Created).unwrap(),
        serde_json::json!("created")
    );
}

#[test]
fn bounded_reader_stops_past_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.bin");
    let len = MAX_METADATA_READ + 4096;
    fs::File::create(&path).unwrap().set_len(len).unwrap();
    let mut reader = BoundedReader::new(fs::File::open(&path).unwrap(), MAX_METADATA_READ);
    let mut buf = vec![0u8; usize::try_from(MAX_METADATA_READ + 1).unwrap()];
    assert!(reader.read_exact(&mut buf).is_err());
    let mut small = BoundedReader::new(fs::File::open(&path).unwrap(), MAX_METADATA_READ);
    let mut ok = vec![0u8; 1024];
    assert!(small.read_exact(&mut ok).is_ok());
}
