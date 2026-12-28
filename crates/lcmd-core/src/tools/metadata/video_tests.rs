//! Tests of the video container parsers (Matroska/WebM, AVI, MPEG-TS, Ogg
//! Theora, MP4 groups). Fixtures are built byte by byte here.

#![allow(clippy::trivially_copy_pass_by_ref)]

use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use proptest::prelude::*;

use super::h264::tests::{escape, sps_1080p};
use super::*;

fn run(bytes: &[u8], name: &str) -> Option<Metadata> {
    extract(Cursor::new(bytes), name, &MetadataLimits::default()).expect("in-memory read")
}

fn group_text(metadata: &Metadata, group: &str, key: &str) -> String {
    metadata
        .group(group)
        .unwrap_or_else(|| panic!("missing group {group} in {metadata:#?}"))
        .fields
        .iter()
        .find(|field| field.key == key)
        .unwrap_or_else(|| panic!("missing {key} in {group}: {metadata:#?}"))
        .value
        .display(|bytes| format!("{bytes} B"))
}

fn titles(metadata: &Metadata) -> Vec<&str> {
    metadata
        .groups
        .iter()
        .map(|group| group.title.as_ref())
        .collect()
}

// ---- Matroska ---------------------------------------------------------------

fn id_bytes(id: u32) -> Vec<u8> {
    let bytes = id.to_be_bytes();
    let skip = bytes.iter().position(|&byte| byte != 0).unwrap_or(3);
    bytes[skip..].to_vec()
}

/// A size as the shortest EBML vint that is not the reserved all-ones value.
fn vint(size: u64) -> Vec<u8> {
    for len in 1..=8_u32 {
        if size < (1 << (7 * len)) - 1 {
            let marked = size | (1 << (7 * len));
            return marked.to_be_bytes()[8 - len as usize..].to_vec();
        }
    }
    panic!("size too large");
}

fn el(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = id_bytes(id);
    out.extend(vint(payload.len() as u64));
    out.extend_from_slice(payload);
    out
}

fn el_unknown(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = id_bytes(id);
    out.push(0xFF);
    out.extend_from_slice(payload);
    out
}

fn uint_el(id: u32, value: u64) -> Vec<u8> {
    let bytes = value.to_be_bytes();
    let skip = bytes.iter().position(|&byte| byte != 0).unwrap_or(7);
    el(id, &bytes[skip..])
}

fn cat(parts: &[Vec<u8>]) -> Vec<u8> {
    parts.concat()
}

fn ebml_header(doc_type: &str) -> Vec<u8> {
    el(
        0x1A45_DFA3,
        &cat(&[uint_el(0x4286, 1), el(0x4282, doc_type.as_bytes())]),
    )
}

fn mkv_info() -> Vec<u8> {
    el(
        0x1549_A966,
        &cat(&[
            uint_el(0x2A_D7B1, 1_000_000),
            el(0x4489, &5000.0_f64.to_be_bytes()),
            el(0x7BA9, b"A test film"),
            el(0x4D80, b"libebml v1.4"),
            el(0x5741, b"mkvmerge v80"),
        ]),
    )
}

fn mkv_video_track(codec: &str, size: (u64, u64), display: (u64, u64)) -> Vec<u8> {
    el(
        0xAE,
        &cat(&[
            uint_el(0xD7, 1),
            uint_el(0x83, 1),
            el(0x86, codec.as_bytes()),
            uint_el(0x23_E383, 41_708_333),
            el(
                0xE0,
                &cat(&[
                    uint_el(0xB0, size.0),
                    uint_el(0xBA, size.1),
                    uint_el(0x54B0, display.0),
                    uint_el(0x54BA, display.1),
                    el(0x55B0, &uint_el(0x55B2, 10)),
                ]),
            ),
        ]),
    )
}

fn mkv_audio_tracks() -> Vec<u8> {
    cat(&[
        el(
            0xAE,
            &cat(&[
                uint_el(0x83, 2),
                el(0x86, b"A_OPUS"),
                el(0x22_B59C, b"eng"),
                el(0x536E, b"Commentary"),
                el(
                    0xE1,
                    &cat(&[el(0xB5, &48_000.0_f64.to_be_bytes()), uint_el(0x9F, 6)]),
                ),
            ]),
        ),
        el(
            0xAE,
            &cat(&[
                uint_el(0x83, 2),
                el(0x86, b"A_AAC"),
                el(0x22_B59C, b"ger"),
                el(0x22_B59D, b"de-CH"),
                el(
                    0xE1,
                    &cat(&[el(0xB5, &44_100.0_f32.to_be_bytes()), uint_el(0x9F, 2)]),
                ),
            ]),
        ),
        el(
            0xAE,
            &cat(&[
                uint_el(0x83, 0x11),
                el(0x86, b"S_TEXT/UTF8"),
                el(0x22_B59C, b"fre"),
            ]),
        ),
    ])
}

fn mkv(doc_type: &str, video: bool) -> Vec<u8> {
    let mut tracks = Vec::new();
    if video {
        tracks.extend(mkv_video_track(
            "V_MPEG4/ISO/AVC",
            (1920, 1080),
            (1920, 1080),
        ));
    }
    tracks.extend(mkv_audio_tracks());
    let segment = cat(&[
        el(0x114D_9B74, &[0xEC, 0x82, 0, 0]),
        el(0xEC, &[0; 5]),
        mkv_info(),
        el(0x1654_AE6B, &tracks),
        el(0x1F43_B675, &[0xE7, 0x81, 0]),
        el(0x1254_C367, &[0; 8]),
    ]);
    cat(&[ebml_header(doc_type), el(0x1853_8067, &segment)])
}

#[test]
fn matroska_reports_general_video_audio_and_subtitles() {
    let metadata = run(&mkv("matroska", true), "film.mkv").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Video);
    assert_eq!(
        titles(&metadata),
        ["General", "Video", "Audio 1", "Audio 2", "Subtitles"]
    );
    assert_eq!(
        group_text(&metadata, "General", "general.format"),
        "Matroska"
    );
    assert_eq!(group_text(&metadata, "General", "general.duration"), "0:05");
    assert_eq!(
        group_text(&metadata, "General", "general.title"),
        "A test film"
    );
    assert_eq!(
        group_text(&metadata, "General", "general.encoder"),
        "mkvmerge v80"
    );
    assert_eq!(
        group_text(&metadata, "General", "general.muxer"),
        "libebml v1.4"
    );
    assert!(metadata.field("general.bitrate").is_some());
    assert_eq!(group_text(&metadata, "Video", "video.codec"), "H.264 (AVC)");
    assert_eq!(
        group_text(&metadata, "Video", "video.dimensions"),
        "1920 × 1080"
    );
    assert_eq!(
        group_text(&metadata, "Video", "video.frame_rate"),
        "23.976 fps"
    );
    assert_eq!(group_text(&metadata, "Video", "video.bit_depth"), "10");
    assert!(metadata.field("video.display_aspect").is_none());
    assert_eq!(group_text(&metadata, "Audio 1", "audio.codec"), "Opus");
    assert_eq!(group_text(&metadata, "Audio 1", "audio.channels"), "5.1");
    assert_eq!(
        group_text(&metadata, "Audio 1", "audio.sample_rate"),
        "48 kHz"
    );
    assert_eq!(
        group_text(&metadata, "Audio 1", "audio.language"),
        "English"
    );
    assert_eq!(group_text(&metadata, "Audio 1", "audio.name"), "Commentary");
    assert_eq!(group_text(&metadata, "Audio 2", "audio.codec"), "AAC");
    assert_eq!(group_text(&metadata, "Audio 2", "audio.channels"), "Stereo");
    assert_eq!(
        group_text(&metadata, "Audio 2", "audio.sample_rate"),
        "44.1 kHz"
    );
    // LanguageBCP47 wins over the legacy Language.
    assert_eq!(group_text(&metadata, "Audio 2", "audio.language"), "German");
    assert_eq!(
        group_text(&metadata, "Subtitles", "subtitles.tracks"),
        "French (SubRip)"
    );
}

#[test]
fn webm_with_anamorphic_display_shows_the_aspect() {
    let tracks = mkv_video_track("V_VP9", (720, 576), (1024, 576));
    let segment = cat(&[mkv_info(), el(0x1654_AE6B, &tracks)]);
    let data = cat(&[ebml_header("webm"), el(0x1853_8067, &segment)]);
    let metadata = run(&data, "clip.webm").unwrap();
    assert_eq!(group_text(&metadata, "General", "general.format"), "WebM");
    assert_eq!(group_text(&metadata, "Video", "video.codec"), "VP9");
    assert_eq!(
        group_text(&metadata, "Video", "video.dimensions"),
        "720 × 576"
    );
    assert_eq!(
        group_text(&metadata, "Video", "video.display_aspect"),
        "16:9"
    );
}

#[test]
fn matroska_audio_only_is_audio() {
    let metadata = run(&mkv("matroska", false), "music.mka").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Audio);
    assert!(metadata.group("Video").is_none());
    assert_eq!(group_text(&metadata, "Audio 1", "audio.codec"), "Opus");
}

#[test]
fn matroska_unknown_sizes_end_at_the_next_sibling() {
    // Segment, Tracks and TrackEntry of unknown size: each ends at the first
    // element of its own or a higher level.
    let tracks = cat(&[
        el_unknown(0xAE, &cat(&[uint_el(0x83, 1), el(0x86, b"V_AV1")])),
        el_unknown(0xAE, &cat(&[uint_el(0x83, 2), el(0x86, b"A_FLAC")])),
    ]);
    let segment = cat(&[
        el_unknown(0x1654_AE6B, &tracks),
        mkv_info(),
        el_unknown(0x1F43_B675, &[0xA3, 0x81, 0]),
    ]);
    let data = cat(&[ebml_header("matroska"), el_unknown(0x1853_8067, &segment)]);
    let metadata = run(&data, "live.mkv").unwrap();
    assert_eq!(group_text(&metadata, "Video", "video.codec"), "AV1");
    assert_eq!(group_text(&metadata, "Audio", "audio.codec"), "FLAC");
    assert_eq!(group_text(&metadata, "General", "general.duration"), "0:05");
}

#[test]
fn matroska_hostile_sizes_are_bounded() {
    // A title claiming 2^56 bytes inside a small Info, a TrackEntry larger
    // than its Tracks, and a zero byte where an ID must start.
    let mut huge_title = id_bytes(0x7BA9);
    huge_title.push(0x01);
    huge_title.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE]);
    huge_title.extend_from_slice(b"short");
    let info = el(0x1549_A966, &huge_title);
    let video = mkv_video_track("V_VP8", (320, 240), (0, 0));
    let mut entry = vec![0xAE, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFE];
    entry.extend_from_slice(&video[2..]);
    let tracks = el(0x1654_AE6B, &cat(&[entry, vec![0x00, 0x81, 0x00]]));
    let segment = cat(&[info, tracks]);
    let data = cat(&[ebml_header("matroska"), el(0x1853_8067, &segment)]);
    let metadata = run(&data, "bad.mkv").unwrap();
    assert_eq!(group_text(&metadata, "General", "general.title"), "short");
    assert_eq!(group_text(&metadata, "Video", "video.codec"), "VP8");
    // An unknown-size element that would have to be skipped stops the walk.
    let segment = cat(&[el_unknown(0x1C53_BB6B, &[0; 16]), mkv_info()]);
    let data = cat(&[ebml_header("matroska"), el(0x1853_8067, &segment)]);
    let metadata = run(&data, "bad.mkv").unwrap();
    assert!(metadata.field("general.duration").is_none());
}

#[test]
fn matroska_huge_track_counts_are_capped() {
    let entry = el(0xAE, &cat(&[uint_el(0x83, 2), el(0x86, b"A_OPUS")]));
    let tracks: Vec<u8> = std::iter::repeat_n(entry, 3000).flatten().collect();
    let segment = el(0x1654_AE6B, &tracks);
    let data = cat(&[ebml_header("matroska"), el(0x1853_8067, &segment)]);
    let metadata = run(&data, "many.mka").unwrap();
    assert!(metadata.group("Audio 16").is_some());
    assert!(metadata.groups.len() <= 1 + 16);
}

#[test]
fn other_ebml_documents_are_not_described() {
    assert_eq!(run(&ebml_header("ogm-thing"), "a.mkv"), None);
}

// ---- AVI --------------------------------------------------------------------

fn chunk(id: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    out
}

fn list(kind: &[u8; 4], children: &[Vec<u8>]) -> Vec<u8> {
    let mut data = kind.to_vec();
    data.extend(children.concat());
    chunk(b"LIST", &data)
}

fn le32s(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn strh(kind: &[u8; 4], handler: &[u8; 4], scale: u32, rate: u32, length: u32) -> Vec<u8> {
    let mut data = kind.to_vec();
    data.extend_from_slice(handler);
    data.extend(le32s(&[0, 0, 0, scale, rate, 0, length, 0, 0, 0]));
    data.extend(vec![0; 8]);
    chunk(b"strh", &data)
}

fn wave_format(tag: u16, channels: u16, rate: u32, extensible_tag: Option<u16>) -> Vec<u8> {
    let mut data = tag.to_le_bytes().to_vec();
    data.extend_from_slice(&channels.to_le_bytes());
    data.extend(le32s(&[rate, rate * 4]));
    data.extend_from_slice(&4_u16.to_le_bytes());
    data.extend_from_slice(&16_u16.to_le_bytes());
    if let Some(sub) = extensible_tag {
        data.extend_from_slice(&22_u16.to_le_bytes());
        data.extend(vec![0; 6]);
        data.extend_from_slice(&sub.to_le_bytes());
        data.extend(vec![0; 14]);
    }
    chunk(b"strf", &data)
}

fn avi() -> Vec<u8> {
    let avih = chunk(
        b"avih",
        &le32s(&[40_000, 0, 0, 0, 125, 0, 3, 0, 640, 480, 0, 0, 0, 0]),
    );
    let mut bitmap = le32s(&[40, 640]);
    bitmap.extend_from_slice(&(-480_i32).to_le_bytes());
    bitmap.extend_from_slice(&1_u16.to_le_bytes());
    bitmap.extend_from_slice(&24_u16.to_le_bytes());
    bitmap.extend_from_slice(b"H264");
    bitmap.extend(vec![0; 20]);
    let video = list(
        b"strl",
        &[
            strh(b"vids", b"H264", 1, 25, 125),
            chunk(b"strf", &bitmap),
            chunk(b"strn", b"Main video\0"),
        ],
    );
    let mp3 = list(
        b"strl",
        &[
            strh(b"auds", &[0; 4], 1, 44_100, 0),
            wave_format(0x55, 2, 44_100, None),
        ],
    );
    let ac3 = list(
        b"strl",
        &[
            strh(b"auds", &[0; 4], 1, 48_000, 0),
            wave_format(0xFFFE, 6, 48_000, Some(0x2000)),
        ],
    );
    let hdrl = list(b"hdrl", &[avih, video, mp3, ac3]);
    let info = list(
        b"INFO",
        &[chunk(b"INAM", b"Holiday\0"), chunk(b"ISFT", b"Lavf61\0")],
    );
    let movi = list(b"movi", &[chunk(b"00dc", &[0; 16])]);
    let body = cat(&[b"AVI ".to_vec(), hdrl, info, movi]);
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
    out.extend(body);
    out
}

#[test]
fn avi_reports_streams() {
    let metadata = run(&avi(), "holiday.avi").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Video);
    assert_eq!(
        titles(&metadata),
        ["General", "Video", "Audio 1", "Audio 2"]
    );
    assert_eq!(group_text(&metadata, "General", "general.format"), "AVI");
    assert_eq!(group_text(&metadata, "General", "general.duration"), "0:05");
    assert_eq!(group_text(&metadata, "General", "general.title"), "Holiday");
    assert_eq!(
        group_text(&metadata, "General", "general.encoder"),
        "Lavf61"
    );
    assert_eq!(group_text(&metadata, "Video", "video.codec"), "H.264 (AVC)");
    assert_eq!(
        group_text(&metadata, "Video", "video.dimensions"),
        "640 × 480"
    );
    assert_eq!(group_text(&metadata, "Video", "video.frame_rate"), "25 fps");
    assert_eq!(group_text(&metadata, "Video", "video.name"), "Main video");
    assert_eq!(group_text(&metadata, "Audio 1", "audio.codec"), "MP3");
    assert_eq!(group_text(&metadata, "Audio 1", "audio.channels"), "Stereo");
    assert_eq!(
        group_text(&metadata, "Audio 1", "audio.sample_rate"),
        "44.1 kHz"
    );
    assert_eq!(group_text(&metadata, "Audio 2", "audio.codec"), "AC-3");
    assert_eq!(group_text(&metadata, "Audio 2", "audio.channels"), "5.1");
}

#[test]
fn avi_riff_size_zero_and_huge_sizes() {
    let mut data = avi();
    data[4..8].copy_from_slice(&0_u32.to_le_bytes());
    let metadata = run(&data, "a.avi").unwrap();
    assert_eq!(group_text(&metadata, "Video", "video.codec"), "H.264 (AVC)");
    let mut data = avi();
    data[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    let at = data
        .windows(4)
        .position(|window| window == b"hdrl")
        .unwrap();
    data[at - 4..at].copy_from_slice(&u32::MAX.to_le_bytes());
    let metadata = run(&data, "a.avi").unwrap();
    assert_eq!(group_text(&metadata, "Video", "video.codec"), "H.264 (AVC)");
}

// ---- MPEG-TS ----------------------------------------------------------------

fn ts_packet(pid: u16, unit_start: bool, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![
        0x47,
        (u8::from(unit_start) << 6) | u8::try_from(pid >> 8).unwrap(),
        u8::try_from(pid & 0xFF).unwrap(),
        0x10,
    ];
    out.extend_from_slice(&payload[..payload.len().min(184)]);
    out.resize(188, 0xFF);
    out
}

/// A PSI section with its pointer field, split into packets.
fn psi_packets(pid: u16, table_id: u8, body: &[u8]) -> Vec<Vec<u8>> {
    let len = body.len() + 4;
    let mut section = vec![
        0,
        table_id,
        0xB0 | u8::try_from(len >> 8).unwrap(),
        u8::try_from(len & 0xFF).unwrap(),
    ];
    section.extend_from_slice(body);
    section.extend_from_slice(&[0; 4]);
    section
        .chunks(184)
        .enumerate()
        .map(|(index, part)| ts_packet(pid, index == 0, part))
        .collect()
}

fn pmt_entry(stream_type: u8, pid: u16, descriptors: &[u8]) -> Vec<u8> {
    let mut out = vec![
        stream_type,
        0xE0 | u8::try_from(pid >> 8).unwrap(),
        u8::try_from(pid & 0xFF).unwrap(),
        0xF0 | u8::try_from(descriptors.len() >> 8).unwrap(),
        u8::try_from(descriptors.len() & 0xFF).unwrap(),
    ];
    out.extend_from_slice(descriptors);
    out
}

fn ts(padding: usize) -> Vec<u8> {
    let pat = [0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01, 0xF0, 0x00];
    let mut pmt = vec![0x00, 0x01, 0xC1, 0x00, 0x00, 0xE1, 0x00, 0xF0, 0x00];
    pmt.extend(pmt_entry(0x1B, 0x100, &[]));
    pmt.extend(pmt_entry(0x0F, 0x101, b"\x0A\x04eng\x00"));
    pmt.extend(pmt_entry(0x06, 0x102, b"\x6A\x01\x00\x0A\x04deu\x00"));
    pmt.extend(pmt_entry(0x06, 0x103, b"\x59\x08fin\x10\x00\x01\x00\x01"));
    // A large unknown descriptor makes the PMT span two packets.
    let mut filler = vec![0xFE, u8::try_from(padding).unwrap()];
    filler.extend(vec![0; padding]);
    pmt.extend(pmt_entry(0x86, 0x104, &filler));
    let mut pes = vec![0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5, 0x21, 0, 1, 0, 1];
    pes.extend_from_slice(&[0, 0, 0, 1, 0x09, 0xF0]);
    pes.extend_from_slice(&[0, 0, 0, 1, 0x67]);
    pes.extend(escape(&sps_1080p()));
    pes.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xEE, 0x3C, 0x80]);
    let mut packets = psi_packets(0, 0x00, &pat);
    packets.extend(psi_packets(0x1000, 0x02, &pmt));
    // Video payload before the first unit start is ignored.
    packets.push(ts_packet(0x100, false, &[0, 0, 1, 0x67, 0xFF]));
    packets.push(ts_packet(0x100, true, &pes));
    packets.push(ts_packet(0x1FFF, false, &[]));
    packets.concat()
}

#[test]
fn mpeg_ts_reports_streams_and_the_sps() {
    let metadata = run(&ts(200), "rec.ts").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Video);
    assert_eq!(
        titles(&metadata),
        [
            "General",
            "Video",
            "Audio 1",
            "Audio 2",
            "Audio 3",
            "Subtitles"
        ]
    );
    assert_eq!(
        group_text(&metadata, "General", "general.format"),
        "MPEG-TS"
    );
    assert_eq!(group_text(&metadata, "Video", "video.codec"), "H.264 (AVC)");
    assert_eq!(
        group_text(&metadata, "Video", "video.dimensions"),
        "1920 × 1080"
    );
    assert_eq!(group_text(&metadata, "Video", "video.frame_rate"), "25 fps");
    assert_eq!(group_text(&metadata, "Video", "video.bit_depth"), "8");
    assert_eq!(group_text(&metadata, "Audio 1", "audio.codec"), "AAC");
    assert_eq!(
        group_text(&metadata, "Audio 1", "audio.language"),
        "English"
    );
    assert_eq!(group_text(&metadata, "Audio 2", "audio.codec"), "AC-3");
    assert_eq!(group_text(&metadata, "Audio 2", "audio.language"), "German");
    assert_eq!(
        group_text(&metadata, "Audio 3", "audio.codec"),
        "DTS-HD Master Audio"
    );
    assert_eq!(
        group_text(&metadata, "Subtitles", "subtitles.tracks"),
        "Finnish (DVB subtitles)"
    );
}

#[test]
fn m2ts_with_time_code_prefix() {
    let data: Vec<u8> = ts(10)
        .chunks(188)
        .flat_map(|packet| {
            let mut out = vec![0, 0, 0, 0];
            out.extend_from_slice(packet);
            out
        })
        .collect();
    let metadata = run(&data, "00001.m2ts").unwrap();
    assert_eq!(group_text(&metadata, "General", "general.format"), "M2TS");
    assert_eq!(
        group_text(&metadata, "Video", "video.dimensions"),
        "1920 × 1080"
    );
}

#[test]
fn text_with_sync_like_bytes_is_still_text() {
    let mut text = vec![b' '; 600];
    for at in [0, 188, 376] {
        text[at] = b'G';
    }
    let metadata = run(&text, "code.ts").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Text);
}

// ---- Ogg Theora -------------------------------------------------------------

fn ogg_page(flags: u8, serial: u32, packet: &[u8]) -> Vec<u8> {
    let mut out = b"OggS\0".to_vec();
    out.push(flags);
    out.extend_from_slice(&[0; 8]);
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&[0; 8]);
    let mut lacing = vec![255; packet.len() / 255];
    lacing.push(u8::try_from(packet.len() % 255).unwrap());
    out.push(u8::try_from(lacing.len()).unwrap());
    out.extend(lacing);
    out.extend_from_slice(packet);
    out
}

fn theora_header() -> Vec<u8> {
    let mut packet = b"\x80theora\x03\x02\x01".to_vec();
    packet.extend_from_slice(&40_u16.to_be_bytes());
    packet.extend_from_slice(&30_u16.to_be_bytes());
    packet.extend_from_slice(&[0x00, 0x02, 0x80, 0x00, 0x01, 0xE0, 0, 0]);
    packet.extend_from_slice(&30_000_u32.to_be_bytes());
    packet.extend_from_slice(&1001_u32.to_be_bytes());
    packet.extend_from_slice(&[0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    packet
}

fn ogv() -> Vec<u8> {
    let mut vorbis = b"\x01vorbis".to_vec();
    vorbis.extend_from_slice(&0_u32.to_le_bytes());
    vorbis.push(2);
    vorbis.extend_from_slice(&44_100_u32.to_le_bytes());
    vorbis.extend_from_slice(&[0; 13]);
    let mut opus = b"OpusHead\x01\x06".to_vec();
    opus.extend_from_slice(&[0; 9]);
    cat(&[
        ogg_page(2, 1, &theora_header()),
        ogg_page(2, 2, &vorbis),
        ogg_page(2, 3, &opus),
        ogg_page(0, 1, &[0; 300]),
        ogg_page(2, 4, b"\x01vorbis never read"),
    ])
}

#[test]
fn ogg_theora_reports_video_and_audio() {
    let metadata = run(&ogv(), "clip.ogv").unwrap();
    assert_eq!(metadata.kind, MetadataKind::Video);
    assert_eq!(
        titles(&metadata),
        ["General", "Video", "Audio 1", "Audio 2"]
    );
    assert_eq!(group_text(&metadata, "General", "general.format"), "Ogg");
    assert_eq!(group_text(&metadata, "Video", "video.codec"), "Theora");
    assert_eq!(
        group_text(&metadata, "Video", "video.dimensions"),
        "640 × 480"
    );
    assert_eq!(
        group_text(&metadata, "Video", "video.frame_rate"),
        "29.97 fps"
    );
    assert_eq!(group_text(&metadata, "Audio 1", "audio.codec"), "Vorbis");
    assert_eq!(group_text(&metadata, "Audio 1", "audio.channels"), "Stereo");
    assert_eq!(
        group_text(&metadata, "Audio 1", "audio.sample_rate"),
        "44.1 kHz"
    );
    assert_eq!(group_text(&metadata, "Audio 2", "audio.codec"), "Opus");
    assert_eq!(group_text(&metadata, "Audio 2", "audio.channels"), "5.1");
}

#[test]
fn ogg_without_theora_is_not_video() {
    let data = ogg_page(2, 1, b"\x01vorbis\0\0\0\0\x02\x44\xAC\0\0");
    assert!(!matches!(
        run(&data, "a.ogg").map(|metadata| metadata.kind),
        Some(MetadataKind::Video)
    ));
}

// ---- MP4 groups -------------------------------------------------------------

#[test]
fn mp4_uses_the_shared_groups() {
    let metadata = run(&super::tests::mp4_fixture(), "clip.mp4").unwrap();
    assert_eq!(&titles(&metadata)[..3], ["General", "Video", "Audio"]);
    assert_eq!(group_text(&metadata, "General", "general.format"), "MP4");
    assert_eq!(
        group_text(&metadata, "Video", "video.dimensions"),
        "1920 × 1080"
    );
    assert_eq!(group_text(&metadata, "Audio", "audio.channels"), "Stereo");
    assert!(metadata.field("general.bitrate").is_some());
}

// ---- robustness -------------------------------------------------------------

fn fixtures() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("a.mkv", mkv("matroska", true)),
        ("a.mka", mkv("matroska", false)),
        ("a.avi", avi()),
        ("a.ts", ts(200)),
        ("a.ogv", ogv()),
    ]
}

/// A reader that counts the bytes it hands out.
struct Counting<R> {
    inner: R,
    read: Arc<AtomicU64>,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl<R: Seek> Seek for Counting<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// Runs the extractor: no panic, bounded time and reads; returns the result.
fn check(bytes: &[u8], name: &str) -> Option<Metadata> {
    let limits = MetadataLimits {
        max_read_bytes: 1024 * 1024,
        ..MetadataLimits::default()
    };
    let read = Arc::new(AtomicU64::new(0));
    let source = Counting {
        inner: Cursor::new(bytes),
        read: Arc::clone(&read),
    };
    let started = Instant::now();
    let result = extract(source, name, &limits).expect("in-memory read");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{name} too slow"
    );
    assert!(read.load(Ordering::Relaxed) <= limits.max_read_bytes);
    result
}

#[test]
fn every_truncation_reports_what_was_found() {
    for (name, bytes) in fixtures() {
        let extension = extension(name);
        for len in 0..=bytes.len() {
            let cut = &bytes[..len];
            let result = check(cut, name);
            let detected = detect(&cut[..len.min(512)], &extension);
            if matches!(
                detected,
                Some(Detected::Matroska | Detected::Avi | Detected::OggTheora)
            ) {
                assert!(result.is_some(), "{name} cut at {len}");
            }
        }
    }
}

#[test]
fn huge_virtual_files_are_bounded() {
    // Each fixture's header, then a terabyte of zeros (never materialised).
    struct Zeros {
        header: Vec<u8>,
        pos: u64,
        read: Arc<AtomicU64>,
    }
    impl Read for Zeros {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let len = 1_u64 << 40;
            let n = usize::try_from(len.saturating_sub(self.pos))
                .unwrap_or(usize::MAX)
                .min(buf.len());
            for (i, byte) in buf[..n].iter_mut().enumerate() {
                let at = usize::try_from(self.pos)
                    .unwrap_or(usize::MAX)
                    .saturating_add(i);
                *byte = self.header.get(at).copied().unwrap_or(0);
            }
            self.pos += n as u64;
            self.read.fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        }
    }
    impl Seek for Zeros {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.pos = match pos {
                SeekFrom::Start(at) => at,
                SeekFrom::End(delta) => (1_u64 << 40).saturating_add_signed(delta),
                SeekFrom::Current(delta) => self.pos.saturating_add_signed(delta),
            };
            Ok(self.pos)
        }
    }
    let mut unknown_segment = ebml_header("webm");
    unknown_segment.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0xFF]);
    let mut riff_max = avi();
    riff_max[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    riff_max.truncate(300);
    let mut cases = fixtures();
    cases.push(("b.webm", unknown_segment));
    cases.push(("b.avi", riff_max));
    let limits = MetadataLimits {
        max_read_bytes: 2 * 1024 * 1024,
        ..MetadataLimits::default()
    };
    for (name, header) in cases {
        let read = Arc::new(AtomicU64::new(0));
        let source = Zeros {
            header,
            pos: 0,
            read: Arc::clone(&read),
        };
        let started = Instant::now();
        let _ = extract(source, name, &limits).unwrap();
        assert!(
            read.load(Ordering::Relaxed) <= limits.max_read_bytes,
            "{name}"
        );
        assert!(started.elapsed() < Duration::from_secs(10), "{name}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn random_bytes_after_a_valid_header_never_panic(
        index in 0_usize..5,
        keep in any::<prop::sample::Index>(),
        tail in prop::collection::vec(any::<u8>(), 0..768),
    ) {
        let fixtures = fixtures();
        let (name, bytes) = &fixtures[index % fixtures.len()];
        // Keep at least the magic so the format parser is reached.
        let keep = 32 + keep.index(bytes.len() - 31);
        let mut data = bytes[..keep.min(bytes.len())].to_vec();
        data.extend(tail);
        let _ = check(&data, name);
    }

    #[test]
    fn corrupted_fixtures_never_panic(
        index in 0_usize..5,
        edits in prop::collection::vec((any::<prop::sample::Index>(), any::<u8>()), 1..16),
    ) {
        let fixtures = fixtures();
        let (name, bytes) = &fixtures[index % fixtures.len()];
        let mut bytes = bytes.clone();
        for (at, value) in edits {
            let at = at.index(bytes.len());
            bytes[at] = value;
        }
        let _ = check(&bytes, name);
    }

    #[test]
    fn random_sps_never_panics(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
        let _ = super::h264::parse_sps(&bytes);
        let _ = super::h264::parse_sequence_header(&bytes, true);
    }
}
