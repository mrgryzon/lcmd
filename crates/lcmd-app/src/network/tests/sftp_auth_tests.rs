//! GUI tests of SSH logins of SFTP locations through `GVfs`, against a
//! throwaway OpenSSH server each test starts as the normal user on a random
//! local port, with its own host keys, user keys, `known_hosts` and (where a
//! test needs one) its own SSH agent. Never the developer's `~/.ssh`, agent
//! or a real server: the tests refuse to run unless the home directory `ssh`
//! uses is the throwaway one of `tools/test-in-container.sh`, and the agent
//! socket is the one that script sets (`SSH_AUTH_SOCK` in the session, so
//! that the session's `GVfs` daemon sees the test agent).
//!
//! Each test is ignored and must run in its own process on an isolated X11
//! display: `tools/test-in-container.sh --ignored --filter sftp_auth`.
#![allow(clippy::unused_self)]

use crate::tests::patience::PATIENCE;
use std::{
    cell::RefCell,
    fmt::Write as _,
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    rc::Rc,
    time::{Duration, Instant},
};

use crate::network::net_locations::EditForm;
use adw::prelude::*;
use gtk::prelude::*;
use lcmd_core::network::ssh as core_ssh;
use lcmd_core::network::{CredentialMode, CredentialStorage, NetworkLocation, Secret};
use lcmd_core::{AppState, ConfigStore, LoadState, Location, Side};
use libadwaita as adw;

use crate::dialogs::question_dialog::QuestionDialog;
use crate::network::MountFailure;
use crate::window::{LcmdWindow, WindowOptions};

const PASSPHRASE: &str = "lcmd test passphrase";

struct Harness {
    window: LcmdWindow,
    directory: PathBuf,
    _app: adw::Application,
}

impl Harness {
    fn new(id: &str) -> Self {
        adw::init().unwrap();
        gio::resources_register_include!("lcmd.gresource").unwrap();
        let provider = gtk::CssProvider::new();
        provider.load_from_resource("/io/github/mrgryzon/lcmd/style.css");
        gtk::style_context_add_provider_for_display(
            &gtk::gdk::Display::default().unwrap(),
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        let app = adw::Application::builder()
            .application_id(format!("io.github.mrgryzon.lcmd.{id}"))
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let directory = std::env::temp_dir().join(format!("lcmd-{id}-{}", std::process::id()));
        let work = directory.join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(directory.join("config")).unwrap();
        crate::network::credentials::disable_keyring();
        crate::network::credentials::use_test_key_store();
        crate::network::credentials::set_config_dir(Some(directory.join("config")));
        let mut store = ConfigStore::open(Some(&directory.join("config"))).unwrap();
        store.config_mut().network.credential_storage = CredentialStorage::Automatic;
        store.config_mut().network.connect_timeout_seconds = 30;
        store.save().unwrap();
        let config = store.config().clone();
        let window = LcmdWindow::new(
            &app,
            AppState::new(Location::local(&work), Location::local(&work)),
            WindowOptions {
                show_parent: true,
                parallelism: 1,
                config,
                config_store: Rc::new(RefCell::new(Some(store))),
            },
        );
        window.set_default_size(1100, 800);
        window.present();
        let harness = Self {
            window,
            directory,
            _app: app,
        };
        harness.wait("window mapped", &|| harness.window.is_mapped());
        assert!(
            crate::network::available(),
            "GVfs network backends are unavailable"
        );
        crate::network::ssh::ASKED.set((0, 0));
        harness
    }

    fn wait(&self, what: &str, condition: &dyn Fn() -> bool) {
        wait_for(what, condition);
    }

    fn pump(duration: Duration) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + duration;
        while Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The question dialog on top of the window, if any.
    fn question(&self) -> Option<QuestionDialog> {
        adw::prelude::AdwApplicationWindowExt::visible_dialog(&self.window)
            .and_downcast::<QuestionDialog>()
    }

    fn wait_question(&self, heading: &str) -> QuestionDialog {
        self.wait(heading, &|| {
            self.question()
                .is_some_and(|dialog| dialog.heading().as_deref() == Some(heading))
        });
        self.question().unwrap()
    }

    /// Mounts `uri` like a saved location and waits for the result.
    fn mount(&self, uri: &str) -> Result<(), MountFailure> {
        let location = NetworkLocation::new("SSH test", uri).unwrap();
        self.mount_location(&location)
    }

    fn mount_location(&self, location: &NetworkLocation) -> Result<(), MountFailure> {
        let result = Rc::new(RefCell::new(None));
        let slot = result.clone();
        let _cancel = crate::network::mount_location(&self.window, &self.window, location, {
            move |outcome| *slot.borrow_mut() = Some(outcome)
        });
        self.wait("mount result", &|| result.borrow().is_some());
        result.borrow_mut().take().unwrap()
    }

    /// Starts mounting `uri` without waiting (a dialog will ask).
    fn mount_later(&self, uri: &str) -> Rc<RefCell<Option<Result<(), MountFailure>>>> {
        let location = NetworkLocation::new("SSH test", uri).unwrap();
        let result = Rc::new(RefCell::new(None));
        let slot = result.clone();
        let _cancel = crate::network::mount_location(&self.window, &self.window, &location, {
            move |outcome| *slot.borrow_mut() = Some(outcome)
        });
        result
    }

    fn wait_result(
        &self,
        result: &Rc<RefCell<Option<Result<(), MountFailure>>>>,
    ) -> Result<(), MountFailure> {
        self.wait("mount result", &|| result.borrow().is_some());
        result.borrow_mut().take().unwrap()
    }

    fn navigate(&self, side: Side, uri: &str) {
        crate::network::navigate_to(&self.window, side, uri);
        self.wait("remote listing", &|| {
            self.window.with_active_tab(side, |tab| {
                matches!(tab.load, LoadState::Loaded { .. }) && tab.location == remote(uri)
            })
        });
    }

    fn close_dialogs(&self) {
        while let Some(dialog) = self.question() {
            dialog.respond("close");
            Self::pump(Duration::from_millis(100));
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        crate::network::ssh::set_test_askpass(None);
        crate::network::ssh::set_test_keyscan(None);
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

/// Light and dark screenshots (with `LCMD_SHOT_DIR`).
fn screenshots(name: &str) {
    if std::env::var_os("LCMD_SHOT_DIR").is_none() {
        return;
    }
    let style = adw::StyleManager::default();
    crate::places::gui_tests::places_tests::screenshot(&format!("{name}-light"));
    style.set_color_scheme(adw::ColorScheme::ForceDark);
    crate::places::gui_tests::places_tests::screenshot(&format!("{name}-dark"));
    style.set_color_scheme(adw::ColorScheme::Default);
}

fn remote(uri: &str) -> Location {
    Location::Remote {
        uri: uri.to_owned(),
    }
}

fn wait_for(what: &str, condition: &dyn Fn() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + PATIENCE;
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Whether `uri` is mounted.
fn mounted(uri: &str) -> bool {
    lcmd_gio::file_for_uri(uri)
        .find_enclosing_mount(None::<&gio::Cancellable>)
        .is_ok()
}

/// Unmounts `uri` (if mounted) and waits until it is gone.
fn unmount(uri: &str) {
    let Ok(mount) = lcmd_gio::file_for_uri(uri).find_enclosing_mount(None::<&gio::Cancellable>)
    else {
        return;
    };
    let done = Rc::new(RefCell::new(false));
    let flag = done.clone();
    mount.unmount_with_operation(
        gio::MountUnmountFlags::FORCE,
        None::<&gio::MountOperation>,
        None::<&gio::Cancellable>,
        move |_| *flag.borrow_mut() = true,
    );
    wait_for("unmounted", &|| *done.borrow());
    wait_for("mount gone", &|| !mounted(uri));
}

/// The option with which `GVfs` runs `ssh`: the mounts of one server and
/// user, under any host name, share one connection through this socket.
fn control_path() -> String {
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap();
    format!("-oControlPath={runtime}/gvfsd-sftp/%C")
}

/// The host of the URI of an SFTP share.
fn host(uri: &str) -> &str {
    uri.trim_start_matches("sftp://")
        .split('/')
        .next()
        .unwrap_or_default()
}

/// [`unmount`], then waits until the shared connection is gone: `GVfs`'s
/// `ssh` can outlive the mount, and the next mount of that server would get
/// in through it without a login. Not while another share of the server is
/// mounted.
fn unmount_and_log_out(uri: &str) {
    unmount(uri);
    wait_for("the ssh connection to end", &|| {
        !Command::new("ssh")
            .arg(control_path())
            .args(["-O", "check", host(uri)])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success()
    });
}

/// Keeps the shared connection to the mounted `uri` open for a moment after
/// this returns, as an `ssh` of `GVfs` that is slow to end does.
fn keep_connection_for_a_moment(uri: &str) {
    let mut holder = Command::new("ssh")
        .arg(control_path())
        .args(["-oControlMaster=no", "-s", host(uri), "sftp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // SFTP's greeting: an answer means the session is open.
    let greeting = [0, 0, 0, 5, 1, 0, 0, 0, 3];
    holder.stdin.as_mut().unwrap().write_all(&greeting).unwrap();
    let answer = holder.stdout.as_mut().unwrap();
    std::io::Read::read_exact(answer, &mut [0; 4]).unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(500));
        drop(holder.stdin.take());
        let _ = holder.wait();
    });
}

fn widgets(root: &gtk::Widget, found: &mut Vec<gtk::Widget>) {
    found.push(root.clone());
    let mut child = root.first_child();
    while let Some(widget) = child {
        widgets(&widget, found);
        child = widget.next_sibling();
    }
}

fn all_widgets(root: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    let mut found = Vec::new();
    widgets(root.upcast_ref(), &mut found);
    found
}

fn labels(dialog: &QuestionDialog) -> Vec<String> {
    all_widgets(dialog)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
        .filter(WidgetExt::is_visible)
        .map(|label| label.text().to_string())
        .collect()
}

/// The answers of a question dialog: (id, label), left to right.
fn responses(dialog: &QuestionDialog) -> Vec<(String, String)> {
    all_widgets(dialog)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .filter(|button| dialog.has_response(&button.widget_name()))
        .map(|button| {
            (
                button.widget_name().to_string(),
                button
                    .label()
                    .map(|label| label.to_string())
                    .unwrap_or_default(),
            )
        })
        .collect()
}

fn password_entry(dialog: &QuestionDialog) -> gtk::PasswordEntry {
    all_widgets(dialog)
        .into_iter()
        .find_map(|widget| widget.downcast::<gtk::PasswordEntry>().ok())
        .expect("passphrase entry")
}

fn check_button(dialog: &QuestionDialog, label: &str) -> gtk::CheckButton {
    all_widgets(dialog)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::CheckButton>().ok())
        .find(|button| button.label().as_deref() == Some(label))
        .unwrap_or_else(|| panic!("check button {label}"))
}

const ADD_TO_AGENT: &str = "_Add the key to the SSH agent";

/// The check of the passphrase box, if it has one.
fn agent_check(dialog: &QuestionDialog) -> Option<gtk::CheckButton> {
    all_widgets(dialog)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::CheckButton>().ok())
        .find(|button| button.label().as_deref() == Some(ADD_TO_AGENT))
}

fn keep_choice(dialog: &QuestionDialog) -> gtk::DropDown {
    all_widgets(dialog)
        .into_iter()
        .find_map(|widget| widget.downcast::<gtk::DropDown>().ok())
        .expect("Keep the key")
}

/// The passphrase box: types `passphrase`, sets the check (`None`: as it is)
/// and unlocks.
fn unlock(dialog: &QuestionDialog, passphrase: &str, add: Option<bool>) {
    if let Some(add) = add {
        agent_check(dialog).expect("the check").set_active(add);
    }
    password_entry(dialog).set_text(passphrase);
    dialog.respond("unlock");
}

fn toasts(window: &LcmdWindow) -> Vec<String> {
    fn find(widget: &gtk::Widget, inside: bool, found: &mut Vec<String>) {
        let inside = inside || widget.css_name() == "toast";
        if inside && let Some(label) = widget.downcast_ref::<gtk::Label>() {
            found.push(label.text().to_string());
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            find(&current, inside, found);
            child = current.next_sibling();
        }
    }
    let mut found = Vec::new();
    find(window.upcast_ref(), false, &mut found);
    found
}

fn wait_toast(harness: &Harness, start: &str) {
    harness.wait(start, &|| {
        toasts(&harness.window)
            .iter()
            .any(|text| text.starts_with(start))
    });
}

/// Takes every key out of the test's agent.
fn clear_agent() {
    let status = Command::new("ssh-add")
        .arg("-D")
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

/// Locks the test's agent: it answers, and refuses every key.
fn lock_agent(dir: &Path) {
    let askpass = dir.join("lock-askpass");
    std::fs::write(&askpass, "#!/bin/sh\necho locked\n").unwrap();
    std::fs::set_permissions(&askpass, std::fs::Permissions::from_mode(0o700)).unwrap();
    let status = Command::new("ssh-add")
        .arg("-x")
        .env("SSH_ASKPASS", &askpass)
        .env("SSH_ASKPASS_REQUIRE", "force")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

/// No file of the configuration holds the passphrase.
fn assert_passphrase_not_written(harness: &Harness) {
    let text = saved_texts(&harness.directory.join("config"));
    assert!(!text.contains(PASSPHRASE), "{text}");
}

fn run(program: &str, args: &[&str]) {
    let status = Command::new(program).args(args).status().unwrap();
    assert!(status.success(), "{program} {args:?}");
}

/// The home directory `ssh` uses (the user database's, not `$HOME`).
fn ssh_home() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata("/proc/self").ok()?.uid();
    std::fs::read_to_string("/etc/passwd")
        .ok()?
        .lines()
        .find_map(|line| {
            let fields: Vec<&str> = line.split(':').collect();
            (fields.get(2)?.parse::<u32>().ok()? == uid)
                .then(|| PathBuf::from(fields.get(5).copied().unwrap_or_default()))
        })
}

/// Starts the test server on `port` with the host keys `host_keys` (files
/// in `dir`) and waits until it listens.
fn spawn_sshd(dir: &Path, port: u16, host_keys: &[&str]) -> Child {
    let mut config = format!("Port {port}\nListenAddress 127.0.0.1\n");
    for key in host_keys {
        let _ = writeln!(config, "HostKey {}/{key}", dir.display());
    }
    let _ = write!(
        config,
        "AuthorizedKeysFile {dir}/authorized_keys\nPasswordAuthentication no\n\
         KbdInteractiveAuthentication no\nUsePAM no\nStrictModes no\nPidFile none\n\
         Subsystem sftp internal-sftp\n",
        dir = dir.display()
    );
    // OpenSSH 9.8 and newer penalise 127.0.0.1 for connections that end
    // before logging in (the readiness probe below, a refused host key) and
    // reset the next one; the test image's sshd knows the option.
    config.push_str("PerSourcePenalties no\n");
    std::fs::write(dir.join("sshd_config"), config).unwrap();
    let sshd_program = ["/usr/bin/sshd", "/usr/sbin/sshd"]
        .into_iter()
        .find(|path| Path::new(path).exists())
        .expect("sshd is installed in the test image");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("sshd.log"))
        .unwrap();
    let sshd = Command::new(sshd_program)
        .arg("-D")
        .arg("-e")
        .arg("-f")
        .arg(dir.join("sshd_config"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + PATIENCE;
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "sshd did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    sshd
}

/// A throwaway OpenSSH server with its keys, and the `~/.ssh/config` that
/// points `ssh` at it under the host names `<prefix>-*`.
struct Ssh {
    dir: PathBuf,
    prefix: String,
    port: u16,
    sshd: Child,
    agent: Option<Child>,
    config_file: PathBuf,
    known_hosts: PathBuf,
    askpass: PathBuf,
    mounted: RefCell<Vec<String>>,
}

impl Ssh {
    /// Starts the server, or returns `None` (printing why) when `ssh`'s home
    /// is not the throwaway one: then this is not a run of
    /// tools/test-in-container.sh and the real `~/.ssh` must not be touched.
    fn start(name: &str) -> Option<Self> {
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        let throwaway = ssh_home().is_some_and(|ssh_home| {
            std::fs::canonicalize(&ssh_home).ok() == std::fs::canonicalize(&home).ok()
        }) && std::fs::read_dir(&home).is_ok()
            && home.starts_with("/tmp");
        if !throwaway {
            eprintln!(
                "skipped: ssh's home directory is not the throwaway HOME of \
                 tools/test-in-container.sh"
            );
            return None;
        }
        let socket = std::env::var("SSH_AUTH_SOCK").ok();
        assert!(
            socket
                .as_deref()
                .is_some_and(|socket| Path::new(socket).starts_with(&home)),
            "SSH_AUTH_SOCK must be the test agent socket under the throwaway HOME: {socket:?}"
        );
        let dir = std::env::temp_dir().join(format!("lcmd-sshd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let key = |file: &str, passphrase: &str| {
            run(
                "ssh-keygen",
                &[
                    "-q",
                    "-t",
                    "ed25519",
                    "-N",
                    passphrase,
                    "-C",
                    file,
                    "-f",
                    dir.join(file).to_str().unwrap(),
                ],
            );
        };
        key("host_key", "");
        key("other_host_key", "");
        run(
            "ssh-keygen",
            &[
                "-q",
                "-t",
                "ecdsa",
                "-N",
                "",
                "-f",
                dir.join("ecdsa_host_key").to_str().unwrap(),
            ],
        );
        key("user_key", "");
        key("encrypted_key", PASSPHRASE);
        key("stray_key", "");
        let mut authorized = std::fs::read_to_string(dir.join("user_key.pub")).unwrap();
        authorized.push_str(&std::fs::read_to_string(dir.join("encrypted_key.pub")).unwrap());
        std::fs::write(dir.join("authorized_keys"), authorized).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let sshd = spawn_sshd(&dir, port, &["host_key"]);
        let ssh_dir = home.join(".ssh");
        std::fs::create_dir_all(&ssh_dir).unwrap();
        std::fs::set_permissions(&ssh_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        // ssh-add and ssh-keygen read the passphrase from lcmd's askpass
        // mode, which the test binary cannot provide: this does the same.
        let askpass = dir.join("askpass");
        std::fs::write(&askpass, "#!/bin/sh\nhead -n 1\n").unwrap();
        std::fs::set_permissions(&askpass, std::fs::Permissions::from_mode(0o700)).unwrap();
        crate::network::ssh::set_test_askpass(Some(askpass.clone()));
        let ssh = Self {
            known_hosts: dir.join("known_hosts"),
            dir,
            prefix: format!("lcmd-{name}"),
            port,
            sshd,
            agent: None,
            config_file: ssh_dir.join("config"),
            askpass,
            mounted: RefCell::new(Vec::new()),
        };
        ssh.configure("user_key");
        Some(ssh)
    }

    fn key(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Restarts the server with other host keys (same port).
    fn restart(&mut self, host_keys: &[&str]) {
        let _ = self.sshd.kill();
        let _ = self.sshd.wait();
        let deadline = Instant::now() + PATIENCE;
        while std::net::TcpStream::connect(("127.0.0.1", self.port)).is_ok() {
            assert!(Instant::now() < deadline, "sshd did not stop");
            std::thread::sleep(Duration::from_millis(50));
        }
        self.sshd = spawn_sshd(&self.dir, self.port, host_keys);
    }

    /// Adds `lines` to the `Host <prefix>-*` block of `~/.ssh/config`.
    fn configure_with(&self, key: &str, lines: &str) {
        self.configure(key);
        let mut config = std::fs::read_to_string(&self.config_file).unwrap();
        config.push_str(lines);
        std::fs::write(&self.config_file, config).unwrap();
    }

    /// `~/.ssh/config` for the locations with a key file, whose aliases
    /// (`lcmd-<id>`) are no `<prefix>-*` host: every host uses this server's
    /// `known_hosts` and no password. `include`: start with lcmd's Include
    /// line, as if the user had agreed before.
    fn configure_for_aliases(&self, include: bool) {
        let mut config = String::new();
        if include {
            config.push_str(lcmd_core::network::ssh_alias::INCLUDE_LINE);
            config.push_str("\n\n");
        }
        let _ = write!(
            config,
            "Host *\n  UserKnownHostsFile {known_hosts}\n  GlobalKnownHostsFile /dev/null\n  \
             PasswordAuthentication no\n  KbdInteractiveAuthentication no\n",
            known_hosts = self.known_hosts.display(),
        );
        std::fs::write(&self.config_file, config).unwrap();
    }

    /// Puts the server's host key into `known_hosts` under its address.
    fn trust_address(&self) {
        let public = std::fs::read_to_string(self.key("host_key.pub")).unwrap();
        let mut fields = public.split_whitespace();
        let line = format!(
            "[127.0.0.1]:{} {} {}\n",
            self.port,
            fields.next().unwrap(),
            fields.next().unwrap()
        );
        std::fs::write(&self.known_hosts, line).unwrap();
    }

    /// The fingerprint `ssh-keygen -lf` shows for the public key `name`.
    fn fingerprint(&self, name: &str) -> String {
        let output = Command::new("ssh-keygen")
            .arg("-lf")
            .arg(self.key(&format!("{name}.pub")))
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_owned()
    }

    /// A saved location for this server with the key file `key`.
    fn key_location(&self, key: &Path, identities_only: bool) -> NetworkLocation {
        let mut location =
            NetworkLocation::new("Key file test", &format!("sftp://127.0.0.1:{}/", self.port))
                .unwrap();
        location.key_file = Some(key.display().to_string());
        location.identities_only = identities_only;
        let uri = lcmd_core::network::ssh_alias::location_mount_uri(&location);
        self.mounted.borrow_mut().push(uri);
        location
    }

    /// Writes `~/.ssh/config`: the hosts `<prefix>-*` are this server, with
    /// the key file `key` only.
    fn configure(&self, key: &str) {
        self.configure_path(&self.key(key));
    }

    fn configure_path(&self, key: &Path) {
        let config = format!(
            "Host {prefix}-*\n  HostName 127.0.0.1\n  Port {port}\n  HostKeyAlias {prefix}-host\n  \
             UserKnownHostsFile {known_hosts}\n  GlobalKnownHostsFile /dev/null\n  \
             IdentityFile {key}\n  IdentitiesOnly yes\n  PasswordAuthentication no\n  \
             KbdInteractiveAuthentication no\n",
            prefix = self.prefix,
            port = self.port,
            known_hosts = self.known_hosts.display(),
            key = key.display(),
        );
        std::fs::write(&self.config_file, config).unwrap();
    }

    /// Puts `host_key` (the server's, or another one) into `known_hosts`.
    fn trust(&self, host_key: &str) {
        let public = std::fs::read_to_string(self.key(&format!("{host_key}.pub"))).unwrap();
        let mut fields = public.split_whitespace();
        let line = format!(
            "{}-host {} {}\n",
            self.prefix,
            fields.next().unwrap(),
            fields.next().unwrap()
        );
        std::fs::write(&self.known_hosts, line).unwrap();
    }

    /// The URI of host `name` of this server (one `GVfs` mount each).
    fn uri(&self, name: &str) -> String {
        let uri = format!("sftp://{}-{name}/", self.prefix);
        self.mounted.borrow_mut().push(uri.clone());
        uri
    }

    /// Starts this test's own agent at `SSH_AUTH_SOCK`.
    fn start_agent(&mut self) {
        let socket = std::env::var("SSH_AUTH_SOCK").unwrap();
        let _ = std::fs::remove_file(&socket);
        self.start_agent_at(Path::new(&socket));
    }

    fn start_agent_at(&mut self, socket: &Path) {
        let agent = Command::new("ssh-agent")
            .arg("-D")
            .arg("-a")
            .arg(socket)
            // A key to be confirmed at each use is refused: no one can ask.
            .env("SSH_ASKPASS", "/bin/false")
            .env("SSH_ASKPASS_REQUIRE", "force")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.agent = Some(agent);
        wait_for("agent", &|| {
            core_ssh::agent_reachable(&socket.display().to_string())
        });
    }

    fn add_to_agent(&self, key: &str) {
        self.add_to_agent_confirmed(key, false);
    }

    fn add_to_agent_confirmed(&self, key: &str, confirm: bool) {
        core_ssh::add_to_agent(
            &self.key(key),
            &Secret::new(PASSPHRASE),
            core_ssh::AgentLifetime::Seconds(600),
            confirm,
            &self.askpass,
        )
        .unwrap();
    }
}

impl Drop for Ssh {
    fn drop(&mut self) {
        for uri in self.mounted.borrow().iter() {
            unmount(uri);
        }
        let _ = self.sshd.kill();
        let _ = self.sshd.wait();
        if let Some(mut agent) = self.agent.take() {
            let _ = agent.kill();
            let _ = agent.wait();
            if let Ok(socket) = std::env::var("SSH_AUTH_SOCK") {
                let _ = std::fs::remove_file(socket);
            }
        }
        let _ = std::fs::remove_file(&self.config_file);
        if let Some(home) = core_ssh::ssh_home() {
            let _ = lcmd_core::network::ssh_alias::remove_generated_config(&home);
            let _ = std::fs::remove_file(lcmd_core::network::ssh_alias::backup_path(&home));
        }
        if std::thread::panicking()
            && let Ok(log) = std::fs::read_to_string(self.dir.join("sshd.log"))
        {
            eprintln!("sshd log:\n{log}");
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn asked() -> (u32, u32) {
    crate::network::ssh::ASKED.get()
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_key_only_login_asks_nothing() {
    let harness = Harness::new("sftpkeyonly");
    let Some(ssh) = Ssh::start("keyonly") else {
        return;
    };
    ssh.trust("host_key");
    let uri = ssh.uri("a");
    assert_eq!(harness.mount(&uri), Ok(()));
    harness.navigate(Side::Left, &uri);
    assert_eq!(asked(), (0, 0), "no password request, no question");
    assert!(harness.question().is_none());
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_key_passphrase_prompt_names_the_key_and_remembers_it_per_key() {
    let harness = Harness::new("sftppassphrase");
    let Some(ssh) = Ssh::start("passphrase") else {
        return;
    };
    ssh.trust("host_key");
    ssh.configure("encrypted_key");
    let key = ssh.key("encrypted_key");
    let uri = ssh.uri("a");
    // A saved location with a stored password: the passphrase request must
    // not be answered with it.
    let mut location = NetworkLocation::new("SSH test", &uri).unwrap();
    location.credential = CredentialMode::Ask;
    harness
        .window
        .save_config_setting("network.locations", &[location.clone()])
        .unwrap();
    let result = Rc::new(RefCell::new(None));
    let slot = result.clone();
    let _cancel = crate::network::mount_location(&harness.window, &harness.window, &location, {
        move |outcome| *slot.borrow_mut() = Some(outcome)
    });

    let dialog = harness.wait_question("Key passphrase");
    assert!(
        dialog.body().contains(&key.display().to_string()),
        "names the key file: {}",
        dialog.body()
    );
    let remember = check_button(&dialog, "Remember passphrase");
    assert!(
        remember.is_visible(),
        "no agent runs: remembering is offered"
    );
    assert_eq!(dialog.default_response().as_deref(), Some("unlock"));
    screenshots("sftp-key-passphrase");
    // A wrong passphrase first: ssh asks again, and the dialog says so.
    password_entry(&dialog).set_text("wrong");
    dialog.respond("unlock");
    harness.wait("second prompt", &|| asked().0 == 2);
    let dialog = harness.wait_question("Key passphrase");
    assert!(
        labels(&dialog)
            .iter()
            .any(|text| text == "The passphrase was not accepted."),
        "{:?}",
        labels(&dialog)
    );
    password_entry(&dialog).set_text(PASSPHRASE);
    check_button(&dialog, "Remember passphrase").set_active(true);
    dialog.respond("unlock");
    harness.wait("mount result", &|| result.borrow().is_some());
    assert_eq!(result.borrow_mut().take().unwrap(), Ok(()));
    harness.wait("passphrase remembered for the key", &|| {
        crate::network::credentials::test_key_passphrase(&key)
            .is_some_and(|secret| secret.expose() == PASSPHRASE)
    });
    // Never as the location's password.
    let saved = harness.window.config_snapshot().network.locations;
    assert_eq!(saved[0].credential, CredentialMode::Ask);
    assert!(!saved[0].in_keyring);

    // The next connection answers with the remembered passphrase.
    unmount_and_log_out(&uri);
    let before = asked().0;
    assert_eq!(harness.mount_location(&location), Ok(()));
    assert_eq!(asked().0, before + 1, "ssh asked once and lcmd answered");
    assert!(harness.question().is_none(), "no dialog");
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_agent_key_connects_again_and_again_without_prompts() {
    let harness = Harness::new("sftpagent");
    let Some(mut ssh) = Ssh::start("agent") else {
        return;
    };
    ssh.trust("host_key");
    ssh.configure("encrypted_key");
    ssh.start_agent();
    ssh.add_to_agent("encrypted_key");
    assert_eq!(core_ssh::agent_key_count(), Some(1));
    let uri = ssh.uri("a");

    // A new mount, a panel, the other panel.
    assert_eq!(harness.mount(&uri), Ok(()));
    harness.navigate(Side::Left, &uri);
    harness.navigate(Side::Right, &uri);
    // The GVfs daemon has the session's agent (the script puts it there).
    let own = core_ssh::own_agent_socket();
    assert_eq!(
        core_ssh::service_agent(own.as_deref()),
        core_ssh::ServiceAgent::Same
    );
    // Reconnect: the share is gone (the panel leaves it), the panel is sent
    // back there and its Retry mounts it again.
    unmount_and_log_out(&uri);
    harness
        .window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
    harness
        .window
        .dispatch(lcmd_core::Msg::Navigate(remote(&uri)));
    harness.wait("the panel tried the share", &|| {
        harness.window.with_active_tab(Side::Left, |tab| {
            tab.location == remote(&uri)
                && matches!(
                    tab.load,
                    LoadState::Failed { .. } | LoadState::Loaded { .. }
                )
        })
    });
    let remounted = Rc::new(RefCell::new(false));
    let flag = remounted.clone();
    let shown = harness.window.location(Side::Left);
    assert!(
        crate::network::remount(&harness.window, Side::Left, move || {
            *flag.borrow_mut() = true;
        }),
        "the panel still shows the share: {shown:?}"
    );
    harness.wait("remounted", &|| *remounted.borrow());
    assert!(mounted(&uri));
    // Another host of the server: another mount and ssh connection.
    let second = ssh.uri("b");
    assert_eq!(harness.mount(&second), Ok(()));
    harness.navigate(Side::Right, &second);

    assert_eq!(asked(), (0, 0), "the agent answered every time");
    assert!(harness.question().is_none());
    assert!(
        crate::network::credentials::test_key_passphrase(&ssh.key("encrypted_key")).is_none(),
        "nothing stored while an agent runs"
    );
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_typed_passphrase_goes_to_the_agent_when_the_check_is_ticked() {
    let harness = Harness::new("sftpoffer");
    let Some(mut ssh) = Ssh::start("offer") else {
        return;
    };
    ssh.trust("host_key");
    ssh.configure("encrypted_key");
    ssh.start_agent();
    let network = || harness.window.config_snapshot().network;
    let connect = |name: &str| harness.mount_later(&ssh.uri(name));

    // A new user: unticked. Right passphrase, check off: nothing added, no
    // second question.
    let result = connect("a");
    let dialog = harness.wait_question("Key passphrase");
    assert!(
        !check_button(&dialog, "Remember passphrase").is_visible(),
        "never stored while an agent runs"
    );
    assert!(!agent_check(&dialog).unwrap().is_active());
    assert!(!keep_choice(&dialog).is_sensitive());
    assert_eq!(dialog.default_response().as_deref(), Some("unlock"));
    unlock(&dialog, PASSPHRASE, None);
    assert_eq!(harness.wait_result(&result), Ok(()));
    Harness::pump(Duration::from_millis(800));
    assert!(harness.question().is_none(), "no question after connecting");
    assert_eq!(core_ssh::agent_key_count(), Some(0));
    assert!(!network().add_key_to_agent);
    // GVfs's `ssh` shares one connection per server and user, which would let
    // the next share in without a login, also while it is still ending.
    keep_connection_for_a_moment(&ssh.uri("a"));
    unmount_and_log_out(&ssh.uri("a"));

    // Ticked with a wrong passphrase: nothing is added, and the box that asks
    // again keeps the choice. Cancelling it adds nothing either.
    let result = connect("b");
    let dialog = harness.wait_question("Key passphrase");
    keep_choice(&dialog).set_selected(1);
    let confirm = check_button(&dialog, "_Confirm each use of the key");
    assert!(!confirm.is_active());
    unlock(&dialog, "wrong", Some(true));
    let requests = asked().0;
    harness.wait("asked again", &|| {
        asked().0 > requests && harness.question().is_some()
    });
    let dialog = harness.wait_question("Key passphrase");
    assert!(agent_check(&dialog).unwrap().is_active());
    assert_eq!(keep_choice(&dialog).selected(), 1);
    assert!(keep_choice(&dialog).is_sensitive());
    screenshots("sftp-passphrase-agent");
    dialog.respond("cancel");
    assert_eq!(harness.wait_result(&result), Err(MountFailure::Cancelled));
    assert_eq!(core_ssh::agent_key_count(), Some(0));
    assert!(network().add_key_to_agent);
    assert_eq!(network().agent_key_lifetime, "1h");

    // Ticked, wrong then right: added once the login worked.
    let result = connect("c");
    let dialog = harness.wait_question("Key passphrase");
    assert!(agent_check(&dialog).unwrap().is_active(), "the last answer");
    let requests = asked().0;
    unlock(&dialog, "wrong", None);
    harness.wait("asked again", &|| {
        asked().0 > requests && harness.question().is_some()
    });
    let dialog = harness.wait_question("Key passphrase");
    assert_eq!(core_ssh::agent_key_count(), Some(0));
    unlock(&dialog, PASSPHRASE, None);
    assert_eq!(harness.wait_result(&result), Ok(()));
    harness.wait("key in the agent", &|| {
        core_ssh::agent_key_count() == Some(1)
    });
    wait_toast(&harness, "The key was added to the SSH agent.");
    assert!(harness.question().is_none());
    assert!(crate::network::credentials::test_key_passphrase(&ssh.key("encrypted_key")).is_none());

    // The next connection is silent.
    unmount_and_log_out(&ssh.uri("c"));
    let before = asked();
    assert_eq!(harness.mount(&ssh.uri("d")), Ok(()));
    assert_eq!(asked(), before);
    unmount_and_log_out(&ssh.uri("d"));

    // Unticked again: remembered so, and nothing is added.
    clear_agent();
    let result = connect("e");
    let dialog = harness.wait_question("Key passphrase");
    unlock(&dialog, PASSPHRASE, Some(false));
    assert_eq!(harness.wait_result(&result), Ok(()));
    Harness::pump(Duration::from_millis(800));
    assert_eq!(core_ssh::agent_key_count(), Some(0));
    assert!(!network().add_key_to_agent);

    // An agent that refuses: said, and the connection stays.
    unmount_and_log_out(&ssh.uri("e"));
    lock_agent(&ssh.dir);
    let result = connect("f");
    let dialog = harness.wait_question("Key passphrase");
    unlock(&dialog, PASSPHRASE, Some(true));
    assert_eq!(harness.wait_result(&result), Ok(()));
    wait_toast(&harness, "The key was not added to the SSH agent: ");
    assert!(
        !toasts(&harness.window)
            .iter()
            .any(|text| text.contains(PASSPHRASE))
    );
    assert!(mounted(&ssh.uri("f")));
    assert_passphrase_not_written(&harness);
}

/// The warning about a key the agent holds that did not log in.
fn says_the_agent_holds(dialog: &QuestionDialog, key: &Path) -> bool {
    let start = format!("The SSH agent holds the key {}, but", key.display());
    labels(dialog).iter().any(|text| text.starts_with(&start))
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_a_key_the_agent_refuses_to_sign_with_is_said() {
    let harness = Harness::new("sftprefused");
    let Some(mut ssh) = Ssh::start("refused") else {
        return;
    };
    ssh.trust_address();
    ssh.configure_for_aliases(true);
    ssh.start_agent();
    ssh.add_to_agent_confirmed("encrypted_key", true);
    let key = ssh.key("encrypted_key");
    let location = ssh.key_location(&key, true);
    let mount = || {
        let result = Rc::new(RefCell::new(None));
        let slot = result.clone();
        let cancel = crate::network::mount_location(&harness.window, &harness.window, &location, {
            move |outcome| *slot.borrow_mut() = Some(outcome)
        });
        (cancel, result)
    };

    // GVfs: `ssh` is refused by the agent and the server takes nothing else.
    let (_cancel, result) = mount();
    harness.wait("refused", &|| result.borrow().is_some());
    let dialog = harness.wait_question("Could not log in to Key file test");
    assert!(
        dialog
            .body()
            .contains(&format!("holds the key {}", key.display())),
        "{}",
        dialog.body()
    );
    screenshots("sftp-agent-refused");
    harness.close_dialogs();

    // Its password box, for a server that also takes passwords.
    let operation = gio::MountOperation::new();
    let plan = Rc::new(crate::network::AuthPlan {
        ssh: crate::network::ssh::SshPlan::for_location(&location),
        ..crate::network::AuthPlan::default()
    });
    let cancel = gio::Cancellable::new();
    crate::network::install_auth(&operation, &harness.window, &cancel, plan);
    operation.emit_by_name::<()>(
        "ask-password",
        &[
            &"Enter password for alice on nas.invalid",
            &"alice",
            &"",
            &gio::AskPasswordFlags::NEED_PASSWORD,
        ],
    );
    let start = format!("The SSH agent holds the key {}, but", key.display());
    harness.wait("said in the password box", &|| {
        adw::prelude::AdwApplicationWindowExt::visible_dialog(&harness.window).is_some_and(
            |dialog| {
                all_widgets(&dialog)
                    .iter()
                    .filter_map(|widget| widget.downcast_ref::<gtk::Label>())
                    .any(|label| label.text().starts_with(&start))
            },
        )
    });
    cancel.cancel();
    harness.close_dialogs();

    // The built-in client asks for the passphrase of the key file.
    use_builtin_sftp(&harness, true);
    let (_cancel, result) = mount();
    let dialog = harness.wait_question("Key passphrase");
    assert!(says_the_agent_holds(&dialog, &key), "{:?}", labels(&dialog));
    unlock(&dialog, PASSPHRASE, None);
    assert_eq!(harness.wait_result(&result), Ok(()));
    crate::network::sftp::backend().unwrap().disconnect_all();

    // Not said of a key the agent does not hold.
    clear_agent();
    let (_cancel, result) = mount();
    let dialog = harness.wait_question("Key passphrase");
    assert!(
        !says_the_agent_holds(&dialog, &key),
        "{:?}",
        labels(&dialog)
    );
    dialog.respond("cancel");
    harness.wait("cancelled", &|| result.borrow().is_some());
    crate::network::sftp::backend().unwrap().disconnect_all();
    assert_passphrase_not_written(&harness);
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_gnomes_agent_is_not_offered_to_confirm_each_use() {
    let harness = Harness::new("sftpgcr");
    let Some(mut ssh) = Ssh::start("gcr") else {
        return;
    };
    ssh.trust("host_key");
    ssh.configure("encrypted_key");
    // The test's agent, where GNOME's is: SSH_AUTH_SOCK leads there.
    let socket = PathBuf::from(std::env::var_os("SSH_AUTH_SOCK").unwrap());
    let gcr = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap()).join("gcr");
    std::fs::create_dir_all(&gcr).unwrap();
    let _ = std::fs::remove_file(gcr.join("ssh"));
    ssh.start_agent_at(&gcr.join("ssh"));
    let _ = std::fs::remove_file(&socket);
    std::os::unix::fs::symlink(gcr.join("ssh"), &socket).unwrap();
    harness
        .window
        .save_config_setting("network.agent_key_confirm", &true)
        .unwrap();

    let result = harness.mount_later(&ssh.uri("a"));
    let dialog = harness.wait_question("Key passphrase");
    assert!(agent_check(&dialog).is_some());
    assert!(
        !all_widgets(&dialog)
            .iter()
            .filter_map(|widget| widget.downcast_ref::<gtk::CheckButton>())
            .any(|check| check.label().as_deref() == Some("_Confirm each use of the key")),
    );
    unlock(&dialog, PASSPHRASE, Some(true));
    assert_eq!(harness.wait_result(&result), Ok(()));
    wait_toast(&harness, "The key was added to the SSH agent.");
    // Added without the order to ask, and the setting is left alone.
    unmount_and_log_out(&ssh.uri("a"));
    let before = asked();
    assert_eq!(harness.mount(&ssh.uri("b")), Ok(()));
    assert_eq!(asked(), before);
    assert!(harness.window.config_snapshot().network.agent_key_confirm);

    let _ = std::fs::remove_file(&socket);
    let _ = std::fs::remove_dir_all(&gcr);
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_without_an_agent_nothing_of_it_is_shown() {
    let harness = Harness::new("sftpnoagent");
    let Some(ssh) = Ssh::start("noagent") else {
        return;
    };
    ssh.trust("host_key");
    ssh.configure("encrypted_key");
    // A remembered "yes" has no effect without an agent.
    harness
        .window
        .save_config_setting("network.add_key_to_agent", &true)
        .unwrap();
    let result = harness.mount_later(&ssh.uri("a"));
    let dialog = harness.wait_question("Key passphrase");
    assert!(agent_check(&dialog).is_none());
    assert!(check_button(&dialog, "Remember passphrase").is_visible());
    unlock(&dialog, PASSPHRASE, None);
    assert_eq!(harness.wait_result(&result), Ok(()));
    assert!(harness.window.config_snapshot().network.add_key_to_agent);

    let (close, root) = crate::settings::test_open_page(&harness.window, "network");
    Harness::pump(Duration::from_millis(500));
    assert!(preference(&root, "Add SSH keys to the agent").is_none());
    assert!(preference(&root, "Keep an added SSH key").is_none());
    close();
}

/// The row of Preferences titled `title`.
fn preference(root: &gtk::Widget, title: &str) -> Option<adw::PreferencesRow> {
    let mut found = Vec::new();
    widgets(root, &mut found);
    found
        .into_iter()
        .filter_map(|widget| widget.downcast::<adw::PreferencesRow>().ok())
        .find(|row| row.title() == title)
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_the_agent_setting_changed_in_preferences_fills_the_passphrase_box() {
    let harness = Harness::new("sftpagentpref");
    let Some(mut ssh) = Ssh::start("agentpref") else {
        return;
    };
    ssh.trust("host_key");
    ssh.configure("encrypted_key");
    ssh.start_agent();
    let (close, root) = crate::settings::test_open_page(&harness.window, "network");
    harness.wait("the rows about the agent", &|| {
        preference(&root, "Confirm each use of an added SSH key").is_some()
    });
    Harness::pump(Duration::from_millis(500));
    let add = preference(&root, "Add SSH keys to the agent")
        .and_downcast::<adw::SwitchRow>()
        .expect("the setting");
    assert!(!add.is_active());
    add.set_active(true);
    preference(&root, "Keep an added SSH key")
        .and_downcast::<adw::ComboRow>()
        .expect("the lifetime")
        .set_selected(2);
    preference(&root, "Confirm each use of an added SSH key")
        .and_downcast::<adw::SwitchRow>()
        .expect("confirm")
        .set_active(true);
    Harness::pump(Duration::from_millis(300));
    screenshots("sftp-agent-preferences");
    close();
    Harness::pump(Duration::from_millis(300));

    let result = harness.mount_later(&ssh.uri("a"));
    let dialog = harness.wait_question("Key passphrase");
    assert!(agent_check(&dialog).unwrap().is_active());
    assert_eq!(keep_choice(&dialog).selected(), 2);
    assert!(check_button(&dialog, "_Confirm each use of the key").is_active());
    crate::tests::test_input::resize_shown_window(&harness.window, 360, 720);
    harness.wait("a narrow window", &|| harness.window.width() <= 360);
    Harness::pump(Duration::from_millis(500));
    screenshots("sftp-passphrase-agent-narrow");
    assert!(harness.window.width() <= 360, "nothing widened the window");
    dialog.respond("cancel");
    assert_eq!(harness.wait_result(&result), Err(MountFailure::Cancelled));
}

/// A stopped agent at `SSH_AUTH_SOCK`: a socket that accepts nobody, with
/// its queue full, so that `connect` waits.
struct HungAgent(Child);

impl HungAgent {
    fn start() -> Self {
        const SCRIPT: &str = r#"
import socket, sys
path = sys.argv[1]
server = socket.socket(socket.AF_UNIX)
server.bind(path)
server.listen(0)
waiting = []
while True:
    client = socket.socket(socket.AF_UNIX)
    client.setblocking(False)
    waiting.append(client)
    try:
        client.connect(path)
    except BlockingIOError:
        break
print("ready", flush=True)
sys.stdin.readline()
accepted = []
while True:
    accepted.append(server.accept())
"#;
        let socket = std::env::var("SSH_AUTH_SOCK").unwrap();
        let _ = std::fs::remove_file(&socket);
        let mut child = Command::new("python3")
            .args(["-I", "-c", SCRIPT, &socket])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line, "ready\n");
        Self(child)
    }

    /// Accepts whoever waits, as an agent that was continued.
    fn answer(&mut self) {
        self.0.stdin.as_mut().unwrap().write_all(b"\n").unwrap();
    }
}

impl Drop for HungAgent {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_builtin_a_hung_agent_holds_up_neither_preferences_nor_the_passphrase_box() {
    let harness = Harness::new("sftphungagent");
    let Some(mut ssh) = Ssh::start("hungagent") else {
        return;
    };
    ssh.configure_for_aliases(true);
    ssh.trust_address();
    let location = ssh.key_location(&ssh.key("encrypted_key"), true);
    use_builtin_sftp(&harness, true);
    let connect = || {
        let result = Rc::new(RefCell::new(None));
        let slot = result.clone();
        let _cancel =
            crate::network::mount_location(&harness.window, &harness.window, &location, {
                move |outcome| *slot.borrow_mut() = Some(outcome)
            });
        (harness.wait_question("Key passphrase"), result)
    };

    let agent = HungAgent::start();
    let started = Instant::now();
    let (close, root) = crate::settings::test_open_page(&harness.window, "network");
    assert!(
        started.elapsed() < core_ssh::AGENT_CONNECT_TIMEOUT,
        "Preferences waited for the agent"
    );
    Harness::pump(core_ssh::AGENT_CONNECT_TIMEOUT + Duration::from_secs(1));
    assert!(preference(&root, "Add SSH keys to the agent").is_none());
    close();
    Harness::pump(Duration::from_millis(300));

    let (dialog, result) = connect();
    assert!(agent_check(&dialog).is_none());
    dialog.respond("cancel");
    assert_eq!(harness.wait_result(&result), Err(MountFailure::Cancelled));
    drop(agent);

    // A working agent: the rows and the check are there. A lifetime from
    // another version counts as the shortest one.
    ssh.start_agent();
    harness
        .window
        .save_config_setting("network.agent_key_lifetime", &"2w")
        .unwrap();
    let (close, root) = crate::settings::test_open_page(&harness.window, "network");
    harness.wait("the rows about the agent", &|| {
        preference(&root, "Confirm each use of an added SSH key").is_some()
    });
    let lifetime = preference(&root, "Keep an added SSH key")
        .and_downcast::<adw::ComboRow>()
        .expect("the lifetime");
    assert_eq!(lifetime.selected(), 1);
    close();
    Harness::pump(Duration::from_millis(300));
    let (dialog, result) = connect();
    assert!(agent_check(&dialog).is_some());
    assert_eq!(keep_choice(&dialog).selected(), 1);
    dialog.respond("cancel");
    assert_eq!(harness.wait_result(&result), Err(MountFailure::Cancelled));
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_preferences_rows_of_a_late_agent_move_nothing() {
    let harness = Harness::new("sftplateagent");
    let window = &harness.window;
    let rows_shown = |root: &gtk::Widget| {
        preference(root, "Confirm each use of an added SSH key").is_some_and(|row| row.is_visible())
    };
    let focus = || gtk::prelude::GtkWindowExt::focus(window);

    // Below the Network page, with a focused row.
    let mut agent = HungAgent::start();
    let (close, root) = crate::settings::test_open_page(window, "terminal");
    Harness::pump(Duration::from_millis(800));
    let row = preference(&root, "Follow active folder").expect("a terminal row");
    assert!(row.grab_focus());
    Harness::pump(Duration::from_millis(300));
    let top = || {
        row.compute_point(&root, &gtk::graphene::Point::new(0.0, 0.0))
            .unwrap()
            .y()
    };
    let (before, focused) = (top(), focus());
    assert!(preference(&root, "Add SSH keys to the agent").is_none());
    agent.answer();
    harness.wait("the rows about the agent", &|| rows_shown(&root));
    Harness::pump(Duration::from_millis(500));
    assert!((top() - before).abs() < 1.0, "{before} {}", top());
    assert_eq!(focus(), focused);
    close();
    Harness::pump(Duration::from_millis(300));
    drop(agent);

    // A search in progress.
    let mut agent = HungAgent::start();
    let (close, root) = crate::settings::test_open_page(window, "network");
    let mut all = Vec::new();
    widgets(window.upcast_ref(), &mut all);
    let search = all
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::SearchEntry>().ok())
        .find(|entry| entry.placeholder_text().as_deref() == Some("Search settings"))
        .expect("the search field");
    search.grab_focus();
    search.set_text("ssh key");
    Harness::pump(Duration::from_millis(600));
    let focused = focus();
    agent.answer();
    harness.wait("the matching rows", &|| rows_shown(&root));
    Harness::pump(Duration::from_millis(500));
    assert_eq!(search.text(), "ssh key");
    assert_eq!(focus(), focused);
    assert!(
        preference(&root, "Connection timeout (seconds)").is_some_and(|row| !row.is_visible()),
        "still filtered"
    );
    close();
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_builtin_passphrase_box_adds_the_key_to_the_agent() {
    let harness = Harness::new("sftpbuiltinagent");
    let Some(mut ssh) = Ssh::start("builtinagent") else {
        return;
    };
    ssh.configure_for_aliases(true);
    ssh.trust_address();
    let location = ssh.key_location(&ssh.key("encrypted_key"), true);
    use_builtin_sftp(&harness, true);
    let connect = || {
        // Nothing unlocked before serves again.
        crate::network::sftp::backend().unwrap().disconnect_all();
        let result = Rc::new(RefCell::new(None));
        let slot = result.clone();
        let _cancel =
            crate::network::mount_location(&harness.window, &harness.window, &location, {
                move |outcome| *slot.borrow_mut() = Some(outcome)
            });
        (harness.wait_question("Key passphrase"), result)
    };

    // No agent: no check.
    let (dialog, result) = connect();
    assert!(agent_check(&dialog).is_none());
    unlock(&dialog, PASSPHRASE, None);
    assert_eq!(harness.wait_result(&result), Ok(()));

    ssh.start_agent();
    // Right passphrase, check off.
    let (dialog, result) = connect();
    assert!(!agent_check(&dialog).unwrap().is_active());
    unlock(&dialog, PASSPHRASE, None);
    assert_eq!(harness.wait_result(&result), Ok(()));
    Harness::pump(Duration::from_millis(800));
    assert!(harness.question().is_none());
    assert_eq!(core_ssh::agent_key_count(), Some(0));

    // Ticked, wrong then right.
    let (dialog, result) = connect();
    unlock(&dialog, "wrong", Some(true));
    harness.wait("asked again", &|| {
        harness.question().is_some_and(|dialog| {
            labels(&dialog).contains(&"The passphrase was not accepted.".to_owned())
        })
    });
    let dialog = harness.wait_question("Key passphrase");
    assert!(agent_check(&dialog).unwrap().is_active());
    assert_eq!(core_ssh::agent_key_count(), Some(0));
    unlock(&dialog, PASSPHRASE, None);
    assert_eq!(harness.wait_result(&result), Ok(()));
    harness.wait("key in the agent", &|| {
        core_ssh::agent_key_count() == Some(1)
    });
    wait_toast(&harness, "The key was added to the SSH agent.");

    // An agent that refuses.
    clear_agent();
    lock_agent(&ssh.dir);
    let (dialog, result) = connect();
    unlock(&dialog, PASSPHRASE, Some(true));
    assert_eq!(harness.wait_result(&result), Ok(()));
    wait_toast(&harness, "The key was not added to the SSH agent: ");
    assert_passphrase_not_written(&harness);
    crate::network::sftp::backend().unwrap().disconnect_all();
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_a_remembered_passphrase_is_forgotten_in_the_form_of_the_location() {
    let harness = Harness::new("sftpforgetpass");
    let Some(ssh) = Ssh::start("forgetpass") else {
        return;
    };
    ssh.trust("host_key");
    // The key `ssh` takes by its configuration, not one the location names.
    ssh.configure("encrypted_key");
    let key = ssh.key("encrypted_key");
    let location = NetworkLocation::new("Keys", &ssh.uri("a")).unwrap();
    harness
        .window
        .save_config_setting("network.locations", &vec![location.clone()])
        .unwrap();
    let form = || {
        crate::network::net_locations::open(&harness.window);
        Harness::pump(Duration::from_millis(300));
        let manager = crate::network::net_locations::current().unwrap();
        crate::network::net_locations::EditForm::open(&manager, Some(location.clone()));
        Harness::pump(Duration::from_millis(300));
        let form = manager.form.borrow().clone().unwrap();
        (manager, form)
    };

    // Nothing remembered: no row.
    let (manager, open) = form();
    Harness::pump(Duration::from_millis(800));
    assert!(open.passphrases.borrow().is_empty());
    open.dialog.close();
    manager.dialog.close();
    Harness::pump(Duration::from_millis(300));

    let result = harness.mount_later(&location.uri);
    let dialog = harness.wait_question("Key passphrase");
    check_button(&dialog, "Remember passphrase").set_active(true);
    unlock(&dialog, PASSPHRASE, None);
    assert_eq!(harness.wait_result(&result), Ok(()));
    harness.wait("remembered", &|| {
        crate::network::credentials::test_key_passphrase(&key).is_some()
    });
    unmount(&location.uri);

    let (manager, open) = form();
    harness.wait("the row", &|| open.passphrases.borrow().len() == 1);
    let row = open.passphrases.borrow()[0].clone();
    assert!(row.is_visible());
    assert_eq!(
        row.subtitle().unwrap_or_default(),
        key.display().to_string()
    );
    Harness::pump(Duration::from_millis(500));
    let mut shown = Vec::new();
    widgets(open.dialog.upcast_ref(), &mut shown);
    assert!(
        !shown.iter().any(|widget| {
            widget
                .downcast_ref::<gtk::Label>()
                .is_some_and(|label| label.text().contains(PASSPHRASE))
        }),
        "the passphrase is never shown"
    );
    let mut inside = Vec::new();
    widgets(row.upcast_ref(), &mut inside);
    let forget = inside
        .into_iter()
        .find_map(|widget| widget.downcast::<gtk::Button>().ok())
        .unwrap();
    // The focus scrolls the form to the row.
    forget.grab_focus();
    Harness::pump(Duration::from_millis(500));
    screenshots("sftp-forget-passphrase");
    if std::env::var_os("LCMD_SHOT_DIR").is_some() {
        crate::tests::test_input::resize_shown_window(&harness.window, 360, 720);
        harness.wait("a narrow window", &|| harness.window.width() <= 360);
        Harness::pump(Duration::from_millis(500));
        if let Some(scrolled) = forget
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
        {
            let adjustment = scrolled.vadjustment();
            adjustment.set_value(adjustment.upper());
        }
        Harness::pump(Duration::from_millis(500));
        screenshots("sftp-forget-passphrase-narrow");
        assert!(harness.window.width() <= 360, "nothing widened the window");
    }
    forget.emit_clicked();
    harness.wait("forgotten", &|| {
        row.subtitle().as_deref() == Some("Removed")
    });
    assert!(crate::network::credentials::test_key_passphrase(&key).is_none());
    assert!(!forget.is_sensitive());
    open.dialog.close();
    manager.dialog.close();
    Harness::pump(Duration::from_millis(500));

    // The question is back.
    let result = harness.mount_later(&location.uri);
    harness.wait_question("Key passphrase").respond("cancel");
    assert_eq!(harness.wait_result(&result), Err(MountFailure::Cancelled));
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_unknown_host_key_without_keyscan_asks_gvfs_question() {
    let harness = Harness::new("sftpunknownhost");
    let Some(ssh) = Ssh::start("unknownhost") else {
        return;
    };
    // Without ssh-keyscan, GVfs's own question is asked (with GVfs's
    // choices, the refusing one the default).
    crate::network::ssh::set_test_keyscan(Some(PathBuf::from("/nonexistent/ssh-keyscan")));
    let uri = ssh.uri("a");
    let result = harness.mount_later(&uri);
    let dialog = harness.wait_question("Verify the server's identity");
    // Exactly GVfs's choices, the refusing one the default.
    assert_eq!(
        responses(&dialog),
        [
            ("choice-0".to_owned(), "Log In Anyway".to_owned()),
            ("choice-1".to_owned(), "Cancel Login".to_owned()),
        ]
    );
    assert_eq!(dialog.default_response().as_deref(), Some("choice-1"));
    let texts = labels(&dialog);
    // GVfs 1.62 cannot read OpenSSH 10's fingerprint line: lcmd says how to
    // see it instead of showing "???".
    assert!(
        texts.iter().any(|text| text.starts_with("SHA256:"))
            || texts
                .iter()
                .any(|text| text.starts_with("GVfs did not pass on the key fingerprint")),
        "{texts:?}"
    );
    assert!(!texts.iter().any(|text| text.contains("???")), "{texts:?}");
    screenshots("sftp-unknown-host-key");
    // Enter answers the default: refuse.
    let default = dialog.default_response().unwrap();
    dialog.respond(&default);
    assert_eq!(harness.wait_result(&result), Err(MountFailure::Cancelled));
    assert!(!mounted(&uri));
    assert!(
        std::fs::read_to_string(&ssh.known_hosts)
            .unwrap_or_default()
            .is_empty(),
        "nothing remembered"
    );
    assert!(
        harness.question().is_none(),
        "no changed-key warning after a refusal"
    );

    // Accepting connects, and ssh saves the key in known_hosts.
    let result = harness.mount_later(&uri);
    let dialog = harness.wait_question("Verify the server's identity");
    dialog.respond("choice-0");
    assert_eq!(harness.wait_result(&result), Ok(()));
    assert!(
        std::fs::read_to_string(&ssh.known_hosts)
            .unwrap()
            .contains(&format!("{}-host", ssh.prefix))
    );
    unmount_and_log_out(&uri);
    let questions = asked().1;
    assert_eq!(harness.mount(&uri), Ok(()));
    assert_eq!(asked().1, questions, "known now: no question");
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_changed_host_key_is_a_warning_without_accept() {
    let harness = Harness::new("sftpchangedhost");
    let Some(ssh) = Ssh::start("changedhost") else {
        return;
    };
    ssh.trust("other_host_key");
    let uri = ssh.uri("a");
    let result = harness.mount_later(&uri);
    let dialog = harness.wait_question("Warning: the server's identity has changed");
    assert_eq!(
        responses(&dialog),
        [("close".to_owned(), "Close".to_owned())],
        "nothing to accept"
    );
    assert!(
        dialog
            .body()
            .contains(&format!("ssh-keygen -R {}-host", ssh.prefix)),
        "{}",
        dialog.body()
    );
    screenshots("sftp-changed-host-key");
    let Err(MountFailure::Explained(text)) = harness.wait_result(&result) else {
        panic!("a changed host key is explained");
    };
    assert!(text.contains("man-in-the-middle"), "{text}");
    assert_eq!(asked(), (0, 0));
    assert!(!mounted(&uri));
    harness.close_dialogs();
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_refused_logins_are_explained() {
    let harness = Harness::new("sftprefused");
    let Some(ssh) = Ssh::start("refused") else {
        return;
    };
    ssh.trust("host_key");
    let mut attempt = 0;
    let mut refused = |configure: &dyn Fn()| -> String {
        configure();
        attempt += 1;
        let uri = ssh.uri(&format!("r{attempt}"));
        let result = harness.mount(&uri);
        let Err(MountFailure::Explained(text)) = result else {
            panic!("explained refusal of attempt {attempt}: {result:?}");
        };
        let dialog = harness.wait_question("Could not log in to SSH test");
        assert_eq!(dialog.body(), text);
        harness.close_dialogs();
        text
    };

    // A key the server does not know.
    let text = refused(&|| ssh.configure("stray_key"));
    assert!(text.starts_with("The server refused the login."), "{text}");
    assert!(text.contains("did not accept your SSH keys"), "{text}");

    // A key file others may read: ssh refuses to use it.
    let open = ssh.key("user_key");
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o644)).unwrap();
    let text = refused(&|| ssh.configure("user_key"));
    assert!(text.contains("chmod 600"), "{text}");

    // A key file that cannot be read.
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o000)).unwrap();
    let text = refused(&|| ssh.configure("user_key"));
    assert!(text.contains("cannot be read"), "{text}");
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o600)).unwrap();

    // No key file at all, and no agent.
    let text = refused(&|| ssh.configure_path(&ssh.dir.join("missing_key")));
    assert!(text.contains("No SSH key was found"), "{text}");
    assert!(text.contains("does not answer"), "no agent: {text}");
    assert_eq!(asked(), (0, 0));
}

#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
fn sftp_auth_questions_and_passphrases_are_answered_safely() {
    let harness = Harness::new("sftpsafe");
    let cancel = gio::Cancellable::new();
    let operation = gio::MountOperation::new();
    let plan = Rc::new(crate::network::AuthPlan {
        stored: Some(crate::network::StoredLogin::Password {
            username: Some("alice".to_owned()),
            secret: Secret::new("location password"),
        }),
        ssh: crate::network::ssh::SshPlan::for_uri("sftp://alice@nas.invalid/"),
        ..crate::network::AuthPlan::default()
    });
    crate::network::install_auth(&operation, &harness.window, &cancel, plan.clone());
    let replies = Rc::new(RefCell::new(Vec::new()));
    let recorded = replies.clone();
    operation.connect_reply(move |operation, result| {
        recorded.borrow_mut().push((result, operation.choice()));
    });

    // An unknown host key: the default answer refuses.
    let message = core_ssh::UNKNOWN_HOST_FORMAT
        .replacen("%s", "nas.invalid", 1)
        .replacen(
            "%s",
            "SHA256:Umo5OSPLU7exL/Zfh5EGpsx9bDTMbOYPgzCiDQxy39Q",
            1,
        );
    let choices = glib::StrV::from(vec!["Log In Anyway", "Cancel Login"]);
    operation.emit_by_name::<()>("ask-question", &[&message, &choices]);
    let dialog = harness.wait_question("Verify the server's identity");
    Harness::pump(Duration::from_millis(300));
    assert!(
        replies.borrow().is_empty(),
        "never answered without the user"
    );
    assert!(
        labels(&dialog)
            .iter()
            .any(|text| text == "SHA256:Umo5OSPLU7exL/Zfh5EGpsx9bDTMbOYPgzCiDQxy39Q")
    );
    // Escape gives the close response: the safe one too.
    let default = dialog.default_response().unwrap();
    assert_eq!(default, "choice-1");
    dialog.respond(&default);
    Harness::pump(Duration::from_millis(200));
    assert_eq!(*replies.borrow(), [(gio::MountOperationResult::Handled, 1)]);

    // A host key that does not match its address: a destructive accept.
    let message = core_ssh::IP_MISMATCH_FORMAT
        .replacen("%s", "nas.invalid", 1)
        .replacen("%s", "192.0.2.7", 1);
    operation.emit_by_name::<()>("ask-question", &[&message, &choices]);
    let dialog = harness.wait_question("Warning: the server's identity does not match");
    assert_eq!(dialog.default_response().as_deref(), Some("choice-1"));
    assert_eq!(
        dialog.response_appearance("choice-0"),
        adw::ResponseAppearance::Destructive
    );
    dialog.respond("choice-1");

    // A question without a known safe choice: lcmd's own Cancel aborts.
    let other = glib::StrV::from(vec!["Yes", "No"]);
    operation.emit_by_name::<()>("ask-question", &[&"Continue?", &other]);
    let dialog = harness.wait_question("Question from the server");
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    dialog.respond("cancel");
    Harness::pump(Duration::from_millis(200));
    assert_eq!(
        replies.borrow().last().map(|reply| reply.0),
        Some(gio::MountOperationResult::Aborted)
    );

    // A server with more answers than buttons fit: the safe one stays a
    // button and the default, the others are in a drop-down.
    let many = glib::StrV::from(vec!["One", "Two", "Three", "Four", "Five"]);
    operation.emit_by_name::<()>("ask-question", &[&"Which?", &many]);
    let dialog = harness.wait_question("Question from the server");
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    assert!(dialog.has_response("choice-0"));
    assert!(!dialog.has_response("choice-4"));
    dialog.respond("cancel");
    Harness::pump(Duration::from_millis(200));

    // A key passphrase request is never answered with the stored password.
    let replies_before = replies.borrow().len();
    let flags = gio::AskPasswordFlags::NEED_PASSWORD | gio::AskPasswordFlags::SAVING_SUPPORTED;
    operation.emit_by_name::<()>(
        "ask-password",
        &[
            &"Authentication Required\nEnter passphrase for secure key for “alice” on “nas.invalid”:",
            &"alice",
            &"",
            &flags,
        ],
    );
    let dialog = harness.wait_question("Key passphrase");
    assert_eq!(replies.borrow().len(), replies_before, "waits for the user");
    assert_ne!(operation.password().as_deref(), Some("location password"));
    dialog.respond("cancel");
    Harness::pump(Duration::from_millis(200));
    assert_eq!(
        replies.borrow().last().map(|reply| reply.0),
        Some(gio::MountOperationResult::Aborted)
    );
    let _ = std::io::stderr().flush();
}

/// The accessibility audit of the SSH dialogs (run with GTK's test
/// accessibility backend: the name contains `a11y_audit`).
#[test]
#[ignore = "requires isolated X11 and a dedicated GTK thread"]
#[allow(clippy::too_many_lines)]
fn sftp_auth_dialogs_a11y_audit() {
    use crate::a11y::a11y_audit;
    let harness = Harness::new("sftpa11y");
    if !a11y_audit::backend_available() {
        eprintln!("skipped: GTK's test accessibility backend is not active");
        return;
    }
    let audit = |name: &str| {
        let dialog = adw::prelude::AdwApplicationWindowExt::visible_dialog(&harness.window)
            .unwrap_or_else(|| panic!("{name}: no dialog"));
        Harness::pump(Duration::from_millis(400));
        let root: gtk::Widget = dialog.clone().upcast();
        let mut findings = Vec::new();
        findings.extend(a11y_audit::audit_dialog_title(&dialog));
        findings.extend(a11y_audit::audit_question_dialog(&dialog));
        findings.extend(a11y_audit::audit_tree(&root));
        findings.extend(a11y_audit::audit_tab_confinement(
            harness.window.upcast_ref(),
            &root,
        ));
        findings.extend(a11y_audit::audit_keyboard_access(&root));
        assert!(findings.is_empty(), "{name}: {findings:#?}");
        harness.close_dialogs();
        harness.wait("dialog closed", &|| harness.question().is_none());
    };
    let cancel = gio::Cancellable::new();
    let operation = gio::MountOperation::new();
    let plan = Rc::new(crate::network::AuthPlan {
        ssh: crate::network::ssh::SshPlan::for_uri("sftp://nas.invalid/"),
        ..crate::network::AuthPlan::default()
    });
    crate::network::install_auth(&operation, &harness.window, &cancel, plan.clone());

    let flags = gio::AskPasswordFlags::NEED_PASSWORD;
    operation.emit_by_name::<()>(
        "ask-password",
        &[
            &"Authentication Required\nEnter passphrase for secure key for “nas.invalid”:",
            &"",
            &"",
            &flags,
        ],
    );
    harness.wait_question("Key passphrase");
    audit("key passphrase");

    let message = core_ssh::UNKNOWN_HOST_FORMAT
        .replacen("%s", "nas.invalid", 1)
        .replacen(
            "%s",
            "SHA256:Umo5OSPLU7exL/Zfh5EGpsx9bDTMbOYPgzCiDQxy39Q",
            1,
        );
    let choices = glib::StrV::from(vec!["Log In Anyway", "Cancel Login"]);
    operation.emit_by_name::<()>("ask-question", &[&message, &choices]);
    harness.wait_question("Verify the server's identity");
    audit("unknown host key");

    let facts = core_ssh::LoginFacts {
        agent: core_ssh::AgentFacts {
            socket: None,
            reachable: true,
            service: core_ssh::ServiceAgent::Same,
            keys: None,
        },
        keys: Vec::new(),
        explicit_key: None,
        held_keys: Vec::new(),
    };
    let network = harness.window.config_snapshot().network;
    adw::prelude::AdwDialogExt::present(
        &crate::network::ssh::passphrase_dialog(
            "nas.invalid",
            &[PathBuf::from("/home/me/.ssh/id_ed25519")],
            false,
            &facts,
            false,
            Some(&network),
        )
        .dialog,
        Some(&harness.window),
    );
    harness.wait_question("Key passphrase");
    audit("key passphrase with an agent");

    let parent: gtk::Widget = harness.window.clone().upcast();
    let explained = Rc::new(RefCell::new(false));
    let flag = explained.clone();
    // A fresh operation: the question above was refused, which turns the
    // failure after it into a cancellation.
    let failed = Rc::new(crate::network::AuthPlan {
        ssh: crate::network::ssh::SshPlan::for_uri("sftp://nas.invalid/"),
        ..crate::network::AuthPlan::default()
    });
    glib::spawn_future_local(async move {
        let _ =
            crate::network::ssh::explain_failure(&parent, &failed, "Host key verification failed")
                .await;
        *flag.borrow_mut() = true;
    });
    harness.wait("explained", &|| *explained.borrow());
    harness.wait_question("Warning: the server's identity has changed");
    audit("changed host key");

    crate::network::ssh::show_refused_login(
        harness.window.upcast_ref(),
        "SSH test",
        "The server refused the login.\nNo SSH agent is running (SSH_AUTH_SOCK is not set).",
    );
    harness.wait_question("Could not log in to SSH test");
    audit("refused login");

    adw::prelude::AdwDialogExt::present(
        &crate::network::ssh_alias::include_dialog("SSH test"),
        Some(&harness.window),
    );
    harness.wait_question("Let SSH read lcmd's settings?");
    audit("include line");

    let key = lcmd_core::network::ssh_hostkey::HostKey {
        key_type: "ssh-ed25519".to_owned(),
        blob: "AAAAC3NzaC1lZDI1NTE5AAAAIIibuksQPDUTsPZmm2LRHabaVlVVpu5uECDY3BdZwJdW".to_owned(),
    };
    adw::prelude::AdwDialogExt::present(
        &crate::network::ssh::host_keys_dialog(
            "nas.invalid",
            &[key],
            Path::new("/home/me/.ssh/known_hosts"),
            crate::network::ssh::HostKeysNote::ConnectAgain,
        ),
        Some(&harness.window),
    );
    harness.wait_question("Verify the server's identity");
    audit("fetched host keys");

    // The built-in client's questions.
    let key = lcmd_core::network::ssh_hostkey::HostKey {
        key_type: "ssh-ed25519".to_owned(),
        blob: "AAAAC3NzaC1lZDI1NTE5AAAAIIibuksQPDUTsPZmm2LRHabaVlVVpu5uECDY3BdZwJdW".to_owned(),
    };
    adw::prelude::AdwDialogExt::present(
        &crate::network::ssh::host_keys_dialog(
            "nas.invalid",
            &[key],
            Path::new("/home/me/.ssh/known_hosts"),
            crate::network::ssh::HostKeysNote::GoOn {
                other_types: vec!["ssh-rsa".to_owned()],
            },
        ),
        Some(&harness.window),
    );
    harness.wait_question("Verify the server's identity");
    screenshots("sftp-builtin-host-key-other-type");
    audit("built-in host key");

    let password = crate::network::sftp::password_dialog(
        "me",
        "nas.invalid",
        &[Some("The server did not accept the password.".to_owned())],
        Some(false),
    );
    adw::prelude::AdwDialogExt::present(&password.dialog, Some(&harness.window));
    harness.wait_question("Authentication required");
    screenshots("sftp-builtin-password");
    audit("built-in password");

    let (dialog, _) = crate::network::sftp::keyboard_dialog(
        "nas.invalid",
        "One-time code",
        "Use the code from your phone.",
        &[
            ("Code: ".to_owned(), true),
            ("Password: ".to_owned(), false),
        ],
    );
    adw::prelude::AdwDialogExt::present(&dialog, Some(&harness.window));
    harness.wait_question("One-time code");
    screenshots("sftp-builtin-keyboard");
    audit("built-in keyboard-interactive");
}

/// The labels of a dialog's extra content, visible or not.
fn texts_of(dialog: &QuestionDialog) -> Vec<String> {
    all_widgets(dialog)
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
        .map(|label| label.text().to_string())
        .collect()
}

/// The text of `side`'s address bar.
fn address_text(window: &LcmdWindow, side: Side) -> String {
    let mut found = Vec::new();
    widgets(window.panel(side).navigation().upcast_ref(), &mut found);
    found
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Entry>().ok())
        .last()
        .expect("address entry")
        .text()
        .to_string()
}

fn known_hosts_lines(ssh: &Ssh) -> Vec<String> {
    std::fs::read_to_string(&ssh.known_hosts)
        .unwrap_or_default()
        .lines()
        .map(ToOwned::to_owned)
        .collect()
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_host_keys_from_keyscan_are_shown_and_trusted_only_on_request() {
    let harness = Harness::new("sftpkeyscan");
    let Some(mut ssh) = Ssh::start("keyscan") else {
        return;
    };
    // Two host keys: one line per key type is added.
    ssh.restart(&["host_key", "ecdsa_host_key"]);
    let uri = ssh.uri("a");
    let result = harness.mount_later(&uri);
    let dialog = harness.wait_question("Verify the server's identity");
    assert_eq!(
        responses(&dialog),
        [
            ("cancel".to_owned(), "Cancel".to_owned()),
            ("trust".to_owned(), "Trust and connect".to_owned()),
        ],
        "lcmd's own question: GVfs's was refused"
    );
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    let texts = labels(&dialog);
    for key in ["host_key", "ecdsa_host_key"] {
        let fingerprint = ssh.fingerprint(key);
        assert!(texts.contains(&fingerprint), "{fingerprint} in {texts:?}");
    }
    assert!(texts.iter().any(|text| text == "ED25519"), "{texts:?}");
    assert!(texts.iter().any(|text| text == "ECDSA"), "{texts:?}");
    assert!(
        dialog.body().contains("administrator gives you"),
        "{}",
        dialog.body()
    );
    assert_eq!(asked().1, 1, "GVfs asked once");
    screenshots("sftp-keyscan-host-keys");
    // Enter answers the default: refuse, and nothing is remembered.
    dialog.respond(&dialog.default_response().unwrap());
    assert_eq!(harness.wait_result(&result), Err(MountFailure::Cancelled));
    assert!(!mounted(&uri));
    assert_eq!(known_hosts_lines(&ssh), Vec::<String>::new());

    // Trusting adds exactly those keys and connects without a second
    // question.
    let result = harness.mount_later(&uri);
    let dialog = harness.wait_question("Verify the server's identity");
    dialog.respond("trust");
    assert_eq!(harness.wait_result(&result), Ok(()));
    let mut lines = known_hosts_lines(&ssh);
    lines.sort();
    let name = format!("{}-host", ssh.prefix);
    let mut expected: Vec<String> = ["host_key", "ecdsa_host_key"]
        .iter()
        .map(|key| {
            let public = std::fs::read_to_string(ssh.key(&format!("{key}.pub"))).unwrap();
            let mut fields = public.split_whitespace();
            format!(
                "{name} {} {}",
                fields.next().unwrap(),
                fields.next().unwrap()
            )
        })
        .collect();
    expected.sort();
    assert_eq!(lines, expected, "exactly one line per key type");
    assert_eq!(
        asked().1,
        2,
        "one GVfs question per mount, none after trusting"
    );
    assert!(harness.question().is_none());
    unmount_and_log_out(&uri);
    assert_eq!(harness.mount(&uri), Ok(()));
    assert_eq!(asked().1, 2, "known now: no question");
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_trusted_host_keys_are_hashed_like_ssh_would() {
    let harness = Harness::new("sftphashed");
    let Some(ssh) = Ssh::start("hashed") else {
        return;
    };
    ssh.configure_with("user_key", "  HashKnownHosts yes\n");
    let uri = ssh.uri("a");
    let result = harness.mount_later(&uri);
    harness
        .wait_question("Verify the server's identity")
        .respond("trust");
    assert_eq!(harness.wait_result(&result), Ok(()));
    let lines = known_hosts_lines(&ssh);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("|1|"), "{lines:?}");
    assert!(!lines[0].contains(&ssh.prefix), "the name is hashed");
    let found = Command::new("ssh-keygen")
        .arg("-F")
        .arg(format!("{}-host", ssh.prefix))
        .arg("-f")
        .arg(&ssh.known_hosts)
        .output()
        .unwrap();
    assert!(
        found.status.success(),
        "ssh-keygen -F finds the hashed name"
    );
    unmount_and_log_out(&uri);
    let questions = asked().1;
    assert_eq!(harness.mount(&uri), Ok(()));
    assert_eq!(asked().1, questions);
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_a_key_changed_after_the_scan_is_refused_by_ssh() {
    let harness = Harness::new("sftpscanchanged");
    let Some(mut ssh) = Ssh::start("scanchanged") else {
        return;
    };
    let uri = ssh.uri("a");
    let result = harness.mount_later(&uri);
    let dialog = harness.wait_question("Verify the server's identity");
    assert!(labels(&dialog).contains(&ssh.fingerprint("host_key")));
    // Between the scan and the next connection the server presents another
    // key (of the same type): ssh refuses it.
    ssh.restart(&["other_host_key"]);
    dialog.respond("trust");
    let warning = harness.wait_question("Warning: the server's identity has changed");
    assert_eq!(
        responses(&warning),
        [("close".to_owned(), "Close".to_owned())]
    );
    let Err(MountFailure::Explained(text)) = harness.wait_result(&result) else {
        panic!("a changed host key is explained");
    };
    assert!(text.contains("man-in-the-middle"), "{text}");
    assert!(!mounted(&uri));
    harness.close_dialogs();
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_key_file_location_asks_before_the_include_and_shows_the_real_host() {
    let harness = Harness::new("sftpkeyfile");
    let Some(ssh) = Ssh::start("keyfile") else {
        return;
    };
    ssh.configure_for_aliases(false);
    ssh.trust_address();
    // A key outside ~/.ssh, and only that key.
    let key = ssh.key("user_key");
    let location = ssh.key_location(&key, true);
    harness
        .window
        .save_config_setting("network.locations", &vec![location.clone()])
        .unwrap();
    let home = core_ssh::ssh_home().unwrap();
    let user_config = lcmd_core::network::ssh_alias::user_config_path(&home);
    let before = std::fs::read_to_string(&user_config).unwrap();

    // Refused: ~/.ssh/config is not touched, and the failure says why.
    let result = Rc::new(RefCell::new(None));
    let slot = result.clone();
    let _cancel = crate::network::mount_location(&harness.window, &harness.window, &location, {
        move |outcome| *slot.borrow_mut() = Some(outcome)
    });
    let dialog = harness.wait_question("Let SSH read lcmd's settings?");
    assert!(
        texts_of(&dialog)
            .iter()
            .any(|text| text == lcmd_core::network::ssh_alias::INCLUDE_LINE),
        "the exact line is shown"
    );
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    screenshots("sftp-key-file-include");
    dialog.respond("cancel");
    let Err(MountFailure::Explained(text)) = harness.wait_result(&result) else {
        panic!("a refused Include is explained");
    };
    assert!(text.contains("was not changed"), "{text}");
    assert_eq!(std::fs::read_to_string(&user_config).unwrap(), before);
    assert!(!lcmd_core::network::ssh_alias::backup_path(&home).exists());

    // Accepted: the line goes on top, a backup is kept, and the key logs in.
    let slot = result.clone();
    let _cancel = crate::network::mount_location(&harness.window, &harness.window, &location, {
        move |outcome| *slot.borrow_mut() = Some(outcome)
    });
    harness
        .wait_question("Let SSH read lcmd's settings?")
        .respond("add");
    assert_eq!(harness.wait_result(&result), Ok(()));
    let after = std::fs::read_to_string(&user_config).unwrap();
    assert!(
        after.starts_with(lcmd_core::network::ssh_alias::INCLUDE_LINE),
        "{after}"
    );
    assert_eq!(
        std::fs::read_to_string(lcmd_core::network::ssh_alias::backup_path(&home)).unwrap(),
        before
    );
    let generated =
        std::fs::read_to_string(lcmd_core::network::ssh_alias::generated_config_path(&home))
            .unwrap();
    assert!(
        generated.contains(&format!("IdentityFile \"{}\"", key.display())),
        "{generated}"
    );
    assert!(generated.contains("IdentitiesOnly yes"), "{generated}");
    assert_eq!(asked(), (0, 0), "no password, passphrase or host question");

    // The panel shows the real host, never the alias.
    crate::network::connect_location(&harness.window, Side::Left, &location);
    harness.wait("listing", &|| {
        harness.window.with_active_tab(Side::Left, |tab| {
            matches!(tab.load, LoadState::Loaded { .. })
                && matches!(&tab.location, Location::Remote { uri } if uri.contains("lcmd-"))
        })
    });
    let shown = address_text(&harness.window, Side::Left);
    assert_eq!(shown, format!("sftp://127.0.0.1:{}/", ssh.port));
    let title = harness.window.title().unwrap_or_default().to_string();
    assert!(!title.contains("lcmd-"), "{title}");
    // A typed real address goes through the alias.
    assert_eq!(
        crate::network::ssh_alias::aliased(&format!("sftp://127.0.0.1:{}/tmp", ssh.port))
            .as_deref()
            .map(|uri| uri.contains("lcmd-")),
        Some(true)
    );

    // Next time: no question.
    unmount_and_log_out(&lcmd_core::network::ssh_alias::location_mount_uri(
        &location,
    ));
    assert_eq!(harness.mount_location(&location), Ok(()));
    assert!(harness.question().is_none());
}

/// The network locations window with the form of `existing` (`None`: a new
/// location) on it.
fn location_form(harness: &Harness, existing: Option<NetworkLocation>) -> Rc<EditForm> {
    crate::network::net_locations::open(&harness.window);
    let manager = crate::network::net_locations::current().unwrap();
    EditForm::open(&manager, existing);
    harness.wait("form open", &|| manager.form.borrow().is_some());
    manager.form.borrow().clone().unwrap()
}

/// Saves the form and closes the network locations window.
fn save_form(harness: &Harness, form: &Rc<EditForm>) {
    let manager = crate::network::net_locations::current().unwrap();
    form.submit();
    harness.wait("form closed", &|| manager.form.borrow().is_none());
    manager.dialog.close();
}

fn saved_locations(harness: &Harness) -> Vec<NetworkLocation> {
    harness.window.config_snapshot().network.locations
}

/// The form of a new location for the server of `ssh`, with its key file.
fn form_with_key(harness: &Harness, ssh: &Ssh) -> Rc<EditForm> {
    let form = location_form(harness, None);
    assert!(!form.include_add.get_visible(), "no key file, no offer");
    form.host.set_text("127.0.0.1");
    form.port.set_text(&ssh.port.to_string());
    form.key_file
        .set_text(&ssh.key("user_key").display().to_string());
    form
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_key_file_form_offers_the_include_line() {
    use lcmd_core::network::ssh_alias as alias;
    let harness = Harness::new("sftpkeyform");
    let Some(ssh) = Ssh::start("keyform") else {
        return;
    };
    ssh.configure_for_aliases(false);
    ssh.trust_address();
    let home = core_ssh::ssh_home().unwrap();
    let user_config = alias::user_config_path(&home);
    let before = std::fs::read_to_string(&user_config).unwrap();
    let unchanged = || {
        assert_eq!(std::fs::read_to_string(&user_config).unwrap(), before);
        assert!(!alias::backup_path(&home).exists());
    };

    let form = form_with_key(&harness, &ssh);
    harness.wait("the offer", &|| form.include_add.get_visible());
    assert!(!form.include_add.is_active(), "off unless chosen");
    assert!(
        all_widgets(&form.include_line)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .any(|label| label.text() == alias::INCLUDE_LINE),
        "the exact line is shown"
    );
    assert!(
        !alias::generated_config_path(&home).exists(),
        "finding out leaves nothing behind"
    );
    unchanged();
    screenshots("sftp-key-file-form");
    if std::env::var_os("LCMD_SHOT_DIR").is_some() {
        crate::tests::test_input::resize_shown_window(&harness.window, 360, 720);
        harness.wait("a narrow window", &|| harness.window.width() <= 360);
        Harness::pump(Duration::from_millis(500));
        screenshots("sftp-key-file-form-360");
        crate::tests::test_input::resize_shown_window(&harness.window, 1100, 800);
        harness.wait("a wide window", &|| harness.window.width() > 360);
    }

    // Only for SFTP with a key file.
    let key = form.key_file.text();
    form.key_file.set_text("");
    assert!(!form.include_add.get_visible());
    form.key_file.set_text(&key);
    assert!(form.include_add.get_visible());
    let sftp = form.protocol.selected();
    form.protocol.set_selected(sftp + 1);
    assert!(!form.include_add.get_visible());
    form.protocol.set_selected(sftp);
    assert!(form.include_add.get_visible());

    // Saved with the switch off: nothing is written, and the login asks.
    save_form(&harness, &form);
    Harness::pump(Duration::from_millis(500));
    unchanged();
    let location = saved_locations(&harness).remove(0);
    assert_eq!(location.key_file.as_deref(), Some(key.as_str()));
    ssh.mounted
        .borrow_mut()
        .push(alias::location_mount_uri(&location));
    let result = Rc::new(RefCell::new(None));
    let slot = result.clone();
    let _cancel = crate::network::mount_location(&harness.window, &harness.window, &location, {
        move |outcome| *slot.borrow_mut() = Some(outcome)
    });
    let dialog = harness.wait_question("Let SSH read lcmd's settings?");
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    dialog.respond("cancel");
    assert!(harness.wait_result(&result).is_err());
    unchanged();

    // Switched on: saving adds the line, keeping a copy of the file.
    let form = location_form(&harness, Some(location.clone()));
    harness.wait("the offer", &|| form.include_add.get_visible());
    form.include_add.set_active(true);
    save_form(&harness, &form);
    harness.wait("the line", &|| {
        std::fs::read_to_string(&user_config)
            .is_ok_and(|text| text.starts_with(alias::INCLUDE_LINE))
    });
    assert_eq!(
        std::fs::read_to_string(alias::backup_path(&home)).unwrap(),
        before
    );
    assert_eq!(harness.mount_location(&location), Ok(()));
    assert!(harness.question().is_none());

    // With the line there, the form does not offer it.
    let form = location_form(&harness, Some(location));
    harness.wait("found out", &|| form.include_needed() == Some(false));
    assert!(!form.include_add.get_visible());
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_key_file_form_saves_the_location_when_the_line_cannot_be_written() {
    use lcmd_core::network::ssh_alias as alias;
    let harness = Harness::new("sftpkeyreadonly");
    let Some(ssh) = Ssh::start("keyreadonly") else {
        return;
    };
    ssh.configure_for_aliases(false);
    let home = core_ssh::ssh_home().unwrap();
    let user_config = alias::user_config_path(&home);
    let before = std::fs::read_to_string(&user_config).unwrap();
    let form = form_with_key(&harness, &ssh);
    harness.wait("the offer", &|| form.include_add.get_visible());
    form.include_add.set_active(true);
    let mode = |mode| {
        std::fs::set_permissions(&user_config, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    mode(0o400);
    save_form(&harness, &form);
    harness.wait("said so", &|| {
        all_widgets(&harness.window)
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
            .any(|label| label.text().contains("~/.ssh/config cannot be changed"))
    });
    mode(0o600);
    assert_eq!(saved_locations(&harness).len(), 1);
    assert_eq!(std::fs::read_to_string(&user_config).unwrap(), before);
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_key_file_location_still_uses_the_agent_unless_only_its_key() {
    let harness = Harness::new("sftpkeyagent");
    let Some(mut ssh) = Ssh::start("keyagent") else {
        return;
    };
    ssh.configure_for_aliases(true);
    ssh.trust_address();
    ssh.start_agent();
    ssh.add_to_agent("user_key");
    // The location's key is not one the server knows; the agent's is.
    let stray = ssh.key("stray_key");

    // "Use only this key": the agent's other key is not offered. (First:
    // GVfs's ssh shares one connection per server and user, so a mount
    // made before would let this one in without a login.)
    let only = ssh.key_location(&stray, true);
    let result = harness.mount_location(&only);
    let Err(MountFailure::Explained(text)) = result else {
        panic!("refused with only the stray key: {result:?}");
    };
    assert!(text.starts_with("The server refused the login."), "{text}");
    harness.close_dialogs();

    // Without it, the agent's key logs in.
    let mut with_agent = ssh.key_location(&stray, false);
    with_agent.id = lcmd_core::network::new_location_id().unwrap();
    ssh.mounted
        .borrow_mut()
        .push(lcmd_core::network::ssh_alias::location_mount_uri(
            &with_agent,
        ));
    assert_eq!(harness.mount_location(&with_agent), Ok(()));
    assert_eq!(asked(), (0, 0));
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_key_file_location_adds_the_key_to_the_agent_only_when_told() {
    let harness = Harness::new("sftpkeyoffer");
    let Some(mut ssh) = Ssh::start("keyoffer") else {
        return;
    };
    ssh.configure_for_aliases(true);
    ssh.trust_address();
    ssh.start_agent();
    let location = ssh.key_location(&ssh.key("encrypted_key"), true);
    let uri = lcmd_core::network::ssh_alias::location_mount_uri(&location);
    // The file as lcmd 0.5.0 left it.
    let home = core_ssh::ssh_home().unwrap();
    let alias = lcmd_core::network::ssh_alias::SshAlias::for_location(&location).unwrap();
    let old = format!(
        "{}  AddKeysToAgent yes\n",
        lcmd_core::network::ssh_alias::generated_config(&[alias])
    );
    lcmd_core::network::ssh_alias::write_generated_config(&home, &old).unwrap();

    let connect = |add: Option<bool>| {
        let result = Rc::new(RefCell::new(None));
        let slot = result.clone();
        let _cancel =
            crate::network::mount_location(&harness.window, &harness.window, &location, {
                move |outcome| *slot.borrow_mut() = Some(outcome)
            });
        let dialog = harness.wait_question("Key passphrase");
        unlock(&dialog, PASSPHRASE, add);
        assert_eq!(harness.wait_result(&result), Ok(()));
    };
    // Unticked: the key stays out of the agent, and the next connection asks
    // for the passphrase again.
    for round in 1..=2 {
        connect(None);
        Harness::pump(Duration::from_millis(500));
        assert!(harness.question().is_none());
        assert_eq!(core_ssh::agent_key_count(), Some(0), "round {round}");
        assert_eq!(asked(), (round, 0));
        unmount_and_log_out(&uri);
    }
    let generated =
        std::fs::read_to_string(lcmd_core::network::ssh_alias::generated_config_path(&home))
            .unwrap();
    assert!(!generated.contains("AddKeysToAgent"), "{generated}");

    // Ticked: the next connection is silent.
    connect(Some(true));
    harness.wait("key in the agent", &|| {
        core_ssh::agent_key_count() == Some(1)
    });
    unmount_and_log_out(&uri);
    let before = asked();
    assert_eq!(harness.mount_location(&location), Ok(()));
    assert_eq!(asked(), before);
    unmount_and_log_out(&uri);

    // The user's own AddKeysToAgent applies to the location too.
    clear_agent();
    let mut config = std::fs::read_to_string(&ssh.config_file).unwrap();
    config.push_str("  AddKeysToAgent yes\n");
    std::fs::write(&ssh.config_file, config).unwrap();
    connect(Some(false));
    assert_eq!(core_ssh::agent_key_count(), Some(1), "added by ssh");
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_missing_key_file_of_a_location_is_explained() {
    let harness = Harness::new("sftpkeymissing");
    let Some(ssh) = Ssh::start("keymissing") else {
        return;
    };
    ssh.configure_for_aliases(true);
    ssh.trust_address();
    let missing = ssh.dir.join("missing_key");
    let location = ssh.key_location(&missing, true);
    let Err(MountFailure::Explained(text)) = harness.mount_location(&location) else {
        panic!("a missing key file is explained");
    };
    assert!(
        text.contains(&format!(
            "The key file {} does not exist.",
            missing.display()
        )),
        "{text}"
    );
    harness.wait_question("Could not log in to Key file test");
    harness.close_dialogs();
}

/// The text of every file in `dir`.
fn saved_texts(dir: &Path) -> String {
    let mut text = String::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        if let Ok(contents) = std::fs::read_to_string(entry.path()) {
            text.push_str(&contents);
        }
    }
    text
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_auth_bookmarks_and_session_of_a_key_file_location_save_the_real_host() {
    let harness = Harness::new("sftpkeysaved");
    let Some(ssh) = Ssh::start("keysaved") else {
        return;
    };
    ssh.configure_for_aliases(true);
    ssh.trust_address();
    let location = ssh.key_location(&ssh.key("user_key"), true);
    harness
        .window
        .save_config_setting("network.locations", &vec![location.clone()])
        .unwrap();
    let alias = lcmd_core::network::ssh_alias::alias_host(&location.id);
    let alias_root = lcmd_core::network::ssh_alias::location_mount_uri(&location);
    assert!(alias_root.contains(&alias), "{alias_root}");
    let real_root = format!("sftp://127.0.0.1:{}/", ssh.port);
    let folder = ssh.dir.to_str().unwrap().trim_start_matches('/').to_owned();

    // A folder of the location, bookmarked.
    assert_eq!(harness.mount_location(&location), Ok(()));
    harness.navigate(Side::Left, &format!("{alias_root}{folder}"));
    harness
        .window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
    harness.window.add_bookmark();
    Harness::pump(Duration::from_millis(300));
    let real_folder = format!("{real_root}{folder}");
    let bookmarks = harness.window.config_snapshot().places.bookmarks;
    assert_eq!(
        bookmarks.last().map(|bookmark| bookmark.location.as_str()),
        Some(real_folder.as_str())
    );

    // Quit: neither the configuration nor the session names the alias.
    let session_file = harness.directory.join("session.toml");
    let mut store = lcmd_core::SessionStore::open_at(&session_file).unwrap();
    crate::window::session_windows::record_quit(store.session_mut());
    store.save().unwrap();
    let saved = format!(
        "{}{}",
        saved_texts(&harness.directory.join("config")),
        saved_texts(&harness.directory)
    );
    assert!(!saved.contains(&alias), "{saved}");
    assert!(saved.contains(&real_folder), "{saved}");

    // Restart: the session's folder and the bookmark go through the alias.
    unmount_and_log_out(&alias_root);
    let restored = lcmd_core::SessionStore::open_at(&session_file).unwrap();
    let tab = &restored.session().windows[0].panels[0].tabs[0];
    assert_eq!(
        tab.location.to_location(),
        Some(remote(&format!("{alias_root}{folder}")))
    );
    let config = ConfigStore::open(Some(&harness.directory.join("config"))).unwrap();
    let bookmark = config.config().places.bookmarks.last().unwrap().clone();
    let Some(opened) = lcmd_core::places::to_location(&bookmark.location) else {
        panic!("a valid bookmark: {bookmark:?}");
    };
    assert_eq!(opened, remote(&format!("{alias_root}{folder}")));
    // Opening the bookmark (its real address, as a typed one would be)
    // mounts through the alias, with the key, without a question.
    harness
        .window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Right));
    harness
        .window
        .dispatch(lcmd_core::Msg::Navigate(remote(&real_folder)));
    harness.wait("the panel tried the bookmark", &|| {
        harness.window.with_active_tab(Side::Right, |tab| {
            tab.location == opened
                && matches!(
                    tab.load,
                    LoadState::Failed { .. } | LoadState::Loaded { .. }
                )
        })
    });
    let remounted = Rc::new(RefCell::new(false));
    let flag = remounted.clone();
    if !mounted(&alias_root) {
        assert!(crate::network::remount(
            &harness.window,
            Side::Right,
            move || {
                *flag.borrow_mut() = true;
            }
        ));
        harness.wait("remounted", &|| *remounted.borrow());
    }
    assert!(mounted(&alias_root));
    assert_eq!(asked(), (0, 0), "the key logged in");
    assert!(harness.question().is_none());
    assert!(!address_text(&harness.window, Side::Right).contains(&alias));
}

/// Turns the built-in SFTP client on or off as Preferences would.
fn use_builtin_sftp(harness: &Harness, on: bool) {
    harness
        .window
        .save_config_setting("network.sftp_builtin", &on)
        .unwrap();
    harness.window.apply_settings_update("network.sftp_builtin");
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_builtin_turned_off_retry_opens_a_key_file_location_through_its_alias() {
    let harness = Harness::new("sftpretryalias");
    let Some(ssh) = Ssh::start("retryalias") else {
        return;
    };
    ssh.configure_for_aliases(true);
    ssh.trust_address();
    let location = ssh.key_location(&ssh.key("user_key"), true);
    use_builtin_sftp(&harness, true);
    harness
        .window
        .save_config_setting("network.locations", &vec![location.clone()])
        .unwrap();
    let folder = ssh.dir.to_str().unwrap().trim_start_matches('/').to_owned();
    let real = format!("sftp://127.0.0.1:{}/{folder}", ssh.port);
    let loaded = |location: &Location| {
        harness.window.with_active_tab(Side::Left, |tab| {
            tab.location == *location && matches!(tab.load, LoadState::Loaded { .. })
        })
    };
    harness
        .window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
    crate::network::connect_location(&harness.window, Side::Left, &location);
    let root = format!("sftp://127.0.0.1:{}/", ssh.port);
    harness.wait("connected by the built-in client", &|| {
        loaded(&remote(&root))
    });
    harness.navigate(Side::Left, &real);

    // Off: the panel still names the real host, which GVfs has not mounted.
    use_builtin_sftp(&harness, false);
    harness.window.dispatch(lcmd_core::Msg::Refresh);
    harness.wait("not mounted", &|| {
        harness.window.with_active_tab(Side::Left, |tab| {
            matches!(tab.load, LoadState::Failed { .. })
        })
    });
    harness
        .window
        .panel(Side::Left)
        .diagnosis_retry_button()
        .emit_clicked();
    let alias_root = lcmd_core::network::ssh_alias::location_mount_uri(&location);
    let aliased = remote(&format!("{alias_root}{folder}"));
    harness.wait("listed through the alias", &|| loaded(&aliased));
    unmount(&alias_root);
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_builtin_connect_from_the_manager_leaves_the_keys_in_the_panel() {
    let harness = Harness::new("sftpmanagerfocus");
    let Some(ssh) = Ssh::start("managerfocus") else {
        return;
    };
    ssh.configure_for_aliases(true);
    let location = ssh.key_location(&ssh.key("user_key"), true);
    use_builtin_sftp(&harness, true);
    harness
        .window
        .save_config_setting("network.locations", &vec![location])
        .unwrap();
    harness
        .window
        .dispatch(lcmd_core::Msg::SwitchActiveTo(Side::Left));
    harness.window.focus_active_panel();
    let focus_in_panel = || {
        let view = harness.window.panel(Side::Left).view();
        gtk::prelude::GtkWindowExt::focus(&harness.window)
            .is_some_and(|focus| focus == view || focus.is_ancestor(&view))
    };
    harness.wait("focus in the panel", &focus_in_panel);

    // The dialogs animate, as on a desktop: the manager is still closing
    // when the question opens.
    harness.window.settings().set_gtk_enable_animations(true);
    crate::network::net_locations::open(&harness.window);
    Harness::pump(Duration::from_millis(500));
    let manager = crate::network::net_locations::current().unwrap();
    let mut found = Vec::new();
    widgets(manager.dialog.upcast_ref(), &mut found);
    let connect = found
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
        .find(|button| button.label().as_deref() == Some("Connect"))
        .unwrap();
    // As a click does.
    connect.grab_focus();
    connect.emit_clicked();
    // The host key question opens while the manager is closing.
    harness
        .wait_question("Verify the server's identity")
        .respond("trust");
    let root = remote(&format!("sftp://127.0.0.1:{}/", ssh.port));
    harness.wait("remote listing", &|| {
        harness.window.with_active_tab(Side::Left, |tab| {
            tab.location == root && matches!(tab.load, LoadState::Loaded { .. })
        })
    });
    Harness::pump(Duration::from_millis(500));
    assert!(
        focus_in_panel(),
        "{:?}",
        gtk::prelude::GtkWindowExt::focus(&harness.window)
    );
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_builtin_asks_for_the_host_key_and_the_passphrase_then_browses() {
    let harness = Harness::new("sftpbuiltin");
    let Some(ssh) = Ssh::start("builtin") else {
        return;
    };
    ssh.configure("encrypted_key");
    let uri = format!("sftp://{}-a/", ssh.prefix);
    assert!(!crate::network::sftp::handles(&uri), "off by default");
    use_builtin_sftp(&harness, true);
    assert!(crate::network::sftp::handles(&uri));

    let result = harness.mount_later(&uri);
    // The host key: its fingerprint, refusing is the default.
    let dialog = harness.wait_question("Verify the server's identity");
    assert!(
        texts_of(&dialog).contains(&ssh.fingerprint("host_key")),
        "shows the fingerprint: {:?}",
        texts_of(&dialog)
    );
    assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
    screenshots("sftp-builtin-host-key");
    dialog.respond("trust");
    // The passphrase of the key the server takes.
    let dialog = harness.wait_question("Key passphrase");
    screenshots("sftp-builtin-passphrase");
    let key = ssh.key("encrypted_key");
    assert!(
        dialog.body().contains(&key.display().to_string()),
        "names the key file: {}",
        dialog.body()
    );
    password_entry(&dialog).set_text("wrong passphrase");
    dialog.respond("unlock");
    // A wrong one is asked again.
    harness.wait("second passphrase question", &|| {
        harness.question().is_some_and(|dialog| {
            texts_of(&dialog).contains(&"The passphrase was not accepted.".to_owned())
        })
    });
    let dialog = harness.question().unwrap();
    password_entry(&dialog).set_text(PASSPHRASE);
    dialog.respond("unlock");
    assert_eq!(harness.wait_result(&result), Ok(()));

    // The key went to known_hosts under the HostKeyAlias of ~/.ssh/config.
    let lines = known_hosts_lines(&ssh);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with(&format!("{}-host ssh-ed25519 ", ssh.prefix)),
        "{lines:?}"
    );
    // The panel lists the server through the built-in client, not GVfs.
    harness.navigate(Side::Left, &uri);
    assert!(!mounted(&uri), "GVfs mounted the server");
    assert!(crate::network::sftp::backend().unwrap().is_connected(&uri));
    // An application gets a temporary copy, so "Open with" is offered.
    harness.wait("Open with is offered", &|| {
        gtk::prelude::ActionGroupExt::is_action_enabled(&harness.window, "open-with-other")
    });

    use_builtin_sftp(&harness, false);
    assert!(!crate::network::sftp::handles(&uri));
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_builtin_refuses_unknown_and_changed_host_keys() {
    let harness = Harness::new("sftpbuiltinkeys");
    let Some(ssh) = Ssh::start("builtinkeys") else {
        return;
    };
    use_builtin_sftp(&harness, true);
    let uri = format!("sftp://{}-a/", ssh.prefix);

    // Escape on the host key question refuses it: nothing is written.
    let result = harness.mount_later(&uri);
    let dialog = harness.wait_question("Verify the server's identity");
    dialog.respond("cancel");
    assert_eq!(harness.wait_result(&result), Err(MountFailure::Cancelled));
    assert_eq!(known_hosts_lines(&ssh), Vec::<String>::new());

    // A changed key is a warning with nothing to accept.
    ssh.trust("other_host_key");
    let before = known_hosts_lines(&ssh);
    let result = harness.mount_later(&uri);
    let dialog = harness.wait_question("Warning: the server's identity has changed");
    assert_eq!(
        responses(&dialog)
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>(),
        ["close"]
    );
    assert!(
        matches!(
            harness.wait_result(&result),
            Err(MountFailure::Explained(_))
        ),
        "a changed key is explained"
    );
    assert_eq!(known_hosts_lines(&ssh), before);
    harness.close_dialogs();

    // The known key connects without asking.
    ssh.trust("host_key");
    assert_eq!(harness.mount(&uri), Ok(()));
    assert!(harness.question().is_none());
}

/// Connect to server with the built-in client keeps an address with a user
/// name and a port, connects to it, and saves the user apart from it.
#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_builtin_connect_dialog_takes_a_user_in_the_address() {
    let harness = Harness::new("sftpuseraddress");
    let Some(ssh) = Ssh::start("useraddress") else {
        return;
    };
    ssh.trust("host_key");
    use_builtin_sftp(&harness, true);
    let user = glib::user_name().to_string_lossy().into_owned();
    let address = format!("sftp://{}-a/", ssh.prefix);
    let typed = lcmd_core::network::uri_with_user(&address, &user);

    crate::network::present(&harness.window, Side::Left, Some(&typed));
    let dialog_widgets = || {
        let mut found = Vec::new();
        if let Some(dialog) = adw::prelude::AdwApplicationWindowExt::visible_dialog(&harness.window)
        {
            widgets(dialog.upcast_ref(), &mut found);
        }
        found
    };
    harness.wait("the dialog", &|| !dialog_widgets().is_empty());
    let found = dialog_widgets();
    let entry = found
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Entry>())
        .find(|entry| entry.text() == typed)
        .expect("the typed address is in the field");
    assert!(WidgetExt::is_visible(entry));
    // With the address filled in, Enter connects: the field has the focus.
    harness.wait("the focus in the address", &|| {
        entry.state_flags().contains(gtk::StateFlags::FOCUS_WITHIN)
    });
    let save = found
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::CheckButton>())
        .find(|check| check.label().as_deref() == Some("Save as network location"))
        .unwrap();
    save.set_active(true);
    found
        .iter()
        .filter_map(|widget| widget.downcast_ref::<gtk::Button>())
        .find(|button| button.label().as_deref() == Some("Connect"))
        .unwrap()
        .emit_clicked();
    harness.wait("the server's folder", &|| {
        harness.window.with_active_tab(Side::Left, |tab| {
            matches!(tab.load, LoadState::Loaded { .. }) && tab.location == remote(&typed)
        })
    });
    let locations = harness.window.config_snapshot().network.locations;
    assert_eq!(locations.len(), 1, "{locations:?}");
    assert_eq!(locations[0].uri, address);
    assert_eq!(locations[0].username.as_deref(), Some(user.as_str()));

    // An address of the connected server typed in the path bar: the keyboard
    // goes back to the panel, so Tab switches panels again.
    let folder = format!("{typed}tmp");
    harness.window.edit_path();
    let entry = harness.window.path_entry();
    entry.set_text(&folder);
    entry.emit_activate();
    harness.wait("the typed folder", &|| {
        harness.window.with_active_tab(Side::Left, |tab| {
            matches!(tab.load, LoadState::Loaded { .. }) && tab.location == remote(&folder)
        })
    });
    harness.wait("the focus in the panel", &|| {
        let view = harness.window.panel(Side::Left).view();
        gtk::prelude::GtkWindowExt::focus(&harness.window)
            .is_some_and(|focus| focus == view || focus.is_ancestor(&view))
    });
}

/// The address of a file typed in the path bar shows it in its folder, with
/// the built-in client and through `GVfs`; a server not connected to is not
/// asked, and a path of nothing is left to the panel.
#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
fn sftp_path_bar_address_of_a_file_puts_the_cursor_on_it() {
    let harness = Harness::new("sftppathbar");
    let Some(ssh) = Ssh::start("pathbar") else {
        return;
    };
    ssh.trust("host_key");
    let folder = harness.directory.join("work/a b");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("file name.txt"), "x").unwrap();
    std::fs::write(folder.join("other.txt"), "x").unwrap();
    for (name, builtin) in [("gvfs", false), ("builtin", true)] {
        use_builtin_sftp(&harness, builtin);
        let uri = ssh.uri(name);
        assert_eq!(harness.mount(&uri), Ok(()), "{name}");
        harness.navigate(Side::Left, &uri);
        let base = format!("{}{}", uri.trim_end_matches('/'), folder.display());
        let base = base.replace(' ', "%20");
        for (typed, file) in [
            (format!("{base}/file%20name.txt"), "file name.txt"),
            (format!("\"{base}/other.txt\"\n"), "other.txt"),
        ] {
            harness.navigate(Side::Left, &uri);
            harness.window.edit_path();
            let entry = harness.window.path_entry();
            entry.set_text(&typed);
            entry.emit_activate();
            harness.wait(&format!("{name}: cursor on {file}"), &|| {
                harness.window.location(Side::Left) == remote(&base)
                    && harness.window.with_active_tab(Side::Left, |tab| {
                        tab.cursor
                            .as_ref()
                            .is_some_and(|cursor| cursor.name.to_string_lossy() == file)
                    })
            });
            assert!(!entry.has_css_class("error"));
        }
    }
}

/// The widget `name` of the open Properties dialog.
fn in_properties<T: IsA<gtk::Widget>>(harness: &Harness, name: &str) -> T {
    let find = || -> Option<T> {
        let dialog = adw::prelude::AdwApplicationWindowExt::visible_dialog(&harness.window)?;
        let mut found = Vec::new();
        widgets(dialog.upcast_ref(), &mut found);
        found
            .into_iter()
            .filter(|widget| widget.widget_name() == name)
            .find_map(|widget| widget.downcast::<T>().ok())
    };
    harness.wait(name, &|| find().is_some());
    find().unwrap()
}

#[test]
#[ignore = "requires isolated X11, a dedicated GTK thread and OpenSSH"]
#[allow(clippy::too_many_lines)]
fn sftp_builtin_properties_and_context_menu_change_server_items() {
    use crate::properties::Page;

    let harness = Harness::new("sftpprops");
    let Some(ssh) = Ssh::start("props") else {
        return;
    };
    ssh.trust("host_key");
    use_builtin_sftp(&harness, true);
    // The server runs here: the files are looked at directly.
    let files = ssh.dir.join("files");
    std::fs::create_dir_all(files.join("tree")).unwrap();
    for name in ["a.txt", "b.txt", "tree/inner.txt"] {
        std::fs::write(files.join(name), "x").unwrap();
        std::fs::set_permissions(files.join(name), std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    std::fs::set_permissions(files.join("tree"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let mode_of = |name: &str| {
        std::fs::metadata(files.join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    };
    let root = format!("sftp://{}-a", ssh.prefix);
    assert_eq!(harness.mount(&format!("{root}/")), Ok(()));
    let folder = format!("{root}{}", files.display());
    harness.navigate(Side::Left, &folder);

    let panel = harness.window.panel(Side::Left);
    let listed = |name: &str| {
        panel
            .entries()
            .iter()
            .find(|entry| entry.name == name)
            .map(|entry| (**entry).clone())
    };
    let cursor_on = |name: &str| {
        harness.wait(name, &|| listed(name).is_some());
        panel.select_location(&listed(name).unwrap().location);
        Harness::pump(Duration::from_millis(100));
    };
    let closed =
        || adw::prelude::AdwApplicationWindowExt::visible_dialog(&harness.window).is_none();
    let apply = || {
        let button = in_properties::<gtk::Button>(&harness, "properties-apply");
        assert!(button.is_sensitive(), "Apply is enabled");
        button.emit_clicked();
        harness.wait("editor closed", &closed);
    };

    // One file: permissions and time are offered, the owner is only shown.
    cursor_on("a.txt");
    harness
        .window
        .interactions()
        .open_properties(Page::Permissions);
    let octal = in_properties::<adw::EntryRow>(&harness, "properties-octal");
    assert!(octal.is_sensitive());
    assert_eq!(octal.text(), "0644");
    let owner = in_properties::<adw::ComboRow>(&harness, "properties-owner");
    assert!(!owner.is_sensitive());
    assert!(in_properties::<adw::EntryRow>(&harness, "properties-modified").is_sensitive());
    Harness::pump(Duration::from_millis(500));
    screenshots("sftp-builtin-properties");
    octal.set_text("0750");
    apply();
    harness.wait("mode of a.txt", &|| mode_of("a.txt") == 0o750);
    harness.wait("panel shows the new mode", &|| {
        listed("a.txt").is_some_and(|entry| entry.attrs.unix_mode == Some(0o750))
    });

    // Several items, one bit mixed: only the edited bit changes.
    for name in ["a.txt", "b.txt"] {
        cursor_on(name);
        let key = listed(name).unwrap().key();
        harness
            .window
            .dispatch(lcmd_core::Msg::ToggleMarkEntry(key));
    }
    harness
        .window
        .interactions()
        .open_properties(Page::Permissions);
    let owner_exec = in_properties::<gtk::CheckButton>(&harness, "properties-bit-0100");
    assert!(owner_exec.is_inconsistent());
    in_properties::<gtk::CheckButton>(&harness, "properties-bit-0002").set_active(true);
    apply();
    harness.wait("modes of both", &|| {
        mode_of("a.txt") == 0o752 && mode_of("b.txt") == 0o646
    });

    // A folder and everything in it.
    harness.window.dispatch(lcmd_core::Msg::ClearMarks);
    cursor_on("tree");
    harness
        .window
        .interactions()
        .open_properties(Page::Permissions);
    adw::prelude::ComboRowExt::set_selected(
        &in_properties::<adw::ComboRow>(&harness, "properties-recursion"),
        1,
    );
    in_properties::<gtk::CheckButton>(&harness, "properties-bit-0001").set_active(false);
    in_properties::<gtk::CheckButton>(&harness, "properties-bit-0004").set_active(false);
    apply();
    harness.wait("modes in the tree", &|| {
        mode_of("tree") == 0o750 && mode_of("tree/inner.txt") == 0o640
    });

    // The context menu of a server item has what local ones have.
    let menu_of = |name: &str| {
        cursor_on(name);
        harness
            .window
            .interactions()
            .show_context_menu(Side::Left, listed(name).as_ref(), (10.0, 10.0))
            .expect("a menu")
    };
    // "Open" and "Open with" too: an application gets a temporary copy.
    let menu = menu_of("a.txt");
    let labels = menu_labels(&menu);
    for wanted in ["Open", "Open with", "Open with other application…"] {
        assert!(labels.iter().any(|label| label == wanted), "{labels:?}");
    }
    for action in ["context-open", "open-with-other"] {
        assert!(
            gtk::prelude::ActionGroupExt::is_action_enabled(&harness.window, action),
            "{action}"
        );
    }
    menu.popdown();
    let choose = |name: &str, action: &str| {
        let menu = menu_of(name);
        let labels = menu_labels(&menu);
        for wanted in ["Rename", "Delete permanently", "Change attributes"] {
            assert!(labels.iter().any(|label| label == wanted), "{labels:?}");
        }
        assert!(!labels.iter().any(|label| label == "Move to trash"));
        gio::prelude::ActionGroupExt::activate_action(&harness.window, action, None);
        menu.popdown();
    };
    let title = || {
        let dialog = adw::prelude::AdwApplicationWindowExt::visible_dialog(&harness.window)?;
        Some(adw::prelude::AdwDialogExt::title(&dialog).to_string())
    };
    let close = || {
        let dialog =
            adw::prelude::AdwApplicationWindowExt::visible_dialog(&harness.window).unwrap();
        adw::prelude::AdwDialogExt::close(&dialog);
        harness.wait("dialog closed", &closed);
    };
    let mark = |names: &[&str]| {
        for name in names {
            cursor_on(name);
            let key = listed(name).unwrap().key();
            harness
                .window
                .dispatch(lcmd_core::Msg::ToggleMarkEntry(key));
        }
    };

    // On an unmarked row only that item, on a marked one all marked ones.
    mark(&["a.txt", "b.txt"]);
    choose("tree", "context-change-attributes");
    harness.wait("editor of the folder", &|| {
        title().as_deref() == Some("tree")
    });
    close();
    choose("a.txt", "context-change-attributes");
    harness.wait("editor of the marked", &|| {
        title().as_deref() == Some("2 items")
    });
    close();

    harness.window.dispatch(lcmd_core::Msg::ClearMarks);
    choose("b.txt", "context-rename");
    let editor = || {
        gtk::prelude::GtkWindowExt::focus(&harness.window)
            .and_then(|focus| focus.ancestor(gtk::Entry::static_type()))
            .and_downcast::<gtk::Entry>()
    };
    harness.wait("name editor", &|| editor().is_some());
    let editor = editor().unwrap();
    editor.set_text("renamed.txt");
    editor.emit_activate();
    harness.wait("renamed on the server", &|| {
        files.join("renamed.txt").exists() && !files.join("b.txt").exists()
    });
    harness.wait("renamed in the panel", &|| listed("renamed.txt").is_some());

    mark(&["a.txt", "renamed.txt"]);
    choose("a.txt", "context-delete");
    let dialog = harness.wait_question("Delete 2 items permanently?");
    dialog.respond("delete");
    harness.wait("deleted on the server", &|| {
        !files.join("a.txt").exists() && !files.join("renamed.txt").exists()
    });
    assert!(files.join("tree/inner.txt").exists());
}

/// Every label of a context menu, sections and submenus included.
fn menu_labels(menu: &gtk::PopoverMenu) -> Vec<String> {
    fn collect(model: &gio::MenuModel, out: &mut Vec<String>) {
        for index in 0..model.n_items() {
            if let Some(label) = model
                .item_attribute_value(index, "label", None)
                .and_then(|value| value.str().map(str::to_owned))
            {
                out.push(label);
            }
            for kind in [gio::MENU_LINK_SECTION, gio::MENU_LINK_SUBMENU] {
                if let Some(linked) = model.item_link(index, kind) {
                    collect(&linked, out);
                }
            }
        }
    }
    let mut labels = Vec::new();
    if let Some(model) = menu.menu_model() {
        collect(&model, &mut labels);
    }
    labels
}
