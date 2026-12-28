//! Throwaway vsftpd and `ProFTPD` servers, run as the test user on a free port
//! of 127.0.0.1 with their files in a temporary folder. The tests skip
//! (printing why) where a server is not installed: tools/test-container has
//! vsftpd in both images and `ProFTPD` in the one of the minimum platform.

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::TempFolder;
use super::certificate::Certificate;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Vsftpd,
    ProFtpd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protection {
    None,
    Tls,
    Tls13,
}

pub struct Real {
    child: Child,
    folder: TempFolder,
    pub kind: Kind,
    pub port: u16,
    pub certificate: Certificate,
}

fn id(what: &str) -> String {
    let output = Command::new("id").arg(what).output().unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

impl Real {
    /// `None`: not installed here.
    pub fn start(kind: Kind, protection: Protection) -> Option<Self> {
        // The port is free when it is chosen, but a connection or a server of
        // another test may take it before this server does.
        let mut output = String::new();
        for _ in 0..10 {
            match Self::start_once(kind, protection)? {
                Ok(server) => return Some(server),
                Err(why) => output.push_str(&why),
            }
        }
        panic!("{kind:?} does not start: {output}");
    }

    /// `Some(Err(_))`: the server ended, with what it said.
    fn start_once(kind: Kind, protection: Protection) -> Option<Result<Self, String>> {
        let program = match kind {
            Kind::Vsftpd => ["/usr/sbin/vsftpd", "/usr/bin/vsftpd"],
            Kind::ProFtpd => ["/usr/sbin/proftpd", "/usr/bin/proftpd"],
        }
        .into_iter()
        .find(|path| fs::exists(path).unwrap_or(false));
        let Some(program) = program else {
            println!("skipped: {kind:?} is not installed");
            return None;
        };
        if kind == Kind::ProFtpd && id("-gn").parse::<u32>().is_ok() {
            println!("skipped: {kind:?} needs a group with a name");
            return None;
        }
        let folder = TempFolder::new("real");
        let base = folder.0.display().to_string();
        fs::create_dir(folder.0.join("root")).unwrap();
        fs::create_dir(folder.0.join("empty")).unwrap();
        let certificate = Certificate::new("Test");
        let (public, key) = certificate.pem();
        fs::write(folder.0.join("both.pem"), format!("{key}{public}")).unwrap();
        fs::write(folder.0.join("key.pem"), key).unwrap();
        fs::set_permissions(folder.0.join("key.pem"), PermissionsExt::from_mode(0o600)).unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let config = folder.0.join("server.conf");
        let text = match kind {
            Kind::Vsftpd => vsftpd(&base, port, protection),
            Kind::ProFtpd => proftpd(&base, port, protection),
        };
        fs::write(&config, text).unwrap();
        let mut command = Command::new(program);
        if kind == Kind::ProFtpd {
            command.args(["-n", "-c"]);
        }
        let log = fs::File::create(folder.0.join("output")).unwrap();
        let child = command
            .arg(&config)
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let mut server = Self {
            child,
            folder,
            kind,
            port,
            certificate,
        };
        let limit = Instant::now() + Duration::from_secs(10);
        while !greets(port, &greeting(kind, &base)) {
            if server.child.try_wait().unwrap().is_some() {
                return Some(Err(server.output()));
            }
            assert!(
                Instant::now() < limit,
                "{kind:?} does not answer: {}",
                server.output()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        Some(Ok(server))
    }

    pub fn output(&self) -> String {
        ["output", "log", "tls.log"]
            .iter()
            .filter_map(|name| fs::read(self.folder.0.join(name)).ok())
            .map(|text| String::from_utf8_lossy(&text).into_owned())
            .collect()
    }

    /// The folder a login starts in. (Only root could make it all there is:
    /// the servers show the file system of the container.)
    pub fn root(&self) -> PathBuf {
        self.folder.0.join("root")
    }

    /// The address of [`Self::root`].
    pub fn uri(&self, scheme: &str) -> String {
        format!(
            "{scheme}://127.0.0.1:{}{}",
            self.port,
            self.root().display()
        )
    }
}

/// What the server with its files in `base` greets with, so that it cannot be
/// taken for the server of another test. The client knows vsftpd by its name in
/// the greeting (`session.rs`).
fn greeting(kind: Kind, base: &str) -> String {
    format!("{kind:?} {base} ready")
}

/// Whether the server that greets with `greeting` listens on `port`. (A
/// connection alone does not say so: another server may have the port, and
/// a socket can even be connected to itself.)
fn greets(port: u16, greeting: &str) -> bool {
    let Ok(stream) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let mut line = String::new();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .is_ok()
        && BufReader::new(stream).read_line(&mut line).is_ok()
        && line.contains(greeting)
}

impl Drop for Real {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn vsftpd(base: &str, port: u16, protection: Protection) -> String {
    let user = id("-un");
    let tls = match protection {
        Protection::None => String::new(),
        Protection::Tls | Protection::Tls13 => format!(
            "ssl_enable=YES\nallow_anon_ssl=YES\nforce_anon_data_ssl=YES\n\
             force_anon_logins_ssl=YES\nrequire_ssl_reuse=YES\n\
             rsa_cert_file={base}/both.pem\n{}",
            if protection == Protection::Tls13 {
                "ssl_tlsv12=NO\nssl_tlsv13=YES\n"
            } else {
                ""
            }
        ),
    };
    format!(
        "listen=YES\nlisten_address=127.0.0.1\nlisten_port={port}\nbackground=NO\n\
         run_as_launching_user=YES\nftp_username={user}\nanonymous_enable=YES\n\
         local_enable=NO\nno_anon_password=YES\nanon_root={base}/root\n\
         anon_upload_enable=YES\nanon_mkdir_write_enable=YES\n\
         anon_other_write_enable=YES\nanon_world_readable_only=NO\nwrite_enable=YES\n\
         allow_writeable_chroot=YES\nanon_umask=022\nseccomp_sandbox=NO\n\
         secure_chroot_dir={base}/empty\nxferlog_enable=YES\n\
         vsftpd_log_file={base}/log\nftpd_banner={}\n{tls}",
        greeting(Kind::Vsftpd, base)
    )
}

fn proftpd(base: &str, port: u16, protection: Protection) -> String {
    // "secret", as `openssl passwd -1 -salt lcmdtest secret` gives it.
    let hash = Command::new("openssl")
        .args(["passwd", "-1", "-salt", "lcmdtest", "secret"])
        .output()
        .unwrap()
        .stdout;
    let users = format!(
        "tester:{}:{}:{}::{base}/root:/bin/sh\n",
        String::from_utf8(hash).unwrap().trim(),
        id("-u"),
        id("-g")
    );
    let (user, group) = (id("-un"), id("-gn"));
    let file = format!("{base}/users");
    fs::write(&file, users).unwrap();
    fs::set_permissions(&file, PermissionsExt::from_mode(0o600)).unwrap();
    let tls = match protection {
        Protection::None => String::new(),
        Protection::Tls | Protection::Tls13 => format!(
            "TLSEngine on\nTLSLog {base}/tls.log\nTLSRequired on\nTLSVerifyClient off\n\
             TLSECCertificateFile {base}/both.pem\nTLSECCertificateKeyFile {base}/key.pem\n{}",
            if protection == Protection::Tls13 {
                "TLSProtocol TLSv1.3\n"
            } else {
                ""
            }
        ),
    };
    format!(
        "ModulePath /usr/lib/proftpd\nLoadModule mod_tls.c\nLoadModule mod_xfer.c\n\
         LoadModule mod_ls.c\nUser {user}\nGroup {group}\n\
         ServerType standalone\nServerName test\nDefaultAddress 127.0.0.1\nPort {port}\n\
         AuthUserFile {file}\nAuthOrder mod_auth_file.c\nAuthPAM off\nRequireValidShell off\n\
         UseFtpUsers off\nWtmpLog off\nPidFile {base}/pid\nScoreboardFile {base}/board\n\
         SystemLog {base}/log\nTransferLog none\nAllowOverwrite on\nAllowStoreRestart on\n\
         UseReverseDNS off\nUseIPv6 off\nServerIdent on \"{}\"\n{tls}",
        greeting(Kind::ProFtpd, base)
    )
}
