use super::*;

/// Real public keys (`ssh-keygen`): two ED25519 keys and an ECDSA key.
const ED_A: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIIibuksQPDUTsPZmm2LRHabaVlVVpu5uECDY3BdZwJdW";
const ED_B: &str = "AAAAC3NzaC1lZDI1NTE5AAAAID/JuoWhc7eGYF6+5me2p2a0BArKagXaNN1q8OVkEHcj";
const ECDSA: &str = "AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBO3/F1m7GMz9LqBkPqwE+\
                     Obej8zjBrf2QWKA3EGA6UO74NRHJViCu41H/svJMvjx5UbkjlgUqL7QnQOW7ekQmI0=";

fn blob(text: &str) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(text)
        .unwrap()
}

fn files(text: &str) -> KnownHostsFiles {
    KnownHostsFiles::from_parsed(vec![(
        PathBuf::from("/home/me/.ssh/known_hosts"),
        KnownHosts::parse(text),
    )])
}

#[test]
fn names_have_the_port_in_brackets_unless_it_is_22() {
    assert_eq!(lookup_name("Example.ORG", 22), "example.org");
    assert_eq!(lookup_name("example.org", 2222), "[example.org]:2222");
    assert_eq!(lookup_name("::1", 2222), "[::1]:2222");
}

#[test]
fn a_plain_entry_makes_its_key_known_and_another_key_of_its_type_changed() {
    let known = files(&format!(
        "# comment\n\nexample.org,192.0.2.1 ssh-ed25519 {ED_A} me@laptop\n"
    ));
    assert_eq!(known.check("example.org", &blob(ED_A)), HostKeyCheck::Known);
    assert_eq!(known.check("EXAMPLE.org", &blob(ED_A)), HostKeyCheck::Known);
    assert_eq!(known.check("192.0.2.1", &blob(ED_A)), HostKeyCheck::Known);
    assert_eq!(
        known.check("example.org", &blob(ED_B)),
        HostKeyCheck::Changed {
            file: PathBuf::from("/home/me/.ssh/known_hosts"),
            line: 3
        }
    );
    // Another key type is not a change, but the dialog warns about it.
    assert_eq!(
        known.check("example.org", &blob(ECDSA)),
        HostKeyCheck::Unknown {
            other_types: vec!["ssh-ed25519".to_owned()]
        }
    );
    assert_eq!(
        known.check("other.org", &blob(ED_A)),
        HostKeyCheck::Unknown {
            other_types: Vec::new()
        }
    );
}

#[test]
fn another_port_is_another_host() {
    let known = files(&format!("[example.org]:2222 ssh-ed25519 {ED_A}\n"));
    assert_eq!(
        known.check(&lookup_name("example.org", 2222), &blob(ED_A)),
        HostKeyCheck::Known
    );
    assert!(matches!(
        known.check(&lookup_name("example.org", 22), &blob(ED_A)),
        HostKeyCheck::Unknown { .. }
    ));
    assert!(matches!(
        known.check(&lookup_name("example.org", 2223), &blob(ED_A)),
        HostKeyCheck::Unknown { .. }
    ));
}

#[test]
fn hashed_names_match_only_their_host() {
    let salt = [7_u8; 20];
    let name = crate::network::ssh_hostkey::hashed_name("[127.0.0.1]:2222", &salt);
    let known = files(&format!("{name} ssh-ed25519 {ED_A}\n"));
    assert_eq!(
        known.check("[127.0.0.1]:2222", &blob(ED_A)),
        HostKeyCheck::Known
    );
    assert!(matches!(
        known.check("[127.0.0.1]:2222", &blob(ED_B)),
        HostKeyCheck::Changed { line: 1, .. }
    ));
    assert!(matches!(
        known.check("127.0.0.1", &blob(ED_A)),
        HostKeyCheck::Unknown { .. }
    ));
    // A line written by `ssh-keygen -H` (OpenSSH 10) for ED_B.
    let line = "|1|7rdWIhJWYTrn5yr4tePcGbjlCZ8=|3QKcVw+VYkb+5k/DL1b05pL8RUM= ssh-ed25519 \
                AAAAC3NzaC1lZDI1NTE5AAAAID/JuoWhc7eGYF6+5me2p2a0BArKagXaNN1q8OVkEHcj";
    let known = files(line);
    assert_eq!(
        known.check("[127.0.0.1]:2222", &blob(ED_B)),
        HostKeyCheck::Known
    );
    assert!(matches!(
        known.check("[127.0.0.1]:2223", &blob(ED_B)),
        HostKeyCheck::Unknown { .. }
    ));
}

#[test]
fn wildcards_and_negation_work_like_ssh() {
    let known = files(&format!(
        "*.example.org,!bad.example.org ssh-ed25519 {ED_A}\nhost?? ssh-ed25519 {ED_B}\n"
    ));
    assert_eq!(
        known.check("www.example.org", &blob(ED_A)),
        HostKeyCheck::Known
    );
    assert!(matches!(
        known.check("bad.example.org", &blob(ED_A)),
        HostKeyCheck::Unknown { .. }
    ));
    assert!(matches!(
        known.check("example.org", &blob(ED_A)),
        HostKeyCheck::Unknown { .. }
    ));
    assert_eq!(known.check("host12", &blob(ED_B)), HostKeyCheck::Known);
    assert!(matches!(
        known.check("host1", &blob(ED_B)),
        HostKeyCheck::Unknown { .. }
    ));
}

#[test]
fn several_keys_of_one_type_may_be_known() {
    let known = files(&format!(
        "example.org ssh-ed25519 {ED_A}\nexample.org ssh-ed25519 {ED_B}\n"
    ));
    assert_eq!(known.check("example.org", &blob(ED_B)), HostKeyCheck::Known);
}

#[test]
fn revoked_keys_are_refused_even_when_listed() {
    let known = files(&format!(
        "example.org ssh-ed25519 {ED_A}\n@revoked * ssh-ed25519 {ED_A}\n"
    ));
    assert!(matches!(
        known.check("example.org", &blob(ED_A)),
        HostKeyCheck::Revoked { line: 2, .. }
    ));
}

#[test]
fn certificate_authorities_make_no_host_known() {
    let known = files(&format!(
        "@cert-authority *.example.org ssh-ed25519 {ED_A}\n"
    ));
    assert!(matches!(
        known.check("www.example.org", &blob(ED_A)),
        HostKeyCheck::Unknown { other_types } if other_types.is_empty()
    ));
}

#[test]
fn damaged_lines_are_skipped() {
    let text = format!(
        "example.org\nexample.org ssh-ed25519\nexample.org ssh-ed25519 not-base64!\n\
         example.org ssh-rsa {ED_A}\n@unknown example.org ssh-ed25519 {ED_A}\n\
         |1|bad|bad ssh-ed25519 {ED_A}\n|1||AAAA ssh-ed25519 {ED_A}\n, ssh-ed25519 {ED_A}\n\
         ! ssh-ed25519 {ED_A}\n{long} ssh-ed25519 {ED_A}\n",
        long = "a".repeat(MAX_LINE + 1),
    );
    assert_eq!(KnownHosts::parse(&text), KnownHosts::default());
}

#[test]
fn the_check_uses_every_file_in_order() {
    let known = KnownHostsFiles::from_parsed(vec![
        (
            PathBuf::from("user"),
            KnownHosts::parse(&format!("example.org ssh-ed25519 {ED_B}\n")),
        ),
        (
            PathBuf::from("global"),
            KnownHosts::parse(&format!("example.org ssh-ed25519 {ED_A}\n")),
        ),
    ]);
    assert_eq!(known.check("example.org", &blob(ED_A)), HostKeyCheck::Known);
    assert_eq!(
        known.check("example.org", &blob(ECDSA)),
        HostKeyCheck::Unknown {
            other_types: vec!["ssh-ed25519".to_owned()]
        }
    );
}

#[test]
fn files_are_read_with_limits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("known_hosts");
    assert_eq!(KnownHosts::read(&path).unwrap(), KnownHosts::default());
    let mut bytes = format!("example.org ssh-ed25519 {ED_A}\n").into_bytes();
    bytes.extend_from_slice(b"\xff\xfe broken\n");
    std::fs::write(&path, bytes).unwrap();
    let read = KnownHostsFiles::read(std::slice::from_ref(&path));
    assert_eq!(read.check("example.org", &blob(ED_A)), HostKeyCheck::Known);
}

#[test]
fn blob_types_are_read_from_the_blob() {
    assert_eq!(blob_key_type(&blob(ED_A)), Some("ssh-ed25519"));
    assert_eq!(blob_key_type(&blob(ECDSA)), Some("ecdsa-sha2-nistp256"));
    assert_eq!(blob_key_type(&[]), None);
    assert_eq!(blob_key_type(&[0xff, 0xff, 0xff, 0xff, b'a']), None);
    assert_eq!(blob_key_type(&[0, 0, 0, 1, b' ']), None);
}

#[test]
fn glob_matches_like_ssh_patterns() {
    assert!(glob(b"*", b""));
    assert!(glob(b"*", b"anything"));
    assert!(glob(b"a*c", b"abbbc"));
    assert!(glob(b"a?c", b"abc"));
    assert!(!glob(b"a?c", b"ac"));
    assert!(glob(b"*.org", b"x.y.org"));
    assert!(!glob(b"*.org", b"x.org.com"));
    assert!(glob(b"**a**", b"bab"));
    assert!(!glob(b"", b"a"));
}

proptest::proptest! {
    #[test]
    fn parsing_and_checking_never_panic(text in ".{0,400}", name in ".{0,40}") {
        let known = files(&text);
        let _ = known.check(&name, &blob(ED_A));
        let _ = known.check(&name, &[]);
        let _ = known.known_types(&name);
    }

    #[test]
    fn a_hashed_line_matches_exactly_its_name(
        name in "[a-z0-9.:\\[\\]-]{1,30}",
        other in "[a-z0-9.:\\[\\]-]{1,30}",
        salt in proptest::array::uniform20(proptest::prelude::any::<u8>()),
    ) {
        let line = crate::network::ssh_hostkey::known_hosts_line(
            &name,
            &crate::network::ssh_hostkey::HostKey {
                key_type: "ssh-ed25519".to_owned(),
                blob: ED_A.to_owned(),
            },
            Some(&salt),
        );
        let known = files(&line);
        proptest::prop_assert_eq!(known.check(&name, &blob(ED_A)), HostKeyCheck::Known);
        if other != name {
            let unknown = matches!(
                known.check(&other, &blob(ED_A)),
                HostKeyCheck::Unknown { .. }
            );
            proptest::prop_assert!(unknown);
        }
    }

    #[test]
    fn a_literal_pattern_matches_only_itself(
        name in "[a-z0-9.-]{1,30}",
        other in "[a-z0-9.-]{1,30}",
    ) {
        proptest::prop_assert!(glob(name.as_bytes(), name.as_bytes()));
        proptest::prop_assert_eq!(glob(name.as_bytes(), other.as_bytes()), name == other);
    }
}

#[test]
fn the_lines_naming_a_server_are_found() {
    let dir = std::env::temp_dir().join(format!("lcmd-kh-lines-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("known_hosts");
    std::fs::write(
        &file,
        format!(
            "# nas\nother ssh-ed25519 {ED_A}\n@revoked nas ssh-ed25519 {ED_A}\n\
             NAS,192.0.2.1 ssh-ed25519 {ED_B}\n[nas]:2222 ssh-ed25519 {ED_A}\n"
        ),
    )
    .unwrap();
    let files = [dir.join("missing"), file.clone()];
    assert_eq!(lines_naming(&files, "nas"), vec![(file.clone(), 4)]);
    assert_eq!(lines_naming(&files, "[nas]:2222"), vec![(file.clone(), 5)]);
    assert_eq!(
        lines_naming(&files, "unknown"),
        [] as [(std::path::PathBuf, usize); 0]
    );
    let _ = std::fs::remove_dir_all(&dir);
}
