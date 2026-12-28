use super::*;

/// The UTF-16LE bytes of `text`.
fn wide(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// A reparse point of the Microsoft tag `tag` with `body` as its data.
fn point(tag: u32, body: &[u8]) -> Vec<u8> {
    let mut data = tag.to_le_bytes().to_vec();
    data.extend_from_slice(&u16::try_from(body.len()).unwrap().to_le_bytes());
    data.extend_from_slice(&[0, 0]);
    data.extend_from_slice(body);
    data
}

/// A symbolic link (`flags` given) or junction.
fn link_point(tag: u32, flags: Option<u32>, substitute: &str, printed: &str) -> Vec<u8> {
    let (sub, prt) = (wide(substitute), wide(printed));
    let mut body = Vec::new();
    for value in [0, sub.len(), sub.len(), prt.len()] {
        body.extend_from_slice(&u16::try_from(value).unwrap().to_le_bytes());
    }
    if let Some(flags) = flags {
        body.extend_from_slice(&flags.to_le_bytes());
    }
    body.extend_from_slice(&sub);
    body.extend_from_slice(&prt);
    point(tag, &body)
}

fn target(data: &[u8]) -> Option<String> {
    match Reparse::parse(data)? {
        Reparse::Link(target) => Some(target),
        _ => None,
    }
}

#[test]
fn link_targets_are_decoded() {
    assert_eq!(
        target(&link_point(TAG_SYMLINK, Some(1), "a\\b", "a\\b")).as_deref(),
        Some("a/b")
    );
    assert_eq!(
        target(&link_point(TAG_SYMLINK, Some(0), "\\??\\C:\\x", "")).as_deref(),
        Some("C:\\x")
    );
    assert_eq!(
        target(&link_point(TAG_MOUNT_POINT, None, "\\??\\D:\\", "D:\\")).as_deref(),
        Some("D:\\")
    );
    // A UNC substitute name stands for `\\server\share`.
    assert_eq!(
        target(&link_point(
            TAG_SYMLINK,
            Some(0),
            "\\??\\UNC\\server\\share",
            ""
        ))
        .as_deref(),
        Some("\\\\server\\share")
    );
    // Absolute targets keep their Windows form: Unpack refuses them as
    // absolute everywhere (`symlink_target_safe`).
    assert_eq!(
        target(&link_point(TAG_SYMLINK, Some(1), "\\etc", "\\etc")).as_deref(),
        Some("/etc")
    );
    assert_eq!(
        target(&link_point(TAG_SYMLINK, Some(1), "..\\..\\x", "..\\..\\x")).as_deref(),
        Some("../../x")
    );
    // WSL and NFS symbolic links.
    let mut lx = 2_u32.to_le_bytes().to_vec();
    lx.extend_from_slice(b"../usr/bin");
    assert_eq!(
        target(&point(TAG_LX_SYMLINK, &lx)).as_deref(),
        Some("../usr/bin")
    );
    let mut nfs = NFS_LNK.to_le_bytes().to_vec();
    nfs.extend_from_slice(&wide("/etc/hosts"));
    assert_eq!(target(&point(TAG_NFS, &nfs)).as_deref(), Some("/etc/hosts"));
}

#[test]
fn malformed_links_are_other_reparse_points() {
    let tag = TAG_SYMLINK;
    // A name past the data.
    let mut long = link_point(tag, Some(1), "a", "a");
    long[14] = 0xFF;
    assert_eq!(Reparse::parse(&long), Some(Reparse::Other(tag)));
    // An offset that overflows.
    let mut far = link_point(tag, Some(1), "a", "a");
    far[12..14].copy_from_slice(&u16::MAX.to_le_bytes());
    far[14..16].copy_from_slice(&u16::MAX.to_le_bytes());
    assert_eq!(Reparse::parse(&far), Some(Reparse::Other(tag)));
    // A data length past the buffer.
    let mut short = link_point(tag, Some(1), "a", "a");
    short[4..6].copy_from_slice(&u16::MAX.to_le_bytes());
    assert_eq!(Reparse::parse(&short), Some(Reparse::Other(tag)));
    // Empty targets and targets with NUL.
    assert_eq!(
        Reparse::parse(&link_point(tag, Some(1), "", "")),
        Some(Reparse::Other(tag))
    );
    assert_eq!(
        Reparse::parse(&link_point(tag, Some(1), "a\0b", "a\0b")),
        Some(Reparse::Other(tag))
    );
    assert_eq!(
        Reparse::parse(&point(TAG_LX_SYMLINK, &2_u32.to_le_bytes())),
        Some(Reparse::Other(TAG_LX_SYMLINK))
    );
    // Cut anywhere: shorter than the header is no reparse point, else a
    // reparse point of its tag; never a panic.
    let whole = link_point(tag, Some(1), "abc", "abc");
    for cut in 0..whole.len() {
        let parsed = Reparse::parse(&whole[..cut]);
        if cut < 8 {
            assert_eq!(parsed, None);
        } else {
            assert_eq!(parsed, Some(Reparse::Other(tag)), "{cut}");
        }
    }
}

#[test]
fn other_reparse_points_are_named() {
    let mut app = 3_u32.to_le_bytes().to_vec();
    for text in [
        "Package_x",
        "Package_x!App",
        "C:\\Program Files\\x.exe",
        "0",
    ] {
        app.extend_from_slice(&wide(text));
        app.extend_from_slice(&[0, 0]);
    }
    assert_eq!(
        Reparse::parse(&point(TAG_APPEXECLINK, &app)),
        Some(Reparse::AppExecLink(Some(
            "C:\\Program Files\\x.exe".into()
        )))
    );
    assert_eq!(
        Reparse::parse(&point(TAG_APPEXECLINK, &app[..30])),
        Some(Reparse::AppExecLink(None))
    );
    for subtype in [0, 0x1000, 0x7000, 0xF000] {
        assert_eq!(
            Reparse::parse(&point(TAG_CLOUD | subtype, &[0; 8])),
            Some(Reparse::Cloud)
        );
    }
    let wof = |provider: u32, algorithm: u32| {
        let body: Vec<u8> = [1, provider, 1, algorithm]
            .iter()
            .flat_map(|value: &u32| value.to_le_bytes())
            .collect();
        Reparse::parse(&point(TAG_WOF, &body))
    };
    assert_eq!(wof(2, 0), Some(Reparse::Wof(Some(WofAlgorithm::Xpress4K))));
    assert_eq!(wof(2, 1), Some(Reparse::Wof(Some(WofAlgorithm::Lzx))));
    assert_eq!(wof(2, 9), Some(Reparse::Wof(None)));
    assert_eq!(wof(1, 0), Some(Reparse::Wim));
    assert_eq!(
        Reparse::parse(&point(TAG_WOF, &[1, 0, 0])),
        Some(Reparse::Other(TAG_WOF))
    );
    assert_eq!(Reparse::parse(&point(TAG_WIM, &[])), Some(Reparse::Wim));
    assert_eq!(Reparse::parse(&point(TAG_DEDUP, &[])), Some(Reparse::Dedup));
    assert_eq!(
        Reparse::parse(&point(TAG_PROJFS, &[])),
        Some(Reparse::Projected)
    );
    assert_eq!(
        Reparse::parse(&point(0xC000_0004, b"hsm")),
        Some(Reparse::Other(0xC000_0004))
    );
    // Tags of other vendors carry a GUID before their data.
    let mut vendor = 0x0000_1234_u32.to_le_bytes().to_vec();
    vendor.extend_from_slice(&[4, 0, 0, 0]);
    vendor.extend_from_slice(&[0; 16]);
    vendor.extend_from_slice(b"data");
    assert_eq!(Reparse::parse(&vendor), Some(Reparse::Other(0x1234)));
    assert!(
        Reparse::Other(0xC000_0004)
            .note()
            .is_some_and(|note| note.contains("0xC0000004"))
    );
    assert!(Reparse::Link("x".into()).note().is_none());
}

#[test]
fn special_files_are_decoded() {
    let special = |tag: u32, body: &[u8]| match Reparse::parse(&point(tag, body)) {
        Some(Reparse::Special(special)) => Some(special),
        _ => None,
    };
    assert_eq!(special(TAG_AF_UNIX, &[]), Some(SpecialFile::Socket));
    assert_eq!(special(TAG_LX_FIFO, &[]), Some(SpecialFile::Fifo));
    assert_eq!(
        special(TAG_LX_CHR, &[]),
        Some(SpecialFile::CharDevice(None))
    );
    assert_eq!(
        special(TAG_LX_BLK, &[]),
        Some(SpecialFile::BlockDevice(None))
    );
    let mut device = NFS_CHR.to_le_bytes().to_vec();
    device.extend_from_slice(&1_u32.to_le_bytes());
    device.extend_from_slice(&3_u32.to_le_bytes());
    assert_eq!(
        special(TAG_NFS, &device),
        Some(SpecialFile::CharDevice(Some(DeviceNumber {
            major: 1,
            minor: 3
        })))
    );
    // Device numbers cut short.
    assert_eq!(special(TAG_NFS, &device[..12]), None);
    assert_eq!(
        special(TAG_NFS, &NFS_FIFO.to_le_bytes()),
        Some(SpecialFile::Fifo)
    );
    assert_eq!(
        special(TAG_NFS, &NFS_SOCK.to_le_bytes()),
        Some(SpecialFile::Socket)
    );
    assert_eq!(
        Reparse::parse(&point(TAG_NFS, &7_u64.to_le_bytes())),
        Some(Reparse::Other(TAG_NFS))
    );
}

proptest::proptest! {
    /// Any bytes give a reparse point or none, never a panic, and a target
    /// stays within the buffer's size.
    #[test]
    fn any_bytes_parse(data in proptest::collection::vec(proptest::num::u8::ANY, 0..512)) {
        if let Some(Reparse::Link(target)) = Reparse::parse(&data) {
            proptest::prop_assert!(!target.is_empty() && !target.contains('\0'));
            proptest::prop_assert!(target.len() <= 3 * data.len());
        }
    }
}
