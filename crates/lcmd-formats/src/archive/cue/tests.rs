#![allow(clippy::cast_possible_truncation)]

use std::fmt::Write as _;
use std::io::{Cursor, Read, Seek, SeekFrom};

use proptest::prelude::*;

use super::sheet::{self, FileType, TrackMode};
use super::*;

#[path = "../../../tests/support/cue_builder.rs"]
mod cue_builder;

fn files(sheet: &CueSheet, lens: &[u64]) -> Vec<TrackFile> {
    sheet
        .files
        .iter()
        .zip(lens)
        .map(|(file, len)| TrackFile::binary(*len, file.kind))
        .collect()
}

#[test]
fn parses_a_typical_sheet() {
    let text = "\u{feff}REM GENRE Rock\r\nPERFORMER \"Band\"\r\nTITLE \"Album\"\r\n\
        FILE \"disc image.bin\" BINARY\r\n  TRACK 01 MODE1/2352\r\n    INDEX 01 00:00:00\r\n\
        TRACK 02 AUDIO\r\n TITLE \"Song\"\r\n PREGAP 00:02:00\r\n INDEX 00 01:00:00\r\n INDEX 01 01:02:00\r\n";
    let sheet = sheet::parse(text.as_bytes()).unwrap();
    assert_eq!(sheet.title.as_deref(), Some("Album"));
    assert_eq!(sheet.performer.as_deref(), Some("Band"));
    assert_eq!(sheet.files.len(), 1);
    assert_eq!(sheet.files[0].name, "disc image.bin");
    assert_eq!(sheet.files[0].kind, FileType::Binary);
    assert_eq!(sheet.tracks.len(), 2);
    assert_eq!(sheet.tracks[0].mode, TrackMode::Mode1Raw);
    assert_eq!(sheet.tracks[1].title.as_deref(), Some("Song"));
    assert_eq!(sheet.tracks[1].indexes[0].frame, 60 * 75);
    assert_eq!(sheet.tracks[1].start().unwrap().frame, 62 * 75);
}

#[test]
fn reads_unquoted_names_and_every_mode() {
    let sheet =
        sheet::parse(b"file My Disc.bin motorola\ntrack 1 cdi/2352\nindex 1 0:0:0\n").unwrap();
    assert_eq!(sheet.files[0].name, "My Disc.bin");
    assert_eq!(sheet.files[0].kind, FileType::Motorola);
    assert_eq!(sheet.tracks[0].mode, TrackMode::Mode2Raw);
    for (text, size, offset) in [
        ("AUDIO", 2352, 0),
        ("CDG", 2448, 0),
        ("MODE1/2048", 2048, 0),
        ("MODE1/2352", 2352, 16),
        ("MODE2/2048", 2048, 0),
        ("MODE2/2336", 2336, 8),
        ("MODE2/2352", 2352, 24),
    ] {
        let mode = TrackMode::parse(text).unwrap();
        assert_eq!(
            (mode.sector_size(), mode.user_offset()),
            (size, offset),
            "{text}"
        );
        assert_eq!(mode.name(), text);
    }
    assert_eq!(TrackMode::parse("MODE2/2324"), None);
}

#[test]
fn decodes_windows_1252_and_utf16() {
    let mut bytes = b"TITLE \"Caf".to_vec();
    bytes.push(0xE9); // é in Windows-1252, invalid UTF-8
    bytes.extend_from_slice(b"\"\nFILE \"a.bin\" BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n");
    assert_eq!(sheet::parse(&bytes).unwrap().title.as_deref(), Some("Café"));
    let text = "TITLE \"Ünïcode\"\nFILE \"b.bin\" BINARY\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n";
    let mut utf16 = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    let sheet = sheet::parse(&utf16).unwrap();
    assert_eq!(sheet.title.as_deref(), Some("Ünïcode"));
    assert_eq!(sheet.files[0].name, "b.bin");
}

#[test]
fn refuses_hostile_sheets() {
    let head = "FILE \"a.bin\" BINARY\n";
    let cases: &[(&str, &str)] = &[
        ("", "no tracks"),
        (
            "TRACK 01 AUDIO\nINDEX 01 00:00:00\n",
            "before its first file",
        ),
        ("TRACK 01 AUDIO\n", "no INDEX 01"),
        (
            "TRACK 01 AUDIO\nINDEX 00 00:00:00\nTRACK 02 AUDIO\nINDEX 01 00:01:00\n",
            "no INDEX 01",
        ),
        ("FILE \"b.bin BINARY\n", "not closed"),
        ("FILE \"b.flac\" FLAC\n", "compressed audio"),
        ("TRACK 01 MODE2/2324\nINDEX 01 00:00:00\n", "track mode"),
        ("TRACK 00 AUDIO\nINDEX 01 00:00:00\n", "TRACK line"),
        ("TRACK 100 AUDIO\nINDEX 01 00:00:00\n", "TRACK line"),
        (
            "TRACK 02 AUDIO\nINDEX 01 00:00:00\nTRACK 01 AUDIO\nINDEX 01 00:01:00\n",
            "not in order",
        ),
        (
            "TRACK 01 AUDIO\nINDEX 01 00:05:00\nTRACK 02 AUDIO\nINDEX 01 00:01:00\n",
            "go backwards",
        ),
        (
            "TRACK 01 AUDIO\nINDEX 01 00:05:00\nTRACK 02 AUDIO\nINDEX 01 00:05:00\n",
            "overlap",
        ),
        (
            "TRACK 01 AUDIO\nINDEX 01 00:00:00\nINDEX 01 00:01:00\n",
            "not in order",
        ),
        ("TRACK 01 AUDIO\nINDEX 02 00:00:00\n", "not in order"),
        ("TRACK 01 AUDIO\nINDEX 01 00:60:00\n", "invalid time"),
        ("TRACK 01 AUDIO\nINDEX 01 00:00:75\n", "invalid time"),
        ("TRACK 01 AUDIO\nINDEX 01 -1:00:00\n", "invalid time"),
        ("TRACK 01 AUDIO\nINDEX 01 99999:00:00\n", "invalid time"),
        ("TRACK 01 AUDIO\nINDEX 01 00:00\n", "invalid time"),
        ("INDEX 01 00:00:00\n", "outside a track"),
        ("FILE \"b.bin\"\n", "incomplete"),
    ];
    for (text, expected) in cases {
        let text = if text.is_empty() || expected.contains("first file") {
            (*text).to_owned()
        } else {
            format!("{head}{text}")
        };
        let error = sheet::parse(text.as_bytes()).unwrap_err();
        assert!(error.contains(expected), "{text:?}: {error}");
    }
    let mut many = String::new();
    for file in 0..=sheet::MAX_FILES {
        writeln!(many, "FILE \"{file}.bin\" BINARY").unwrap();
    }
    assert!(
        sheet::parse(many.as_bytes())
            .unwrap_err()
            .contains("too many files")
    );
    let huge = vec![b' '; sheet::MAX_SHEET_BYTES as usize + 1];
    assert!(sheet::parse(&huge).unwrap_err().contains("too large"));
}

#[test]
fn ninety_nine_tracks_are_allowed() {
    let mut text = String::from("FILE \"a.bin\" BINARY\n");
    for track in 1..=99_u64 {
        let frame = track * 10;
        writeln!(
            text,
            "TRACK {track:02} AUDIO\nINDEX 01 {:02}:{:02}:{:02}",
            frame / 4500,
            frame / 75 % 60,
            frame % 75
        )
        .unwrap();
    }
    let sheet = sheet::parse(text.as_bytes()).unwrap();
    assert_eq!(sheet.tracks.len(), 99);
    let tracks = layout(&sheet, &files(&sheet, &[2352 * 1000])).unwrap();
    assert_eq!(tracks[0].start, 10 * 2352);
    assert_eq!(tracks[0].sectors, 10);
    assert_eq!(tracks[98].sectors, 10);
}

#[test]
fn plausible_needs_a_file_and_a_track_line() {
    assert!(sheet::plausible(
        b"FILE \"a\" BINARY\nTRACK 01 AUDIO\n",
        true
    ));
    assert!(sheet::plausible(b"REM x\n  file \"a\" BINARY\n", false));
    assert!(!sheet::plausible(b"FILE \"a\" BINARY\n", true));
    assert!(!sheet::plausible(b"FILES and more\nTRACK 01\n", true));
    assert!(!sheet::plausible(b"\x00\x01binary", true));
}

#[test]
fn layout_excludes_pregaps_and_follows_sector_sizes() {
    // MODE1/2048 data (100 sectors), a pregap of 150 audio sectors, then two
    // audio tracks of 20 and 10 sectors, in one file.
    let text = "FILE \"a.bin\" BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\n\
        TRACK 02 AUDIO\nINDEX 00 00:01:25\nINDEX 01 00:03:25\nTRACK 03 AUDIO\nINDEX 01 00:03:45\n";
    let sheet = sheet::parse(text.as_bytes()).unwrap();
    let len = 100 * 2048 + (150 + 20 + 10) * 2352;
    let tracks = layout(&sheet, &files(&sheet, &[len])).unwrap();
    assert_eq!((tracks[0].start, tracks[0].sectors), (0, 100));
    assert_eq!(tracks[1].start, 100 * 2048 + 150 * 2352);
    assert_eq!(tracks[1].sectors, 20);
    assert_eq!(tracks[2].start, 100 * 2048 + 170 * 2352);
    assert_eq!(tracks[2].sectors, 10);
    assert_eq!(tracks[1].wav_len(), 44 + 20 * 2352);
    // A file too short for its indexes.
    let error = layout(&sheet, &files(&sheet, &[100 * 2048])).unwrap_err();
    assert!(error.to_string().contains("beyond the end"), "{error}");
    // A track with a partial last sector keeps its whole sectors.
    let tracks = layout(&sheet, &files(&sheet, &[len + 100])).unwrap();
    assert_eq!(tracks[2].sectors, 10);
}

#[test]
fn layout_of_one_file_per_track() {
    let text = "FILE \"1.bin\" BINARY\nTRACK 01 MODE2/2352\nINDEX 01 00:00:00\n\
        TRACK 02 AUDIO\nINDEX 00 00:10:00\nFILE \"2.bin\" BINARY\nINDEX 01 00:00:00\n";
    let sheet = sheet::parse(text.as_bytes()).unwrap();
    let tracks = layout(&sheet, &files(&sheet, &[(750 + 150) * 2352, 5 * 2352])).unwrap();
    assert_eq!((tracks[0].file, tracks[0].sectors), (0, 750));
    assert_eq!(
        (tracks[1].file, tracks[1].start, tracks[1].sectors),
        (1, 0, 5)
    );
    assert!(layout(&sheet, &files(&sheet, &[2352])).is_err());
}

fn raw_iso(mode: u8) -> (Vec<u8>, Vec<u8>) {
    let iso = super::super::iso::test_builder::IsoBuilder::new("RAW")
        .file("a.txt", b"hello")
        .build()
        .bytes;
    let raw = cue_builder::raw_sectors(&iso, mode);
    (iso, raw)
}

#[test]
fn sectors_read_the_user_data_of_raw_tracks() {
    for (mode, track_mode) in [(1, TrackMode::Mode1Raw), (2, TrackMode::Mode2Raw)] {
        let (iso, raw) = raw_iso(mode);
        assert_eq!(raw_mode(&raw), Some(track_mode));
        let track = raw_track(&raw, raw.len() as u64).unwrap();
        assert_eq!(track.data_len(), iso.len() as u64);
        let mut reader = track.reader(Cursor::new(&raw));
        let mut data = Vec::new();
        reader.read_to_end(&mut data).unwrap();
        assert!(data == iso, "mode {mode}");
        // Seeking anywhere reads the same bytes.
        for at in [0_u64, 1, 2047, 2048, 40_000, iso.len() as u64 - 3] {
            reader.seek(SeekFrom::Start(at)).unwrap();
            let mut three = [0; 3];
            let count = reader.read(&mut three).unwrap();
            assert_eq!(&three[..count], &iso[at as usize..at as usize + count]);
        }
        assert_eq!(
            track.disc_kind(Cursor::new(&raw)).unwrap(),
            Some(DiscKind::Iso9660)
        );
    }
    // MODE2/2336 (no sync and header) and MODE1/2048.
    let (iso, raw) = raw_iso(2);
    let sub: Vec<u8> = raw
        .chunks(2352)
        .flat_map(|sector| sector[16..].to_vec())
        .collect();
    let sheet =
        sheet::parse(b"FILE \"a\" BINARY\nTRACK 01 MODE2/2336\nINDEX 01 00:00:00\n").unwrap();
    let track = &layout(&sheet, &files(&sheet, &[sub.len() as u64])).unwrap()[0];
    let mut data = Vec::new();
    track
        .reader(Cursor::new(&sub))
        .read_to_end(&mut data)
        .unwrap();
    assert!(data == iso);
    assert!(raw_track(&iso, iso.len() as u64).is_none());
}

#[test]
fn audio_is_swapped_and_wrapped_in_a_wav_header() {
    let little = cue_builder::sine(3, 0, false);
    let big = cue_builder::sine(3, 0, true);
    let text = "FILE \"a\" MOTOROLA\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n";
    let sheet = sheet::parse(text.as_bytes()).unwrap();
    let track = &layout(&sheet, &files(&sheet, &[big.len() as u64])).unwrap()[0];
    assert!(track.swap);
    let mut pcm = Vec::new();
    track
        .reader(Cursor::new(&big))
        .read_to_end(&mut pcm)
        .unwrap();
    assert!(pcm == little);
    let header = wav_header(pcm.len() as u64);
    assert_eq!(&header[..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes(header[4..8].try_into().unwrap()),
        36 + 3 * 2352
    );
    assert_eq!(&header[8..16], b"WAVEfmt ");
    assert_eq!(
        u32::from_le_bytes(header[24..28].try_into().unwrap()),
        44_100
    );
    assert_eq!(
        u32::from_le_bytes(header[40..44].try_into().unwrap()),
        3 * 2352
    );
    // CD+G: the audio of each 2448-byte sector.
    let mut cdg = Vec::new();
    for sector in little.chunks(2352) {
        cdg.extend_from_slice(sector);
        cdg.extend_from_slice(&[0x55; 96]);
    }
    let sheet = sheet::parse(b"FILE \"a\" BINARY\nTRACK 01 CDG\nINDEX 01 00:00:00\n").unwrap();
    let track = &layout(&sheet, &files(&sheet, &[cdg.len() as u64])).unwrap()[0];
    let mut pcm = Vec::new();
    track
        .reader(Cursor::new(&cdg))
        .read_to_end(&mut pcm)
        .unwrap();
    assert!(pcm == little);
}

fn wave(fmt: &[u8], data: &[u8], data_size: u32) -> Vec<u8> {
    let mut chunks = Vec::new();
    chunks.extend_from_slice(b"fmt ");
    chunks.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
    chunks.extend_from_slice(fmt);
    chunks.extend_from_slice(b"junk\x03\x00\x00\x00abc\x00");
    chunks.extend_from_slice(b"data");
    chunks.extend_from_slice(&data_size.to_le_bytes());
    chunks.extend_from_slice(data);
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(4 + chunks.len() as u32).to_le_bytes());
    file.extend_from_slice(b"WAVE");
    file.extend_from_slice(&chunks);
    file
}

fn cd_fmt(channels: u16, rate: u32, bits: u16) -> Vec<u8> {
    let mut fmt = Vec::new();
    fmt.extend_from_slice(&1_u16.to_le_bytes());
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&rate.to_le_bytes());
    fmt.extend_from_slice(&(rate * 4).to_le_bytes());
    fmt.extend_from_slice(&4_u16.to_le_bytes());
    fmt.extend_from_slice(&bits.to_le_bytes());
    fmt
}

#[test]
fn wave_files_must_be_cd_audio() {
    let pcm = cue_builder::sine(2, 0, false);
    let file = wave(&cd_fmt(2, 44_100, 16), &pcm, pcm.len() as u32);
    let (offset, len) = wave_data(&mut Cursor::new(&file), file.len() as u64).unwrap();
    assert_eq!(&file[offset as usize..(offset + len) as usize], &pcm[..]);
    // A streamed file without a data size: up to the end.
    let file = wave(&cd_fmt(2, 44_100, 16), &pcm, u32::MAX);
    assert_eq!(
        wave_data(&mut Cursor::new(&file), file.len() as u64)
            .unwrap()
            .1,
        pcm.len() as u64
    );
    for fmt in [
        cd_fmt(1, 44_100, 16),
        cd_fmt(2, 48_000, 16),
        cd_fmt(2, 44_100, 24),
        vec![1, 0],
    ] {
        let file = wave(&fmt, &pcm, pcm.len() as u32);
        assert!(wave_data(&mut Cursor::new(&file), file.len() as u64).is_err());
    }
    for bad in [&b"RIFF"[..], b"RIFF\0\0\0\0WAVX", b""] {
        assert!(wave_data(&mut Cursor::new(bad), bad.len() as u64).is_err());
    }
    // A chunk size that points far beyond the file.
    let mut file = wave(&cd_fmt(2, 44_100, 16), &pcm, pcm.len() as u32);
    file[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(wave_data(&mut Cursor::new(&file), file.len() as u64).is_err());
}

#[test]
fn a_short_track_file_fails_to_read() {
    let (_, raw) = raw_iso(1);
    let track = raw_track(&raw, raw.len() as u64).unwrap();
    let mut reader = track.reader(Cursor::new(&raw[..raw.len() / 2]));
    let mut data = Vec::new();
    let error = reader.read_to_end(&mut data).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Random sheets never panic, and what lays out stays inside its files.
    #[test]
    fn random_sheets_never_panic(
        lines in proptest::collection::vec(
            prop_oneof![
                Just("FILE \"a.bin\" BINARY".to_owned()),
                Just("FILE b.bin MOTOROLA".to_owned()),
                "TRACK [0-9]{1,3} (AUDIO|MODE1/2352|MODE1/2048|MODE2/2336|CDG|X)",
                "INDEX [0-9]{1,2} [0-9]{1,5}:[0-9]{1,2}:[0-9]{1,2}",
                "(TITLE|PERFORMER|PREGAP|REM) .{0,20}",
                ".{0,40}",
            ],
            0..40,
        ),
        lens in proptest::collection::vec(0_u64..10_000_000, 2),
    ) {
        let text = lines.join("\n");
        if let Ok(sheet) = sheet::parse(text.as_bytes()) {
            let infos: Vec<TrackFile> = sheet
                .files
                .iter()
                .enumerate()
                .map(|(index, file)| TrackFile::binary(lens[index % 2], file.kind))
                .collect();
            if let Ok(tracks) = layout(&sheet, &infos) {
                for track in tracks {
                    let len = infos[track.file].data_len;
                    prop_assert!(track.start + track.sectors * track.mode.sector_size() <= len);
                }
            }
        }
    }

    /// Random bytes never panic the parser and the probes.
    #[test]
    fn random_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..2000)) {
        let _ = sheet::parse(&bytes);
        let _ = sheet::plausible(&bytes, true);
        let _ = raw_mode(&bytes);
        let _ = wave_data(&mut Cursor::new(&bytes), bytes.len() as u64);
    }

    /// Corrupt or truncated raw sectors never panic: reading the track and
    /// scanning its file system fail or succeed.
    #[test]
    fn corrupt_sectors_never_panic(
        edits in proptest::collection::vec((any::<usize>(), any::<u8>()), 1..40),
        cut in any::<usize>(),
    ) {
        let (_, mut raw) = raw_iso(1);
        for (at, value) in edits {
            let at = at % raw.len();
            raw[at] = value;
        }
        let len = raw.len() / 2 + cut % (raw.len() / 2);
        raw.truncate(len);
        if let Some(track) = raw_track(&raw, raw.len() as u64) {
            let _ = track.disc_kind(Cursor::new(&raw));
            let mut reader = track.reader(Cursor::new(&raw));
            let _ = super::super::iso::scan(
                &mut reader,
                track.data_len(),
                super::super::iso::Limits::default(),
                &crate::vfs::CancelToken::default(),
                &mut |_| Ok::<(), super::super::iso::IsoError>(()),
            );
        }
    }
}
