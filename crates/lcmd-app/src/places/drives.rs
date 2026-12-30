//! Removable drives: listing volumes that are not mounted yet, mounting them,
//! unmounting and ejecting, and keeping the panels off mounts that go away.
//!
//! The decisions that need no GTK are in [`crate::places::mounts`] (which volumes and
//! buttons are offered) and `lcmd_core::places` (where a panel goes when its
//! mount vanishes); this module talks to `GVfs` (udisks) through GIO.
//!
//! Before lcmd unmounts a drive it moves its own panels (also background
//! tabs) and the embedded terminal off it, so the unmount is not "busy"
//! because of lcmd itself. The same happens when a mount disappears without
//! lcmd's doing (another program unmounted it, the drive was unplugged): a
//! panel never keeps a stale listing of a mount that is gone.

// Without the test-only fake source the sources have a single variant.
#![cfg_attr(not(test), allow(irrefutable_let_patterns))]

use std::path::Path;
#[cfg(any(test, windows))]
use std::path::PathBuf;

use gtk::prelude::*;
use lcmd_core::places::{MountRoot, fallback_after_unmount};
use lcmd_core::{Location, Msg, Side};

use crate::i18n::{Fill, gettext};
#[cfg(not(windows))]
use crate::places::mounts::MountFacts;
use crate::places::mounts::{DriveActions, VolumeFacts};
use crate::window::LcmdWindow;
use crate::window::notice::Notice;

/// How long the unmount waits for the panels to let go of the mount (their
/// watchers are replaced when they have navigated).
const SETTLE: std::time::Duration = std::time::Duration::from_millis(250);
/// How often, and how many times at most, the unmount then waits for a
/// terminal shell that was sent off the drive (`PowerShell` takes a moment).
const SHELL_POLL: std::time::Duration = std::time::Duration::from_millis(100);
const SHELL_POLLS: u32 = 50;

/// A volume that is not mounted, as a Places row shows it.
#[derive(Clone)]
pub(crate) struct UnmountedVolume {
    pub name: String,
    pub icon: Option<gio::Icon>,
    // Windows lists no unmounted volumes: there the source has no variant.
    #[cfg_attr(all(windows, not(test)), allow(dead_code))]
    source: VolumeSource,
}

#[derive(Clone)]
enum VolumeSource {
    #[cfg(not(windows))]
    Gio(gio::Volume),
    #[cfg(test)]
    Fake,
}

impl UnmountedVolume {
    /// A stable text for comparing two lists of volumes.
    pub(crate) fn key(&self) -> String {
        #[cfg(not(windows))]
        if let VolumeSource::Gio(volume) = &self.source {
            return format!(
                "{}\0{}",
                volume.uuid().as_deref().unwrap_or_default(),
                self.name
            );
        }
        self.name.clone()
    }
}

#[cfg(test)]
thread_local! {
    /// Volumes shown in Places instead of the volume monitor's (GUI tests
    /// cannot attach drives): the names.
    pub static TEST_VOLUMES: std::cell::RefCell<Option<Vec<String>>> =
        const { std::cell::RefCell::new(None) };
    /// Mount points that count as removable drives: path, can unmount, can eject.
    pub static TEST_TARGETS: std::cell::RefCell<Vec<(PathBuf, bool, bool)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// An unmount or eject error the fake targets fail with (the test then
    /// sees "failed NAME: message" in [`TEST_LOG`]).
    pub static TEST_BUSY: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
    /// What the tests asked for, in order: "mount NAME", "unmount NAME", "eject NAME".
    pub static TEST_LOG: std::cell::RefCell<Vec<String>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The volumes Places lists as "not mounted".
pub(crate) fn unmounted_volumes() -> Vec<UnmountedVolume> {
    #[cfg(test)]
    if let Some(names) = TEST_VOLUMES.with(|fake| fake.borrow().clone()) {
        return names
            .into_iter()
            .map(|name| UnmountedVolume {
                name,
                icon: None,
                source: VolumeSource::Fake,
            })
            .collect();
    }
    #[cfg(not(windows))]
    {
        gio::VolumeMonitor::get()
            .volumes()
            .into_iter()
            .filter(|volume| volume.get_mount().is_none())
            .filter(|volume| {
                crate::places::mounts::lists_unmounted_volume(gio_volume_facts(volume))
            })
            .map(|volume| UnmountedVolume {
                name: volume.name().to_string(),
                icon: Some(volume.symbolic_icon()),
                source: VolumeSource::Gio(volume),
            })
            .collect()
    }
    #[cfg(windows)]
    {
        let _ = VolumeFacts::default();
        Vec::new()
    }
}

/// What GIO says about `volume`.
#[cfg(not(windows))]
fn gio_volume_facts(volume: &gio::Volume) -> VolumeFacts {
    let drive = volume.drive();
    VolumeFacts {
        can_mount: volume.can_mount(),
        should_automount: volume.should_automount(),
        removable: drive
            .as_ref()
            .is_some_and(|drive| drive.is_removable() || drive.is_media_removable()),
    }
}

/// Mounts a volume (asking for a passphrase or a polkit authorisation when
/// needed) and shows the mounted folder in `side`.
pub(crate) fn mount_volume(window: &LcmdWindow, side: Side, volume: &UnmountedVolume) {
    mount_volume_in(window, Some(side), volume);
}

/// Mounts a volume; with a `side` the mounted folder is shown there.
fn mount_volume_in(window: &LcmdWindow, side: Option<Side>, volume: &UnmountedVolume) {
    #[cfg(test)]
    if matches!(volume.source, VolumeSource::Fake) {
        TEST_LOG.with(|log| log.borrow_mut().push(format!("mount {}", volume.name)));
        return;
    }
    #[cfg(not(windows))]
    if let VolumeSource::Gio(gio_volume) = &volume.source {
        let operation = gtk::MountOperation::new(Some(window));
        let name = volume.name.clone();
        let weak = window.downgrade();
        let mounted = gio_volume.clone();
        gio_volume.mount(
            gio::MountMountFlags::NONE,
            Some(&operation),
            None::<&gio::Cancellable>,
            move |result| {
                let Some(window) = weak.upgrade() else { return };
                match result {
                    Ok(()) => {
                        if let Some(side) = side {
                            open_mounted(&window, side, &mounted);
                        }
                    }
                    Err(error) if error.matches(gio::IOErrorEnum::AlreadyMounted) => {
                        if let Some(side) = side {
                            open_mounted(&window, side, &mounted);
                        }
                    }
                    // The user cancelled a passphrase dialog: nothing to say.
                    Err(error) if error.matches(gio::IOErrorEnum::FailedHandled) => {}
                    Err(error) => {
                        // Translators: {name} is a drive name, {error} the reason.
                        let message = gettext("Could not mount {name}: {error}")
                            .fill(&[("name", &name), ("error", &error)]);
                        window.notify(Notice::new(message).high());
                    }
                }
            },
        );
    }
    #[cfg(windows)]
    let _ = (window, side, volume);
}

/// Shows a freshly mounted volume's folder in `side`.
#[cfg(not(windows))]
fn open_mounted(window: &LcmdWindow, side: Side, volume: &gio::Volume) {
    let mount = volume.get_mount().or_else(|| {
        gio::VolumeMonitor::get()
            .mounts()
            .into_iter()
            .find(|mount| mount.volume().as_ref() == Some(volume))
    });
    let Some(mount) = mount else { return };
    let root = mount.root();
    window.dispatch(Msg::SwitchActiveTo(side));
    match root.path() {
        Some(path) => window.dispatch(Msg::Navigate(Location::Local(path))),
        None => window.dispatch(Msg::Navigate(Location::Remote {
            uri: root.uri().to_string(),
        })),
    }
}

/// How a drive is ejected.
#[derive(Clone)]
enum Backend {
    #[cfg(not(windows))]
    Mount { mount: gio::Mount, eject: EjectVia },
    #[cfg(windows)]
    Drive(PathBuf),
    #[cfg(test)]
    Fake,
}

#[cfg(not(windows))]
#[derive(Clone)]
enum EjectVia {
    None,
    Mount,
    Drive(gio::Drive),
    /// A USB stick has no media to eject: it is stopped (powered off).
    Stop(gio::Drive),
}

/// A mounted drive (or share) and what can be done with it.
#[derive(Clone)]
pub(crate) struct Target {
    pub name: String,
    pub actions: DriveActions,
    roots: Vec<MountRoot>,
    backend: Backend,
}

impl Target {
    pub(crate) fn can_unmount(&self) -> bool {
        self.actions.unmount
    }

    pub(crate) fn can_eject(&self) -> bool {
        self.actions.eject
    }
}

/// The mount `location` is on, if lcmd may unmount or eject it.
pub(crate) fn target_for(location: &Location) -> Option<Target> {
    // Not on Windows: resolving a drive letter touches the drive, and a
    // network drive whose server is gone blocks for 20 seconds or more (this
    // runs on the main thread, for every row of Places). Drive letters need
    // no resolving.
    #[cfg(windows)]
    return target_of(location);
    #[cfg(not(windows))]
    {
        let mut candidates = vec![location.clone()];
        if let Location::Local(path) = location
            && let Ok(real) = std::fs::canonicalize(path)
            && real != *path
        {
            candidates.push(Location::Local(real));
        }
        candidates.iter().find_map(target_of)
    }
}

/// The mount a mount point (a Places row) belongs to.
pub(crate) fn target_for_path(path: &Path) -> Option<Target> {
    target_for(&Location::Local(path.to_path_buf()))
}

fn target_of(location: &Location) -> Option<Target> {
    #[cfg(test)]
    {
        let fake = TEST_TARGETS.with(|fake| fake.borrow().clone());
        if let Location::Local(path) = location
            && let Some((root, unmount, eject)) = fake
                .iter()
                .filter(|(root, _, _)| path.starts_with(root))
                .max_by_key(|(root, _, _)| root.components().count())
        {
            return Some(Target {
                name: root
                    .file_name()
                    .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
                actions: DriveActions {
                    unmount: *unmount,
                    eject: *eject,
                },
                roots: vec![MountRoot::Local(root.clone())],
                backend: Backend::Fake,
            });
        }
        if !fake.is_empty() || TEST_VOLUMES.with(|fake| fake.borrow().is_some()) {
            return None;
        }
    }
    #[cfg(not(windows))]
    {
        gio_target(location)
    }
    #[cfg(windows)]
    {
        windows_target(location)
    }
}

#[cfg(not(windows))]
fn roots_of(mount: &gio::Mount) -> Vec<MountRoot> {
    let root = mount.root();
    let mut roots = Vec::new();
    if let Some(path) = root.path() {
        roots.push(MountRoot::Local(path));
    }
    roots.push(MountRoot::Remote(root.uri().to_string()));
    roots
}

#[cfg(not(windows))]
fn gio_target(location: &Location) -> Option<Target> {
    let mount = gio::VolumeMonitor::get()
        .mounts()
        .into_iter()
        .filter(|mount| !mount.is_shadowed())
        .filter_map(|mount| {
            let roots = roots_of(&mount);
            let depth = roots
                .iter()
                .filter(|root| lcmd_core::places::is_on_mount(location, root))
                .map(|root| match root {
                    MountRoot::Local(path) => path.components().count(),
                    MountRoot::Remote(uri) => uri.len(),
                })
                .max()?;
            Some((depth, mount, roots))
        })
        .max_by_key(|(depth, _, _)| *depth)?;
    let (_, mount, _) = mount;
    Some(target_from_mount(mount))
}

/// What can be done with a GIO mount: the target of the Unmount and Eject
/// buttons and commands.
#[cfg(not(windows))]
pub(crate) fn target_from_mount(mount: gio::Mount) -> Target {
    let roots = roots_of(&mount);
    let home = glib::home_dir();
    let system = roots.iter().any(|root| match root {
        MountRoot::Local(path) => crate::places::mounts::is_system_mount(
            path,
            &crate::places::mounts::read_mounts(),
            &home,
        ),
        MountRoot::Remote(_) => false,
    });
    let drive = mount.drive();
    let eject = if mount.can_eject() {
        EjectVia::Mount
    } else if let Some(drive) = drive.clone().filter(gio::Drive::can_eject) {
        EjectVia::Drive(drive)
    } else if let Some(drive) = drive.filter(gio::Drive::can_stop) {
        EjectVia::Stop(drive)
    } else {
        EjectVia::None
    };
    let actions = crate::places::mounts::drive_actions(
        MountFacts {
            can_unmount: mount.can_unmount(),
            can_eject: !matches!(eject, EjectVia::None),
        },
        system,
    );
    Target {
        name: mount.name().to_string(),
        actions,
        roots,
        backend: Backend::Mount { mount, eject },
    }
}

/// Windows: removable and optical drives can be ejected, nothing is unmounted.
#[cfg(windows)]
fn windows_target(location: &Location) -> Option<Target> {
    use lcmd_core::VolumeKind;
    let Location::Local(path) = location else {
        return None;
    };
    // The drives as last read in the background: this runs on the main thread.
    let volume = crate::places::volume_cache::volumes()?
        .into_iter()
        .filter(|volume| matches!(volume.kind, VolumeKind::Removable | VolumeKind::Optical))
        .find(
            |volume| matches!(&volume.location, Location::Local(root) if path.starts_with(root)),
        )?;
    let Location::Local(root) = volume.location else {
        return None;
    };
    Some(Target {
        name: volume.name,
        actions: DriveActions {
            unmount: false,
            eject: true,
        },
        roots: vec![MountRoot::Local(root.clone())],
        backend: Backend::Drive(root),
    })
}

/// Unmounts (or ejects) the drive `window`'s active panel shows; the handler
/// of the "Unmount drive" and "Eject drive" commands.
pub(crate) fn command(window: &LcmdWindow, eject: bool) {
    let location = window.location(window.active());
    match target_for(&location) {
        Some(target) if (eject && target.can_eject()) || (!eject && target.can_unmount()) => {
            run(window, &target, eject, None);
        }
        _ => {
            let message = if eject {
                gettext("This folder is not on a drive that can be ejected")
            } else {
                gettext("This folder is not on a drive that can be unmounted")
            };
            window.notify(Notice::new(message));
        }
    }
}

/// Unmounts or ejects `target`: first moves the panels and the terminal off
/// it, then asks the system (with a mount operation, so that the "drive is
/// busy" question and polkit prompts work). Reports the result with a notice
/// and calls `done` (`true` on success).
pub(crate) fn run(
    window: &LcmdWindow,
    target: &Target,
    eject: bool,
    done: Option<Box<dyn FnOnce(bool)>>,
) {
    let moved = leave_roots(window, &target.roots, &target.name, false);
    let window = window.clone();
    let shell = window.clone();
    let target = target.clone();
    let start = move || start_operation(&window, &target, eject, done);
    if moved {
        glib::timeout_add_local_once(SETTLE, move || when_shell_left(shell, SHELL_POLLS, start));
    } else {
        start();
    }
}

/// Runs `start` once the terminal shell has left (or after `polls` waits:
/// the eject then says what is in use).
fn when_shell_left(window: LcmdWindow, polls: u32, start: impl FnOnce() + 'static) {
    if polls == 0 || !window.terminal_is_leaving() {
        start();
        return;
    }
    glib::timeout_add_local_once(SHELL_POLL, move || {
        when_shell_left(window, polls - 1, start);
    });
}

#[allow(clippy::too_many_lines)]
fn start_operation(
    window: &LcmdWindow,
    target: &Target,
    eject: bool,
    done: Option<Box<dyn FnOnce(bool)>>,
) {
    let name = target.name.clone();
    let weak = window.downgrade();
    let finish = move |result: Result<(), String>| {
        let ok = result.is_ok();
        if let Some(window) = weak.upgrade() {
            match result {
                Ok(()) => {
                    let message = if eject {
                        // Translators: {name} is a drive name; shown after ejecting it.
                        gettext("Safe to remove {name}")
                    } else {
                        // Translators: {name} is a drive name; shown after unmounting it.
                        gettext("Unmounted {name}")
                    };
                    let notice = Notice::new(message.fill(&[("name", &name)]));
                    window.notify(if eject { notice.anywhere() } else { notice });
                }
                Err(error) if error.is_empty() => {}
                Err(mut error) => {
                    // WSL holds drives for as long as a distribution runs, and
                    // lcmd does not end one.
                    if eject && let Some(distribution) = window.running_distribution() {
                        error.push('\n');
                        error.push_str(
                            // Translators: {name} is a Linux distribution of WSL.
                            &gettext(
                                "A shell of {name} runs in the terminal. WSL may hold the drive \
                                 for as long as a distribution runs.",
                            )
                            .fill(&[("name", &distribution)]),
                        );
                    }
                    // Translators: {name} is a drive name, {error} the reason.
                    let message = if eject {
                        gettext("Could not eject {name}: {error}")
                    } else {
                        gettext("Could not unmount {name}: {error}")
                    };
                    window.notify(
                        Notice::new(message.fill(&[("name", &name), ("error", &error)])).high(),
                    );
                }
            }
        }
        if let Some(done) = done {
            done(ok);
        }
    };
    match &target.backend {
        #[cfg(test)]
        Backend::Fake => {
            TEST_LOG.with(|log| {
                log.borrow_mut().push(format!(
                    "{} {}",
                    if eject { "eject" } else { "unmount" },
                    target.name
                ));
            });
            if let Some(error) = TEST_BUSY.with(|busy| busy.borrow().clone()) {
                let text = busy_text(&error, &target.roots);
                TEST_LOG.with(|log| {
                    log.borrow_mut()
                        .push(format!("failed {}: {text}", target.name));
                });
                finish(Err(text));
                return;
            }
            finish(Ok(()));
        }
        #[cfg(not(windows))]
        Backend::Mount { mount, eject: via } => {
            let operation = gtk::MountOperation::new(Some(window));
            let roots = target.roots.clone();
            // Instead of GTK's "volume is busy" question (see `busy.rs`).
            let mut question = crate::places::busy::install(
                operation.upcast_ref(),
                window,
                &target.name,
                &target.roots,
            );
            let callback = move |result: Result<(), glib::Error>| {
                question.finish();
                match result {
                    // Cancelled in lcmd's question: nothing more to say.
                    Err(_) if question.cancelled() => finish(Err(String::new())),
                    Err(error) if error.matches(gio::IOErrorEnum::Busy) => {
                        // Name the programs that keep it busy, off the main thread.
                        let message = error.message().to_owned();
                        glib::spawn_future_local(async move {
                            let plain = message.clone();
                            let text = gio::spawn_blocking(move || busy_text(&message, &roots))
                                .await
                                .unwrap_or(plain);
                            finish(Err(text));
                        });
                    }
                    result => finish(result.map_err(|error| {
                        if error.matches(gio::IOErrorEnum::FailedHandled) {
                            // The user answered a question in a dialog (cancelled).
                            String::new()
                        } else {
                            error.message().to_owned()
                        }
                    })),
                }
            };
            let flags = gio::MountUnmountFlags::NONE;
            let no_cancel = None::<&gio::Cancellable>;
            if !eject {
                mount.unmount_with_operation(flags, Some(&operation), no_cancel, callback);
                return;
            }
            match via {
                EjectVia::Mount => {
                    mount.eject_with_operation(flags, Some(&operation), no_cancel, callback);
                }
                EjectVia::Drive(drive) => {
                    drive.eject_with_operation(flags, Some(&operation), no_cancel, callback);
                }
                EjectVia::Stop(drive) => drive.stop(flags, Some(&operation), no_cancel, callback),
                EjectVia::None => callback(Err(glib::Error::new(
                    gio::IOErrorEnum::NotSupported,
                    &gettext("This drive cannot be ejected"),
                ))),
            }
        }
        #[cfg(windows)]
        Backend::Drive(root) => eject_windows(root.clone(), finish),
    }
}

/// `error` followed by a sentence naming the programs that use the local
/// folders of `roots` (a terminal in the drive, a file open on it), when there
/// are any. Blocking: call it off the main thread. (Windows names them in
/// `eject_windows`.)
#[cfg(any(test, not(windows)))]
fn busy_text(error: &str, roots: &[MountRoot]) -> String {
    let paths: Vec<std::path::PathBuf> = roots
        .iter()
        .filter_map(|root| match root {
            MountRoot::Local(path) => Some(path.clone()),
            MountRoot::Remote(_) => None,
        })
        .collect();
    lcmd_core::platform::blockers::with_blockers(error, &paths)
}

/// Windows: asks the shell to eject the drive (the "Eject" verb of the drive in
/// "This PC", through `PowerShell`: no unsafe code and no COM bindings), then
/// waits for the drive to disappear. The verb reports nothing, so a drive that
/// is still there after a while is "in use".
#[cfg(windows)]
fn eject_windows(root: PathBuf, finish: impl FnOnce(Result<(), String>) + 'static) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    glib::spawn_future_local(async move {
        let result = gio::spawn_blocking(move || {
            let drive = root.to_string_lossy().replace('\'', "''");
            let script = format!(
                "(New-Object -ComObject Shell.Application).Namespace(17).ParseName('{drive}').InvokeVerb('Eject')"
            );
            let status = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .creation_flags(CREATE_NO_WINDOW)
                .status()
                .map_err(|error| error.to_string())?;
            if !status.success() {
                return Err(gettext("Windows could not eject the drive"));
            }
            for _ in 0..20 {
                std::thread::sleep(std::time::Duration::from_millis(500));
                if !root.exists() {
                    return Ok(());
                }
            }
            // Name the programs that use the drive, when the Restart Manager finds them.
            Err(lcmd_core::platform::blockers::with_blockers(
                &gettext("The drive is in use"),
                &[root],
            ))
        })
        .await;
        finish(result.unwrap_or_else(|_| Err(gettext("Windows could not eject the drive"))));
    });
}

/// Moves every tab (also background ones) that shows a place on one of `roots`
/// to the nearest folder that still exists, and the embedded terminal if its
/// shell sits there. With `announce` a notice says so (for mounts that vanish
/// on their own). Returns whether anything moved.
pub(crate) fn leave_roots(
    window: &LcmdWindow,
    roots: &[MountRoot],
    name: &str,
    announce: bool,
) -> bool {
    let home = glib::home_dir();
    let state = window.state_snapshot();
    let mut moves = Vec::new();
    for side in [Side::Left, Side::Right] {
        for tab in &state.panel(side).tabs {
            if let Some(fallback) = roots
                .iter()
                .find_map(|root| fallback_after_unmount(&tab.location, root, &home, Path::is_dir))
            {
                moves.push((side, tab.id, fallback));
            }
        }
    }
    let target = moves.first().map(|(_, _, location)| location.clone());
    let any_moved = !moves.is_empty();
    for (side, tab_id, location) in moves {
        window.dispatch(Msg::NavigateTab {
            side,
            tab_id,
            location,
        });
    }
    let fallback_dir = match &target {
        Some(Location::Local(path)) => path.clone(),
        _ => home.clone(),
    };
    let terminal = window.leave_terminal_dir(
        &|dir: &Path| {
            roots.iter().any(|root| match root {
                MountRoot::Local(root) => dir.starts_with(root),
                MountRoot::Remote(_) => false,
            })
        },
        &fallback_dir,
    );
    if announce && (any_moved || terminal != TerminalLeave::NotThere) {
        let folder = target.map_or_else(|| home.display().to_string(), |t| t.to_string());
        // Translators: {name} is a drive name, {folder} a folder path.
        let message =
            gettext("{name} is no longer available. Panels that showed it now show {folder}.")
                .fill(&[("name", &name), ("folder", &folder)]);
        window.notify(Notice::new(message).high());
    }
    if terminal == TerminalLeave::Busy {
        // Translators: {name} is a drive name.
        let message = gettext(
            "The terminal is still inside {name} because a program is running in it. \
             Leave the folder to unmount the drive.",
        )
        .fill(&[("name", &name)]);
        window.notify(Notice::new(message).high());
    }
    any_moved || terminal == TerminalLeave::Moved
}

/// What happened to the embedded terminal when a drive is about to go away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TerminalLeave {
    /// There is no terminal, or its shell is elsewhere.
    NotThere,
    /// The shell was sent to another folder.
    Moved,
    /// The shell is on the drive but runs a program: nothing was sent.
    Busy,
}

thread_local! {
    /// The volumes mounted on insertion since lcmd started (all windows).
    static AUTOMOUNTED: std::cell::RefCell<crate::places::mounts::AutomountLog> =
        std::cell::RefCell::new(crate::places::mounts::AutomountLog::default());
}

/// Mounts a volume that has just been plugged in when
/// `general.automount_removable` is on and the desktop would mount it
/// (`should_automount`), once per insertion: a volume the user unmounts
/// afterwards stays unmounted until it is unplugged and plugged in again.
#[cfg(any(test, not(windows)))]
fn automount_inserted(window: &LcmdWindow, volume: &UnmountedVolume, facts: VolumeFacts) {
    let enabled = window.config_snapshot().general.automount_removable;
    if !crate::places::mounts::automount_wanted(enabled, facts) {
        return;
    }
    if !AUTOMOUNTED.with(|log| log.borrow_mut().first_time(&volume.key())) {
        return;
    }
    mount_volume_in(window, None, volume);
}

/// Test hook: a volume appears in the fake volume monitor, as when a stick is
/// plugged in (what the real `volume-added` signal does).
#[cfg(test)]
pub(crate) fn simulate_volume_added(window: &LcmdWindow, name: &str, should_automount: bool) {
    TEST_VOLUMES.with(|fake| {
        fake.borrow_mut()
            .get_or_insert_with(Vec::new)
            .push(name.to_owned());
    });
    let volume = UnmountedVolume {
        name: name.to_owned(),
        icon: None,
        source: VolumeSource::Fake,
    };
    let facts = VolumeFacts {
        can_mount: true,
        should_automount,
        removable: true,
    };
    automount_inserted(window, &volume, facts);
}

/// Test hook: the volume is unplugged.
#[cfg(test)]
pub(crate) fn simulate_volume_removed(name: &str) {
    TEST_VOLUMES.with(|fake| {
        if let Some(names) = fake.borrow_mut().as_mut() {
            names.retain(|other| other != name);
        }
    });
    AUTOMOUNTED.with(|log| log.borrow_mut().forget(name));
}

/// The D-Bus name of `GVfs`'s udisks2 volume monitor, which tells GIO about
/// drives and volumes.
#[cfg(not(windows))]
const VOLUME_MONITOR_NAME: &str = "org.gtk.vfs.UDisks2VolumeMonitor";

/// Makes sure `GVfs`'s volume monitor daemon is running for as long as lcmd is.
/// GIO starts it when the first `GVolumeMonitor` is made, but does not start it
/// again when it exits or is killed (it also quits when udisks restarts): a
/// running lcmd then never hears about plugged-in drives until another program
/// (a file manager) starts the daemon again, which is what the user saw: the
/// stick showed up in Places only after Nautilus had opened it. The bus starts
/// it on demand (`StartServiceByName`); GIO's monitor reconnects to it by
/// itself.
#[cfg(not(windows))]
fn keep_volume_monitor_running() {
    thread_local! {
        static STARTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if STARTED.with(|started| started.replace(true)) {
        return;
    }
    glib::spawn_future_local(async {
        // No session bus (a test container): nothing to keep running.
        let Ok(connection) = gio::bus_get_future(gio::BusType::Session).await else {
            return;
        };
        // The watch is never removed: it lasts as long as the process.
        let _watcher = gio::bus_watch_name_on_connection(
            &connection,
            VOLUME_MONITOR_NAME,
            gio::BusNameWatcherFlags::NONE,
            |_, _, _| {},
            |connection, name| {
                // Also called when the name has no owner at the start.
                connection.call(
                    Some("org.freedesktop.DBus"),
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    "StartServiceByName",
                    Some(&(name, 0u32).to_variant()),
                    None,
                    gio::DBusCallFlags::NONE,
                    -1,
                    None::<&gio::Cancellable>,
                    |_| {},
                );
            },
        );
    });
}

/// Connects to the volume monitor once for the window: panels leave a mount
/// that is about to go away or has gone, and a plugged-in drive is mounted
/// when the setting asks for it.
pub(crate) fn install(window: &LcmdWindow) {
    #[cfg(not(windows))]
    {
        keep_volume_monitor_running();
        let monitor = gio::VolumeMonitor::get();
        let mut handlers = Vec::new();
        {
            let weak = window.downgrade();
            handlers.push(monitor.connect_local("volume-added", false, move |args| {
                let window = weak.upgrade()?;
                let volume = args.get(1)?.get::<gio::Volume>().ok()?;
                if volume.get_mount().is_some() {
                    return None;
                }
                let facts = gio_volume_facts(&volume);
                let volume = UnmountedVolume {
                    name: volume.name().to_string(),
                    icon: Some(volume.symbolic_icon()),
                    source: VolumeSource::Gio(volume),
                };
                automount_inserted(&window, &volume, facts);
                None
            }));
            handlers.push(monitor.connect_local("volume-removed", false, |args| {
                if let Some(Ok(volume)) = args.get(1).map(glib::Value::get::<gio::Volume>) {
                    let key = UnmountedVolume {
                        name: volume.name().to_string(),
                        icon: None,
                        source: VolumeSource::Gio(volume),
                    }
                    .key();
                    AUTOMOUNTED.with(|log| log.borrow_mut().forget(&key));
                }
                None
            }));
        }
        for signal in ["mount-pre-unmount", "mount-removed"] {
            let weak = window.downgrade();
            handlers.push(monitor.connect_local(signal, false, move |args| {
                let window = weak.upgrade()?;
                if let Some(Ok(mount)) = args.get(1).map(glib::Value::get::<gio::Mount>) {
                    leave_roots(&window, &roots_of(&mount), mount.name().as_str(), true);
                }
                None
            }));
        }
        let handlers = std::cell::RefCell::new(Some(handlers));
        window.connect_destroy(move |_| {
            if let Some(handlers) = handlers.borrow_mut().take() {
                for handler in handlers {
                    monitor.disconnect(handler);
                }
            }
        });
    }
    #[cfg(windows)]
    let _ = window;
}

/// Whether a command (`drive.unmount`, `drive.eject`) can act on the active
/// panel's location now (for the command palette).
pub(crate) fn command_available(window: &LcmdWindow, eject: bool) -> bool {
    target_for(&window.location(window.active())).is_some_and(|target| {
        if eject {
            target.can_eject()
        } else {
            target.can_unmount()
        }
    })
}

/// Adds the Unmount and Eject buttons to a Places row for the mount at `path`.
/// The buttons are not focus stops (Up and Down visit one stop per row); the
/// row has Ctrl+U (unmount) and Ctrl+E or the Eject key (eject) instead, and
/// the "Unmount drive" and "Eject drive" commands work from the panel.
pub(crate) fn add_row_buttons(
    window: &LcmdWindow,
    row: &gtk::ListBoxRow,
    path: &Path,
    popover: &gtk::Popover,
) {
    let Some(target) = target_for_path(path) else {
        return;
    };
    if !target.can_unmount() && !target.can_eject() {
        return;
    }
    let Some(content) = row.child().and_downcast::<gtk::Box>() else {
        return;
    };
    let target = std::rc::Rc::new(target);
    let mut shortcuts = Vec::new();
    for (eject, available) in [(false, target.can_unmount()), (true, target.can_eject())] {
        if !available {
            continue;
        }
        let button = action_button(window, &target, eject, popover);
        shortcuts.push((eject, button.clone()));
        content.append(&button);
    }
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        use gtk::gdk::Key;
        let control = modifiers.contains(gtk::gdk::ModifierType::CONTROL_MASK);
        let eject = match key {
            Key::u | Key::U if control => false,
            Key::e | Key::E if control => true,
            Key::Eject => true,
            _ => return glib::Propagation::Proceed,
        };
        match shortcuts.iter().find(|(is_eject, _)| *is_eject == eject) {
            Some((_, button)) if button.is_sensitive() => {
                button.emit_clicked();
                glib::Propagation::Stop
            }
            // Eject on a drive without eject falls back to unmounting nothing.
            _ => glib::Propagation::Proceed,
        }
    });
    row.add_controller(keys);
}

/// The small flat icon button at the end of a drive row; its accessible name
/// is "Eject" or "Unmount" (the tooltip adds the drive and the key).
pub(crate) fn row_icon_button(eject: bool) -> gtk::Button {
    let (icon, label) = if eject {
        ("media-eject-symbolic", gettext("Eject"))
    } else {
        ("window-close-symbolic", gettext("Unmount"))
    };
    let button = gtk::Button::from_icon_name(icon);
    button.add_css_class("flat");
    button.add_css_class("place-button");
    button.update_property(&[gtk::accessible::Property::Label(&label)]);
    button
}

fn action_button(
    window: &LcmdWindow,
    target: &std::rc::Rc<Target>,
    eject: bool,
    popover: &gtk::Popover,
) -> gtk::Button {
    let button = row_icon_button(eject);
    // Translators: tooltip of a button in the Places menu; {name} is a drive name.
    let tooltip = if eject {
        gettext("Eject {name} (Ctrl+E)")
    } else {
        gettext("Unmount {name} (Ctrl+U)")
    };
    button.set_tooltip_text(Some(&tooltip.fill(&[("name", &target.name)])));
    button.set_valign(gtk::Align::Center);
    button.set_focusable(false);
    button.set_focus_on_click(false);
    let (window, target, popover) = (window.downgrade(), target.clone(), popover.downgrade());
    button.connect_clicked(move |button| {
        let Some(window) = window.upgrade() else {
            return;
        };
        button.set_sensitive(false);
        if let Some(popover) = popover.upgrade() {
            popover.popdown();
        }
        run(&window, &target, eject, None);
    });
    button
}
