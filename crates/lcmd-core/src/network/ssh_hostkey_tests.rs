use super::*;
use std::path::Path;

/// A real ED25519 public key and its fingerprint (`ssh-keygen -lf`).
const BLOB: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIIibuksQPDUTsPZmm2LRHabaVlVVpu5uECDY3BdZwJdW";
const FINGERPRINT: &str = "SHA256:NS3NBHS0MsU+OnQfyeH+ZrrjscRweRokQDN0u///h1E";

fn key() -> HostKey {
    HostKey {
        key_type: "ssh-ed25519".to_owned(),
        blob: BLOB.to_owned(),
    }
}

#[test]
fn fingerprints_are_the_ones_ssh_keygen_shows() {
    assert_eq!(key().fingerprint(), FINGERPRINT);
    assert_eq!(key().type_label(), "ED25519");
    let label = |kind: &str| {
        HostKey {
            key_type: kind.to_owned(),
            blob: String::new(),
        }
        .type_label()
    };
    assert_eq!(label("ecdsa-sha2-nistp256"), "ECDSA");
    assert_eq!(label("ssh-rsa"), "RSA");
    assert_eq!(label("sk-ssh-ed25519@openssh.com"), "ED25519-SK");
    assert_eq!(label("sk-ecdsa-sha2-nistp256@openssh.com"), "ECDSA-SK");
}

#[test]
fn keyscan_output_gives_each_valid_key_once() {
    let output = format!(
        "# 127.0.0.1:2222 SSH-2.0-OpenSSH_10.0\n\
         [127.0.0.1]:2222 ssh-ed25519 {BLOB}\n\
         [127.0.0.1]:2222 ssh-ed25519 {BLOB}\n\
         [127.0.0.1]:2222 ssh-rsa {BLOB}\n\
         [127.0.0.1]:2222 ssh-ed25519 not-base64!\n\
         [127.0.0.1]:2222 ssh-ed25519\n\
         \n"
    );
    // The rsa line's blob names another type: skipped.
    assert_eq!(parse_keyscan(&output), [key()]);
    assert_eq!(parse_keyscan(""), []);
}

#[test]
fn key_types_follow_host_key_algorithms() {
    let algorithms: Vec<String> = [
        "ssh-ed25519-cert-v01@openssh.com",
        "ssh-ed25519",
        "ecdsa-sha2-nistp256",
        "ecdsa-sha2-nistp384",
        "sk-ssh-ed25519@openssh.com",
        "sk-ecdsa-sha2-nistp256@openssh.com",
        "webauthn-sk-ecdsa-sha2-nistp256@openssh.com",
        "rsa-sha2-512",
        "rsa-sha2-256",
        "ssh-mldsa44-ed25519",
    ]
    .map(ToOwned::to_owned)
    .to_vec();
    assert_eq!(
        scan_types(&algorithms),
        ["ed25519", "ecdsa", "ed25519-sk", "ecdsa-sk", "rsa"]
    );
}

fn config(output: &str) -> EffectiveConfig {
    super::super::ssh::parse_effective_config(output, Path::new("/home/me"), "me")
}

#[test]
fn the_scan_plan_comes_from_ssh_g() {
    let target = SshTarget::from_uri("sftp://alice@lcmd-0123/").unwrap();
    let plan = ScanPlan::new(
        &target,
        &config(
            "host lcmd-0123\nhostname NAS.example.org\nport 2222\nhashknownhosts yes\n\
             hostkeyalgorithms ssh-ed25519,rsa-sha2-512\n\
             userknownhostsfile ~/.ssh/known_hosts /home/me/.ssh/known_hosts2\n\
             proxyjump none\nproxycommand none\n",
        ),
    )
    .unwrap();
    assert_eq!(plan.host, "NAS.example.org");
    assert_eq!(plan.port, 2222);
    assert_eq!(plan.types, ["ed25519", "rsa"]);
    assert_eq!(plan.known_hosts_name, "[nas.example.org]:2222");
    assert_eq!(
        plan.known_hosts_file,
        Path::new("/home/me/.ssh/known_hosts")
    );
    assert!(plan.hash);
    assert_eq!(
        plan.args(5),
        [
            "-T",
            "5",
            "-p",
            "2222",
            "-t",
            "ed25519,rsa",
            "--",
            "NAS.example.org"
        ]
    );

    // HostKeyAlias names the keys; port 22 is not written.
    let plan = ScanPlan::new(
        &target,
        &config(
            "hostname nas\nport 22\nhostkeyalias nas-key\n\
             userknownhostsfile \"/home/me/my hosts\" /x\n",
        ),
    )
    .unwrap();
    assert_eq!(plan.known_hosts_name, "nas-key");
    assert_eq!(plan.known_hosts_file, Path::new("/home/me/my hosts"));
    assert!(!plan.hash);
    let plan = ScanPlan::new(
        &target,
        &config("hostname nas\nport 22\nuserknownhostsfile /k\n"),
    )
    .unwrap();
    assert_eq!(plan.known_hosts_name, "nas");

    // A proxy: ssh-keyscan would ask another server.
    assert_eq!(
        ScanPlan::new(
            &target,
            &config("hostname nas\nproxyjump gate\nuserknownhostsfile /k\n")
        ),
        None
    );
    // No known_hosts file to write to.
    assert_eq!(ScanPlan::new(&target, &config("hostname nas\n")), None);
    // Only key types ssh-keyscan cannot fetch.
    assert_eq!(
        ScanPlan::new(
            &target,
            &config("hostname nas\nhostkeyalgorithms ssh-mldsa44-ed25519\nuserknownhostsfile /k\n")
        ),
        None
    );
}

fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

#[test]
fn hmac_sha1_matches_rfc_2202() {
    let digest = hmac_sha1(&[0x0b; 20], b"Hi There");
    let hex = to_hex(&digest);
    assert_eq!(hex, "b617318655057264e28bc0b6fb378c8ef146be00");
    // A key longer than a block is hashed first (RFC 2202 test case 6).
    let digest = hmac_sha1(
        &[0xaa; 80],
        b"Test Using Larger Than Block-Size Key - Hash Key First",
    );
    let hex = to_hex(&digest);
    assert_eq!(hex, "aa4ae5e15272d00e95705637ce8a3b55ed402112");
}

#[test]
fn known_hosts_lines_are_plain_or_hashed_like_ssh_keygen() {
    use base64::Engine as _;
    assert_eq!(
        known_hosts_line("[nas]:2222", &key(), None),
        format!("[nas]:2222 ssh-ed25519 {BLOB}\n")
    );
    // ssh-keygen -H made this line for nas.example.org.
    let salt: [u8; 20] = base64::engine::general_purpose::STANDARD
        .decode("tHkTAY8qikUA3kLX3ogvoaM2ABI=")
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(
        known_hosts_line("nas.example.org", &key(), Some(&salt)),
        format!(
            "|1|tHkTAY8qikUA3kLX3ogvoaM2ABI=|TBXEACZ8f3Fv8N5s6FAhAgovyR4= ssh-ed25519 {BLOB}\n"
        )
    );
    let plan = ScanPlan {
        host: "nas".to_owned(),
        port: 22,
        types: vec!["ed25519"],
        known_hosts_name: "nas".to_owned(),
        known_hosts_file: "/k".into(),
        hash: true,
    };
    let lines = known_hosts_lines(&plan, &[key(), key()]).unwrap();
    let names: Vec<&str> = lines
        .lines()
        .map(|line| line.split(' ').next().unwrap())
        .collect();
    assert_eq!(names.len(), 2);
    assert!(names.iter().all(|name| name.starts_with("|1|")));
    assert_ne!(names[0], names[1], "a fresh salt per line");
}

#[test]
fn appending_creates_private_files_and_keeps_old_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ssh").join("known_hosts");
    append_known_hosts(&path, "a ssh-ed25519 X\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
    }
    std::fs::write(&path, "old line without break").unwrap();
    append_known_hosts(&path, "b ssh-ed25519 Y\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "old line without break\nb ssh-ed25519 Y\n"
    );
}

#[test]
fn a_missing_keyscan_is_an_error() {
    let plan = ScanPlan {
        host: "127.0.0.1".to_owned(),
        port: 1,
        types: vec!["ed25519"],
        known_hosts_name: "x".to_owned(),
        known_hosts_file: "/k".into(),
        hash: false,
    };
    assert!(matches!(
        scan(
            Path::new("/nonexistent/ssh-keyscan"),
            &plan,
            Duration::from_secs(1)
        ),
        Err(ScanError::Spawn(_))
    ));
}
