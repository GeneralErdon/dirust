#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Auditor (M2 Task 12): hostile media headers.
//!
//! EXIF with huge IFD counts, recursive IFD offsets and 2 GB declared
//! lengths; MP4/HEIC boxes with size 0, size 1 (64-bit sizes), sizes
//! smaller than their header and multi-GB declared sizes; lying dates;
//! Matroska with unknown sizes. Each must finish in bounded time and reads,
//! fall back to a filesystem date, and never panic.

mod common;

use std::fs;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use common::media::{MP4_EPOCH_OFFSET, jpeg_with_exif_date, mp4_with_creation};
use common::touch_old;
use dirust_core::classify::{Category, category_of};
use dirust_core::organize::date::{DateSource, MAX_METADATA_READ, effective_date};
use dirust_core::organize::scan::ScannedFile;
use dirust_core::plan::FileStamp;
use jiff::Timestamp;
use jiff::tz::TimeZone;

// ---------------------------------------------------------------- builders

fn be32(v: u32) -> [u8; 4] {
    v.to_be_bytes()
}

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = be32(u32::try_from(payload.len() + 8).unwrap()).to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn ftyp(brand: &[u8; 4]) -> Vec<u8> {
    let mut p = brand.to_vec();
    p.extend_from_slice(&be32(0x200));
    p.extend_from_slice(brand);
    p.extend_from_slice(b"mp41");
    mp4_box(b"ftyp", &p)
}

/// A box header with an explicit 32-bit size (may lie).
fn raw_box(size: u32, kind: &[u8; 4]) -> Vec<u8> {
    let mut out = be32(size).to_vec();
    out.extend_from_slice(kind);
    out
}

/// A box header with size 1 and a 64-bit largesize.
fn large_box(largesize: u64, kind: &[u8; 4]) -> Vec<u8> {
    let mut out = be32(1).to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(&largesize.to_be_bytes());
    out
}

fn jpeg_with_tiff(tiff: &[u8]) -> Vec<u8> {
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(tiff);
    app1.truncate(65_000);
    let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
    out.extend_from_slice(&u16::try_from(app1.len() + 2).unwrap().to_be_bytes());
    out.extend_from_slice(&app1);
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

fn le16(v: u16) -> [u8; 2] {
    v.to_le_bytes()
}
fn le32(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}

fn ifd_entry(tag: u16, typ: u16, count: u32, value: u32) -> Vec<u8> {
    let mut e = le16(tag).to_vec();
    e.extend_from_slice(&le16(typ));
    e.extend_from_slice(&le32(count));
    e.extend_from_slice(&le32(value));
    e
}

/// TIFF header + IFD0 at 8 with `entries`, then `next` as next-IFD offset.
fn tiff(count: u16, entries: &[Vec<u8>], next: u32) -> Vec<u8> {
    let mut t = b"II\x2a\x00".to_vec();
    t.extend_from_slice(&le32(8));
    t.extend_from_slice(&le16(count));
    for e in entries {
        t.extend_from_slice(e);
    }
    t.extend_from_slice(&le32(next));
    t
}

/// Every hostile file: (name, bytes, sparse size to extend to).
fn hostile_files() -> Vec<(&'static str, Vec<u8>, Option<u64>)> {
    let mut files: Vec<(&'static str, Vec<u8>, Option<u64>)> = Vec::new();

    // EXIF: IFD count 0xFFFF with almost no entries behind it.
    files.push((
        "huge_count.jpg",
        jpeg_with_tiff(&tiff(0xFFFF, &[], 0)),
        None,
    ));
    // EXIF: 0xFFFF entries that all point the Exif IFD back at IFD0.
    let loops: Vec<Vec<u8>> = (0..5000).map(|_| ifd_entry(0x8769, 4, 1, 8)).collect();
    files.push((
        "many_loops.jpg",
        jpeg_with_tiff(&tiff(0xFFFF, &loops, 8)),
        None,
    ));
    // EXIF: IFD0 next-IFD points at itself; ExifIFD points at IFD0.
    files.push((
        "cycle.jpg",
        jpeg_with_tiff(&tiff(1, &[ifd_entry(0x8769, 4, 1, 8)], 8)),
        None,
    ));
    // EXIF: ExifIFD -> 26, whose next-IFD -> 8 (two-node cycle).
    let mut two = tiff(1, &[ifd_entry(0x8769, 4, 1, 26)], 26);
    two.extend_from_slice(&le16(1));
    two.extend_from_slice(&ifd_entry(0x8769, 4, 1, 8));
    two.extend_from_slice(&le32(8));
    files.push(("cycle2.jpg", jpeg_with_tiff(&two), None));
    // EXIF: DateTimeOriginal declares 2 GB of ASCII.
    let mut big = tiff(1, &[ifd_entry(0x8769, 4, 1, 26)], 0);
    big.extend_from_slice(&le16(1));
    big.extend_from_slice(&ifd_entry(0x9003, 2, 0x7FFF_FFFF, 44));
    big.extend_from_slice(&le32(0));
    big.extend_from_slice(b"2024:03:09 10:00:00\0");
    files.push(("two_gb_ascii.jpg", jpeg_with_tiff(&big), None));
    // EXIF: an entry of type LONG with count 0xFFFFFFFF (16 GB of data).
    files.push((
        "long_count.jpg",
        jpeg_with_tiff(&tiff(1, &[ifd_entry(0x0111, 4, 0xFFFF_FFFF, 8)], 0)),
        None,
    ));
    // Raw TIFF whose IFD0 offset is near 4 GB.
    let mut far = b"II\x2a\x00".to_vec();
    far.extend_from_slice(&le32(0xFFFF_FFF0));
    files.push(("far_ifd.tif", far, None));
    // Raw TIFF, 2 GB ASCII value, in a 3 GB sparse file.
    files.push(("sparse_big.tif", big.clone(), Some(3 << 30)));
    // JPEG APP1 declaring 64 KB with a 10-byte body.
    files.push((
        "short_app1.jpg",
        vec![
            0xFF, 0xD8, 0xFF, 0xE1, 0xFF, 0xFF, b'E', b'x', b'i', b'f', 0, 0,
        ],
        None,
    ));
    // JPEG: endless 0xFF fill bytes.
    let mut fill = vec![0xFF, 0xD8];
    fill.extend(std::iter::repeat_n(0xFF, 1 << 20));
    files.push(("ff_fill.jpg", fill, None));
    // JPEG: 3 GB sparse file of zeros after SOI.
    files.push((
        "sparse.jpg",
        vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10],
        Some(3 << 30),
    ));
    // PNG with an eXIf chunk of 2 GB.
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend_from_slice(&be32(0x7FFF_FFFF));
    png.extend_from_slice(b"eXIf");
    png.extend_from_slice(&[0; 16]);
    files.push(("big_exif.png", png, None));

    // MP4: box with size 0 (extends to EOF) as the first box.
    let mut zero = ftyp(b"isom");
    zero.extend_from_slice(&raw_box(0, b"moov"));
    zero.extend_from_slice(&[0; 64]);
    files.push(("size0.mp4", zero, None));
    // MP4: size 1 with largesize 2^63.
    let mut huge = ftyp(b"isom");
    huge.extend_from_slice(&large_box(1 << 63, b"mdat"));
    huge.extend_from_slice(&mp4_with_creation(MP4_EPOCH_OFFSET + 1_700_000_000));
    files.push(("large_2_63.mp4", huge, None));
    // MP4: size 1 with largesize u64::MAX.
    let mut max = ftyp(b"isom");
    max.extend_from_slice(&large_box(u64::MAX, b"moov"));
    files.push(("large_max.mp4", max, None));
    // MP4: size 1 with largesize 0 and 8 and 15 (smaller than the header).
    for (name, size) in [
        ("large_0.mp4", 0u64),
        ("large_8.mp4", 8),
        ("large_15.mp4", 15),
    ] {
        let mut b = ftyp(b"isom");
        for _ in 0..1000 {
            b.extend_from_slice(&large_box(size, b"free"));
        }
        files.push((name, b, None));
    }
    // MP4: boxes with 32-bit sizes 1..7 (smaller than a header).
    for (name, size) in [("size4.mp4", 4u32), ("size7.mp4", 7), ("size8.mp4", 8)] {
        let mut b = ftyp(b"isom");
        for _ in 0..10_000 {
            b.extend_from_slice(&raw_box(size, b"free"));
        }
        files.push((name, b, None));
    }
    // MP4: moov claims 3 GB inside a small file; mvhd claims more than moov.
    let mut lie = ftyp(b"isom");
    lie.extend_from_slice(&raw_box(0xC000_0000, b"moov"));
    lie.extend_from_slice(&raw_box(0xFFFF_FFFF, b"mvhd"));
    lie.extend_from_slice(&[0; 32]);
    files.push(("moov_lies.mp4", lie, None));
    // MP4: 3 GB sparse file, mdat with size 0 first, moov never found.
    let mut sparse = ftyp(b"isom");
    sparse.extend_from_slice(&raw_box(0, b"mdat"));
    files.push(("sparse.mp4", sparse, Some(3 << 30)));
    // MP4: deeply nested moov/trak/moov/trak… boxes.
    let mut nested = Vec::new();
    for _ in 0..2000 {
        let mut outer = raw_box(0, b"trak");
        outer.extend_from_slice(&nested);
        let len = u32::try_from(outer.len()).unwrap();
        outer[..4].copy_from_slice(&be32(len));
        nested = outer;
    }
    let mut deep = ftyp(b"isom");
    deep.extend_from_slice(&mp4_box(b"moov", &nested));
    files.push(("deep.mp4", deep, None));
    // HEIC (image via ISOBMFF): meta box with size 1 / largesize 2^62, and
    // an iloc item extent pointing at 2^62.
    let mut heic = ftyp(b"heic");
    heic.extend_from_slice(&large_box(1 << 62, b"meta"));
    heic.extend_from_slice(&[0; 64]);
    files.push(("big_meta.heic", heic, None));
    let mut heic0 = ftyp(b"heic");
    heic0.extend_from_slice(&raw_box(0, b"meta"));
    heic0.extend_from_slice(&[0; 4]);
    heic0.extend_from_slice(&raw_box(0, b"iloc"));
    heic0.extend_from_slice(&[0xFF; 64]);
    files.push(("zero_meta.heic", heic0, None));

    // Matroska: EBML header and Segment of unknown size, nothing inside.
    let mut mkv = vec![
        0x1A, 0x45, 0xDF, 0xA3, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ];
    mkv.extend_from_slice(&[
        0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);
    mkv.extend_from_slice(&[
        0x15, 0x49, 0xA9, 0x66, 0x01, 0x7F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);
    files.push(("unknown.mkv", mkv, None));
    // Matroska: element sizes of 2^56-2 everywhere.
    let mut mkv2 = vec![
        0x1A, 0x45, 0xDF, 0xA3, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE,
    ];
    mkv2.extend_from_slice(&[0x42, 0x82, 0x88]);
    mkv2.extend_from_slice(b"matroska");
    files.push(("huge.mkv", mkv2, None));
    // Empty and one-byte files.
    files.push(("empty.jpg", Vec::new(), None));
    files.push(("one.mp4", vec![0], None));
    files
}

// ---------------------------------------------------------------- harness

fn scanned(path: &Path) -> ScannedFile {
    let meta = fs::symlink_metadata(path).unwrap();
    let stamp = FileStamp::from_metadata(&meta).unwrap();
    ScannedFile {
        path: path.to_path_buf(),
        meta,
        stamp,
    }
}

/// Bytes this thread has read through syscalls (Linux only).
fn thread_rchar() -> Option<u64> {
    let text = fs::read_to_string("/proc/thread-self/io").ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("rchar: "))
        .and_then(|v| v.trim().parse().ok())
}

/// An effective date and the bytes read to find it.
type Dated = (Option<(jiff::civil::Date, DateSource)>, Option<u64>);

/// Effective date on a fresh thread: result and bytes read.
fn date_of(path: &Path) -> Result<Dated, String> {
    let file = scanned(path);
    let category = category_of(path.file_name().unwrap());
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let before = thread_rchar();
        let result = effective_date(&file, category, &TimeZone::UTC, Timestamp::now());
        let read = match (before, thread_rchar()) {
            (Some(a), Some(b)) => Some(b.saturating_sub(a)),
            _ => None,
        };
        let _ = tx.send((result, read));
    });
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(v) => Ok(v),
        Err(mpsc::RecvTimeoutError::Timeout) => Err("hang (> 5 s)".to_owned()),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("panicked".to_owned()),
    }
}

#[test]
fn hostile_media_is_bounded_and_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut failures = Vec::new();
    let mut measured = 0;
    for (name, bytes, sparse) in hostile_files() {
        let path = dir.path().join(name);
        fs::write(&path, &bytes).unwrap();
        if let Some(len) = sparse {
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len(len)
                .unwrap();
        }
        touch_old(&path);
        match date_of(&path) {
            Err(e) => failures.push(format!("{name}: {e}")),
            Ok((date, read)) => {
                match date {
                    Some((_, DateSource::Created | DateSource::Modified)) => {}
                    other => {
                        failures.push(format!("{name}: expected a filesystem date, got {other:?}"))
                    }
                }
                // Header reads only: the read budget plus the /proc read itself.
                measured += usize::from(read.is_some());
                if let Some(read) = read
                    && read > MAX_METADATA_READ + 64 * 1024
                {
                    failures.push(format!(
                        "{name}: read {read} bytes (budget {MAX_METADATA_READ})"
                    ));
                }
            }
        }
        let _ = fs::remove_file(&path);
    }
    if cfg!(target_os = "linux") {
        assert!(
            measured > 0,
            "read accounting via /proc/thread-self/io did not work"
        );
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn lying_exif_dates_fall_back_to_the_filesystem() {
    let dir = tempfile::tempdir().unwrap();
    let mut failures = Vec::new();
    let lies = [
        "9999:12:31 23:59:59",
        "0000:00:00 00:00:00",
        "1969:12:31 23:59:59",
        "2024:13:45 99:99:99",
        "2024:02:30 10:00:00",
        "    :  :     :  :  ",
        "2999:01:01 00:00:00",
        "",
        "\u{0}\u{0}\u{0}",
        "-001:01:01 00:00:00",
    ];
    for (i, lie) in lies.iter().enumerate() {
        let path = dir.path().join(format!("lie{i}.jpg"));
        fs::write(&path, jpeg_with_exif_date(lie)).unwrap();
        touch_old(&path);
        match date_of(&path) {
            Err(e) => failures.push(format!("{lie:?}: {e}")),
            Ok((Some((_, DateSource::Exif)), _)) => {
                failures.push(format!("{lie:?}: accepted as an EXIF date"));
            }
            Ok((None, _)) => failures.push(format!("{lie:?}: no date at all")),
            Ok(_) => {}
        }
    }
    // Sanity: a truthful date is used.
    let path = dir.path().join("ok.jpg");
    fs::write(&path, jpeg_with_exif_date("2021:05:06 07:08:09")).unwrap();
    touch_old(&path);
    let (date, _) = date_of(&path).unwrap();
    assert_eq!(date.map(|(_, s)| s), Some(DateSource::Exif));
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn lying_video_dates_fall_back_to_the_filesystem() {
    let dir = tempfile::tempdir().unwrap();
    let mut failures = Vec::new();
    for (i, secs) in [0u32, 1, MP4_EPOCH_OFFSET - 1, u32::MAX]
        .into_iter()
        .enumerate()
    {
        let path = dir.path().join(format!("v{i}.mp4"));
        fs::write(&path, mp4_with_creation(secs)).unwrap();
        touch_old(&path);
        match date_of(&path) {
            Err(e) => failures.push(format!("{secs}: {e}")),
            Ok((Some((_, DateSource::Video)), _)) => {
                failures.push(format!("creation time {secs}: accepted as a video date"));
            }
            Ok((None, _)) => failures.push(format!("{secs}: no date")),
            Ok(_) => {}
        }
    }
    // mvhd version 1 with a 64-bit creation time of u64::MAX.
    let mut mvhd = vec![1u8, 0, 0, 0];
    mvhd.extend_from_slice(&u64::MAX.to_be_bytes());
    mvhd.extend_from_slice(&u64::MAX.to_be_bytes());
    mvhd.extend_from_slice(&be32(1000));
    mvhd.extend_from_slice(&u64::MAX.to_be_bytes());
    mvhd.extend_from_slice(&[0; 80]);
    let mut v1 = ftyp(b"isom");
    v1.extend_from_slice(&mp4_box(b"moov", &mp4_box(b"mvhd", &mvhd)));
    let path = dir.path().join("v1max.mp4");
    fs::write(&path, v1).unwrap();
    touch_old(&path);
    match date_of(&path) {
        Err(e) => failures.push(format!("v1 u64::MAX: {e}")),
        Ok((Some((_, DateSource::Created | DateSource::Modified)), _)) => {}
        Ok(other) => failures.push(format!("v1 u64::MAX: {other:?}")),
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

/// A media file whose content says "video" but whose name says "image"
/// (and the reverse) still gets a sane date and no panic.
#[test]
fn mismatched_extension_and_content() {
    let dir = tempfile::tempdir().unwrap();
    let cases: [(&str, Vec<u8>); 3] = [
        (
            "video.jpg",
            mp4_with_creation(MP4_EPOCH_OFFSET + 1_600_000_000),
        ),
        ("photo.mp4", jpeg_with_exif_date("2020:01:02 03:04:05")),
        ("text.heic", b"just text, not a heic file at all".to_vec()),
    ];
    for (name, bytes) in cases {
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        touch_old(&path);
        let (date, _) = date_of(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(date.is_some(), "{name}");
        let _ = Category::Other;
    }
}

/// The real planner (parallel metadata reads, real clock and time zone)
/// over every hostile file at once: no panic, bounded time, every file
/// planned with a filesystem date.
#[test]
fn real_planner_over_hostile_media() {
    use dirust_core::fsops::{FileSystem, RealFs};
    use dirust_core::names::FolderLanguage;
    use dirust_core::organize::{OrganizeRequest, organize_plan};
    use dirust_core::paths::{AppDirs, ProtectedPaths};
    use dirust_core::template::store::TemplateStore;

    let dir = tempfile::tempdir().unwrap();
    let base = RealFs.canonicalize(dir.path()).unwrap();
    let src = base.join("src");
    fs::create_dir(&src).unwrap();
    let mut count = 0;
    for (name, bytes, sparse) in hostile_files() {
        if sparse.is_some() {
            continue;
        }
        let path = src.join(name);
        fs::write(&path, bytes).unwrap();
        touch_old(&path);
        count += 1;
    }
    let req = OrganizeRequest {
        source: src.clone(),
        dest: src,
        template: TemplateStore::new(base.join("none"))
            .load("by-date")
            .unwrap(),
        template_label: "by-date".to_owned(),
        vars: std::collections::BTreeMap::new(),
        recursive: false,
        include_hidden: false,
        exclude: vec![],
        min_age: Duration::from_secs(60),
        lang: FolderLanguage::En,
        protected: ProtectedPaths::new(
            &base.join("home"),
            &AppDirs {
                config_dir: base.join("cfg"),
                data_dir: base.join("data"),
            },
        ),
        assignments: None,
        assignment_issues: Vec::new(),
        pins: Default::default(),
        include_hand_placed: false,
    };
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(organize_plan(&req, &RealFs).map(|(_, r)| r));
    });
    let report = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("planner hung or panicked on hostile media")
        .unwrap();
    let dated: usize = report.date_sources.values().sum();
    assert_eq!(dated, count, "{report:#?}");
    assert!(
        !report.date_sources.contains_key(&DateSource::Exif),
        "{report:#?}"
    );
    assert!(
        !report.date_sources.contains_key(&DateSource::Video),
        "{report:#?}"
    );
}
