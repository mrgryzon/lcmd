use std::io;
use std::path::{Path, PathBuf};

use gio::prelude::*;
#[cfg(all(unix, target_os = "linux"))]
use lcmd_core::i18n::Fill;
use lcmd_core::platform::app_list::RegisteredCommand;
use lcmd_core::platform::shell_open::{Elevation, needs_elevation};
use lcmd_core::{
    BasicPlatform, Capabilities, FreeSpace, Location, PlatformServices, UserDirs, VfsError, Volume,
};

pub mod admin;
mod blocking;
pub mod default_open;
pub mod info;
pub mod keyring;
pub mod remote_file;
pub mod trash;
pub mod vfs;
pub use remote_file::file_for_uri;
pub use trash::GioTrash;
pub use vfs::GioVfs;

pub const CRATE_NAME: &str = "lcmd-gio";

#[must_use]
pub fn core_version() -> &'static str {
    lcmd_core::VERSION
}

/// The MIME type GIO guesses for a file from its name and its first bytes, for the
/// plugins that go by it (`lcmd_core::platform::plugins::archives`).
#[must_use]
pub fn guess_mime_type(name: &str, head: &[u8]) -> Option<String> {
    let (content_type, _) = gio::content_type_guess(Some(name), head);
    gio::content_type_get_mime_type(&content_type).map(Into::into)
}

/// The launch context for programs started from an `AppImage`: it removes or
/// restores the variables `AppRun` exported, so that host applications do not
/// load the bundled libraries (see [`lcmd_core::platform::host_env`]). `None`
/// outside an `AppImage`, where the default context is right.
#[must_use]
pub fn host_launch_context() -> Option<gio::AppLaunchContext> {
    let changes = lcmd_core::platform::host_env::current_host_env_changes();
    if changes.is_empty() {
        return None;
    }
    let context = gio::AppLaunchContext::new();
    apply_host_env_changes(&context, &changes);
    Some(context)
}

/// Gives `context` the environment changes of [`host_launch_context`] (nothing
/// outside an `AppImage`). The app uses it on the display's launch context,
/// which carries the XDG activation token that lets a running application raise
/// its window.
pub fn apply_host_env(context: &gio::AppLaunchContext) {
    apply_host_env_changes(
        context,
        &lcmd_core::platform::host_env::current_host_env_changes(),
    );
}

/// Sets or removes each variable of `changes` (see
/// [`lcmd_core::platform::host_env::host_env_changes`]) in the launch environment.
pub fn apply_host_env_changes(
    context: &gio::AppLaunchContext,
    changes: &[(String, Option<std::ffi::OsString>)],
) {
    for (name, value) in changes {
        match value {
            Some(value) => context.setenv(name, value),
            None => context.unsetenv(name),
        }
    }
}

/// The URI schemes GIO can open (with `GVfs`: `sftp`, `smb`, `trash`, …), lowercase.
/// The app registers [`GioVfs`] as the registry's fallback remote backend for them.
#[must_use]
pub fn supported_uri_schemes() -> Vec<String> {
    gio::Vfs::default()
        .supported_uri_schemes()
        .iter()
        .map(|scheme| scheme.to_ascii_lowercase())
        .collect()
}

pub fn register(resource: &gio::Resource) {
    gio::resources_register(resource);
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GioPlatform;

impl PlatformServices for GioPlatform {
    fn volumes(&self) -> Result<Vec<Volume>, VfsError> {
        #[cfg(any(target_os = "linux", windows))]
        let mut volumes = BasicPlatform.volumes()?;
        #[cfg(not(any(target_os = "linux", windows)))]
        let mut volumes = Vec::new();

        for mount in gio::VolumeMonitor::get().mounts() {
            let root = mount.root();
            let location = location_for_file(&root);
            if volumes
                .iter()
                .any(|volume: &Volume| volume.location == location)
            {
                continue;
            }
            let filesystem =
                match root.query_filesystem_info("filesystem::type", None::<&gio::Cancellable>) {
                    Ok(info) => info
                        .attribute_string("filesystem::type")
                        .map(|filesystem| filesystem.to_string()),
                    Err(error) => {
                        eprintln!("Could not query filesystem type for {location}: {error}");
                        None
                    }
                };
            volumes.push(Volume {
                location,
                name: mount.name().to_string(),
                filesystem,
                kind: lcmd_core::VolumeKind::default(),
                available: true,
            });
        }
        Ok(volumes)
    }

    fn user_dirs(&self) -> UserDirs {
        BasicPlatform.user_dirs()
    }

    fn free_space(&self, loc: &Location) -> Result<FreeSpace, VfsError> {
        BasicPlatform.free_space(loc)
    }

    fn open_default(&self, loc: &Location) -> Result<(), VfsError> {
        if matches!(loc, Location::Local(_)) {
            return BasicPlatform.open_default(loc);
        }
        let uri = uri_for_location(loc)?;
        gio::AppInfo::launch_default_for_uri(&uri, host_launch_context().as_ref())
            .map_err(|error| gio_io_error(loc, &error))
    }

    fn trash(&self, locs: &[Location]) -> Result<(), VfsError> {
        if !self.capabilities().flatpak_sandbox {
            return BasicPlatform.trash(locs);
        }

        let paths = locs
            .iter()
            .map(|location| match location {
                Location::Local(path) => Ok(path.as_path()),
                _ => Err(VfsError::Unsupported),
            })
            .collect::<Result<Vec<_>, _>>()?;
        for path in paths {
            trash_with_portal(path)?;
        }
        Ok(())
    }

    fn reveal(&self, loc: &Location) -> Result<(), VfsError> {
        BasicPlatform.reveal(loc)
    }

    fn capabilities(&self) -> Capabilities {
        let mut capabilities = BasicPlatform.capabilities();
        set_gvfs_capabilities(&mut capabilities, cfg!(windows), &supported_uri_schemes());
        capabilities
    }

    fn set_attributes(
        &self,
        loc: &Location,
        unix_mode: Option<u32>,
        windows_flags: Option<u32>,
    ) -> Result<(), VfsError> {
        BasicPlatform.set_attributes(loc, unix_mode, windows_flags)
    }
}

/// An application offered in "Open with": the name to show and GIO's handle.
#[derive(Clone, Debug)]
pub struct NamedApp {
    pub name: String,
    pub app: gio::AppInfo,
    /// What Windows opens the type with. Not told on other systems.
    pub default: bool,
}

impl NamedApp {
    /// The application under GIO's own display name.
    fn plain(app: gio::AppInfo) -> Self {
        Self {
            name: app.display_name().to_string(),
            app,
            default: false,
        }
    }
}

/// The packaged applications that Windows has registered for a type and GIO
/// does not have in `listed`: GIO reads only one of the ways a package can
/// declare its file types, so it knows Photos but not that it opens pictures.
fn left_out(
    listed: &[gio::AppInfo],
    packages: &lcmd_core::platform::packaged_app::Handlers,
) -> Vec<gio::AppInfo> {
    let ids: Vec<String> = listed.iter().filter_map(packaged_id).collect();
    if !packages.any_missing(ids.iter().map(String::as_str)) {
        return Vec::new();
    }
    gio::AppInfo::all()
        .into_iter()
        .filter(|app| {
            packaged_id(app).is_some_and(|id| {
                packages.contains(&id) && !ids.iter().any(|known| known.eq_ignore_ascii_case(&id))
            })
        })
        .collect()
}

/// What Windows opens files with `extension` with. GIO does not know every
/// packaged application the user can have chosen and names another one then.
fn windows_default(extension: &str, apps: &[gio::AppInfo]) -> Option<gio::AppInfo> {
    let chosen = lcmd_core::platform::packaged_app::default_id(extension).and_then(|chosen| {
        apps.iter()
            .find(|app| {
                app.id()
                    .is_some_and(|id| id.as_str().eq_ignore_ascii_case(&chosen))
            })
            .cloned()
    });
    chosen.or_else(|| gio::AppInfo::default_for_type(extension, false))
}

/// Keeps the real, launchable applications of the lists and names them. On
/// Windows GIO also lists package entry points that cannot open files, shell
/// verbs and the same program several times (see
/// [`lcmd_core::platform::app_list`]); elsewhere the lists are used as they
/// are. A program listed in an earlier list is dropped from the later ones.
/// The packaged applications GIO leaves out ([`left_out`]) join the first list.
fn offered(mut lists: Vec<Vec<gio::AppInfo>>, content_type: &str) -> Vec<Vec<NamedApp>> {
    if !cfg!(windows) {
        return lists
            .into_iter()
            .map(|list| list.into_iter().map(NamedApp::plain).collect())
            .collect();
    }
    let extension = content_type.starts_with('.').then_some(content_type);
    let packages = extension
        .map(lcmd_core::platform::packaged_app::Handlers::for_extension)
        .unwrap_or_default();
    if let Some(first) = lists.first_mut() {
        let more = left_out(first, &packages);
        first.extend(more);
    }
    let flat: Vec<gio::AppInfo> = lists.iter().flatten().cloned().collect();
    let default = extension
        .and_then(|extension| windows_default(extension, &flat))
        .and_then(|app| Some((app.id()?.to_string(), app.display_name().to_string())));
    let descriptions: Vec<lcmd_core::platform::app_list::AppDescription> = flat
        .iter()
        .map(|app| lcmd_core::platform::app_list::AppDescription {
            id: app.id().map(|id| id.to_string()).unwrap_or_default(),
            name: app.display_name().to_string(),
            commandline: app
                .commandline()
                .map(|command| command.to_string_lossy().into_owned()),
            // What Windows says counts, not `supported_types`: GIO lists packages
            // that Windows would not let open the type, and misses types.
            extensions: extension
                .filter(|_| packaged_id(app).is_some_and(|id| packages.contains(&id)))
                .map(str::to_owned)
                .into_iter()
                .collect(),
        })
        .collect();
    let usable = lcmd_core::platform::app_list::usable_apps(&descriptions, extension, &|path| {
        Path::new(path).is_file()
    });
    let mut result = Vec::with_capacity(lists.len());
    let mut offset = 0;
    for list in &lists {
        let range = offset..offset + list.len();
        result.push(
            usable
                .iter()
                .filter(|app| range.contains(&app.index))
                .map(|app| NamedApp {
                    // By name too: of two entries of one program only the
                    // first is kept.
                    default: default.as_ref().is_some_and(|(id, name)| {
                        name.eq_ignore_ascii_case(&app.name)
                            || flat[app.index]
                                .id()
                                .is_some_and(|own| own.as_str().eq_ignore_ascii_case(id))
                    }),
                    name: app.name.clone(),
                    app: flat[app.index].clone(),
                })
                .collect(),
        );
        offset += list.len();
    }
    result
}

impl GioPlatform {
    /// The application that opens files of `content_type` when nothing else is
    /// said.
    #[must_use]
    pub fn default_app(content_type: &str) -> Option<gio::AppInfo> {
        if cfg!(windows) && content_type.starts_with('.') {
            windows_default(content_type, &gio::AppInfo::all())
        } else {
            gio::AppInfo::default_for_type(content_type, false)
        }
    }

    /// Returns applications registered to open the supplied content type,
    /// sorted by name.
    #[must_use]
    pub fn apps_for_type(content_type: &str) -> Vec<NamedApp> {
        let mut apps = offered(vec![gio::AppInfo::all_for_type(content_type)], content_type)
            .pop()
            .unwrap_or_default();
        apps.sort_by_cached_key(|app| app.name.to_lowercase());
        apps
    }

    /// The applications for the "Open with other application" chooser: those
    /// registered for the content type, then every other application that
    /// should be listed. Duplicates between the two lists are left to the
    /// caller.
    #[must_use]
    pub fn chooser_apps(content_type: &str) -> (Vec<NamedApp>, Vec<NamedApp>) {
        let mut registered = gio::AppInfo::recommended_for_type(content_type);
        registered.extend(gio::AppInfo::all_for_type(content_type));
        let others: Vec<gio::AppInfo> = gio::AppInfo::all()
            .into_iter()
            .filter(gio::prelude::AppInfoExt::should_show)
            .collect();
        let mut lists = offered(vec![registered, others], content_type).into_iter();
        (
            lists.next().unwrap_or_default(),
            lists.next().unwrap_or_default(),
        )
    }

    /// Opens the locations with one application: in a single launch, or one
    /// after the other for a packaged (Store) application of Windows, which
    /// the shell starts on a background thread
    /// ([`lcmd_core::platform::packaged_app`]).
    ///
    /// On Windows a classic program that GIO cannot start is started by its
    /// registered command line; where it asks for more rights, the shell
    /// starts it and asks the user for them (a "no" is success).
    ///
    /// `callback` gets the result, before this returns when nothing had to
    /// wait. Without a location it is an error.
    pub fn launch_async(
        app: &gio::AppInfo,
        locations: &[Location],
        context: Option<&gio::AppLaunchContext>,
        callback: impl FnOnce(Result<(), LaunchError>) + 'static,
    ) {
        let Some(id) = packaged_id(app) else {
            if let Some(command) = unquoted_program(app)
                && let Some(paths) = local_paths(locations)
            {
                start_program(&command, &paths, callback);
                return;
            }
            match launch(app, locations, context) {
                Err(error) => match (registered_program(app), local_paths(locations)) {
                    // GIO cannot say that the program asks for more rights.
                    (Some(command), Some(paths)) => start_program(&command, &paths, callback),
                    _ => callback(Err(error)),
                },
                Ok(()) => callback(Ok(())),
            }
            return;
        };
        let paths: Result<Vec<_>, _> = locations
            .iter()
            .map(|location| match location {
                Location::Local(path) => Ok(path.clone()),
                _ => Err(LaunchError(VfsError::Unsupported.to_string())),
            })
            .collect();
        let paths = match paths {
            Ok(paths) if !paths.is_empty() => paths,
            Ok(_) => return callback(Err(LaunchError(VfsError::Unsupported.to_string()))),
            Err(error) => return callback(Err(error)),
        };
        let opened = gio::spawn_blocking(move || {
            paths
                .iter()
                .try_for_each(|path| lcmd_core::platform::packaged_app::open(path, &id))
        });
        glib::spawn_future_local(async move {
            let result = opened
                .await
                .unwrap_or_else(|_| Err(io::Error::other("the shell call panicked")));
            callback(result.map_err(|error| LaunchError::from_io(&error)));
        });
    }

    /// The first of `locations` that `app` cannot be given: one that is only
    /// reachable by URI (a remote location without a FUSE path) for an
    /// application that takes files (`%f`). `GLib` would start it with no file
    /// at all and report success.
    #[must_use]
    pub fn out_of_reach<'a>(app: &gio::AppInfo, locations: &'a [Location]) -> Option<&'a Location> {
        if app.supports_uris() {
            return None;
        }
        locations.iter().find(
            |loc| matches!(loc, Location::Remote { uri } if file_for_uri(uri).path().is_none()),
        )
    }
}

/// Why an application could not be started, in the words of the system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchError(String);

impl LaunchError {
    /// The system's words without Rust's "(os error N)".
    fn from_io(error: &io::Error) -> Self {
        let mut text = error.to_string();
        if let Some(index) = text.rfind(" (os error ") {
            text.truncate(index);
        }
        Self(text)
    }
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LaunchError {}

/// The app user model ID of a packaged (Store) application of Windows.
fn packaged_id(app: &gio::AppInfo) -> Option<String> {
    let id = app.id().filter(|_| cfg!(windows))?;
    (app.commandline().is_none() && lcmd_core::platform::app_list::is_packaged_id(&id))
        .then(|| id.to_string())
}

/// The registered command line of a classic Windows program.
fn registered_program(app: &gio::AppInfo) -> Option<RegisteredCommand> {
    let line = app.commandline().filter(|_| cfg!(windows))?;
    RegisteredCommand::parse(&line.to_string_lossy())
}

/// The command of a classic Windows program that `GIO` cannot start: its path has
/// spaces and is registered without quotes. Explorer opens files with it.
fn unquoted_program(app: &gio::AppInfo) -> Option<RegisteredCommand> {
    registered_program(app).filter(|command| command.unquoted_program)
}

/// The paths of `locations` in the spelling Windows programs take; `None` when
/// there is none or one is not a local file.
fn local_paths(locations: &[Location]) -> Option<Vec<PathBuf>> {
    let paths: Vec<_> = locations
        .iter()
        .map(|location| match location {
            Location::Local(path) => Some(lcmd_core::platform::shell_open::shell_arguments(path).0),
            _ => None,
        })
        .collect::<Option<_>>()?;
    (!paths.is_empty()).then_some(paths)
}

/// Starts `command` once for each file, as `GIO` does it for `%1`. Where the
/// program asks for more rights, the shell starts it, on a background thread.
fn start_program(
    command: &RegisteredCommand,
    paths: &[PathBuf],
    callback: impl FnOnce(Result<(), LaunchError>) + 'static,
) {
    let mut elevations = Vec::new();
    for path in paths {
        let mut process = std::process::Command::new(&command.program);
        process.args(command.arguments_for(path.as_os_str()));
        match process.spawn() {
            Ok(_) => {}
            Err(error) => match Elevation::of(&process).filter(|_| needs_elevation(&error)) {
                Some(elevation) => elevations.push(elevation),
                None => return callback(Err(LaunchError::from_io(&error))),
            },
        }
    }
    if elevations.is_empty() {
        return callback(Ok(()));
    }
    let asked = gio::spawn_blocking(move || elevations.iter().try_for_each(Elevation::run));
    glib::spawn_future_local(async move {
        let result = asked
            .await
            .unwrap_or_else(|_| Err(io::Error::other("the shell call panicked")));
        callback(result.map_err(|error| LaunchError::from_io(&error)));
    });
}

fn launch(
    app: &gio::AppInfo,
    locations: &[Location],
    context: Option<&gio::AppLaunchContext>,
) -> Result<(), LaunchError> {
    if locations.is_empty() {
        return Err(LaunchError(VfsError::Unsupported.to_string()));
    }
    let context = context.cloned().or_else(host_launch_context);
    // GIO on Windows adds the file to a command without a placeholder (those of
    // Edge and of the packaged Notepad) only when it gets files, not URIs.
    let files: Option<Vec<gio::File>> = locations
        .iter()
        .map(|location| match location {
            Location::Local(path) if cfg!(windows) => Some(gio::File::for_path(path)),
            _ => None,
        })
        .collect();
    if let Some(files) = files {
        return app
            .launch(&files, context.as_ref())
            .map_err(|error| LaunchError(error.message().to_owned()));
    }
    let uris = locations
        .iter()
        .map(uri_for_location)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| LaunchError(error.to_string()))?;
    let refs: Vec<&str> = uris.iter().map(String::as_str).collect();
    app.launch_uris(&refs, context.as_ref())
        .map_err(|error| LaunchError(error.message().to_owned()))
}

fn location_for_file(file: &gio::File) -> Location {
    file.path().map_or_else(
        || Location::Remote {
            uri: file.uri().to_string(),
        },
        Location::Local,
    )
}

fn uri_for_location(loc: &Location) -> Result<String, VfsError> {
    match loc {
        Location::Local(path) => Ok(gio::File::for_path(path).uri().to_string()),
        Location::Remote { uri } => Ok(uri.clone()),
        Location::Archive { .. } | Location::Virtual { .. } => Err(VfsError::Unsupported),
    }
}

fn gio_io_error(loc: &Location, error: &glib::Error) -> VfsError {
    match error.kind::<gio::IOErrorEnum>() {
        Some(gio::IOErrorEnum::NotFound) => VfsError::NotFound(loc.to_string()),
        Some(gio::IOErrorEnum::PermissionDenied) => VfsError::PermissionDenied(loc.to_string()),
        Some(gio::IOErrorEnum::Cancelled) => VfsError::Cancelled,
        _ => VfsError::Io {
            location: loc.to_string(),
            source: gio_source(error),
        },
    }
}

/// The I/O error of a `GIO` error, keeping its message and, where the system
/// has a kind for it, what went wrong: jobs tell a lost connection from an
/// item's own trouble by it, and the question about a failed item says it in
/// a sentence ([`lcmd_core::plain_error`]).
pub(crate) fn gio_source(error: &glib::Error) -> io::Error {
    use io::ErrorKind;

    let kind = match error.kind::<gio::IOErrorEnum>() {
        Some(gio::IOErrorEnum::NoSpace) => ErrorKind::StorageFull,
        Some(gio::IOErrorEnum::TimedOut) => ErrorKind::TimedOut,
        // The mount the job works on is gone: nothing was even asked.
        Some(gio::IOErrorEnum::NotConnected | gio::IOErrorEnum::NotMounted) => {
            return io::Error::new(
                ErrorKind::NotConnected,
                lcmd_core::error::Unmounted(error.message().to_string()),
            );
        }
        // Also GIO's "connection closed".
        Some(gio::IOErrorEnum::BrokenPipe) => ErrorKind::ConnectionAborted,
        Some(gio::IOErrorEnum::ConnectionRefused) => ErrorKind::ConnectionRefused,
        Some(gio::IOErrorEnum::HostNotFound | gio::IOErrorEnum::HostUnreachable) => {
            ErrorKind::HostUnreachable
        }
        Some(gio::IOErrorEnum::NetworkUnreachable) => ErrorKind::NetworkUnreachable,
        Some(gio::IOErrorEnum::ReadOnly) => ErrorKind::ReadOnlyFilesystem,
        // `GVfs` gives some failures no code of their own, only a text.
        _ if says_connection_lost(error.message()) => ErrorKind::ConnectionAborted,
        _ if ends_as(error.message(), &gvfs_text("Unknown reason")) => {
            return io::Error::other(lcmd_core::error::Unexplained(error.message().to_string()));
        }
        _ => ErrorKind::Other,
    };
    io::Error::new(kind, error.message().to_string())
}

/// `text` of `GVfs` in the language its messages are in.
fn gvfs_text(text: &str) -> String {
    glib::dgettext(Some("gvfs"), text).to_string()
}

/// Whether `message` is `text`, or ends with it after what was being done.
fn ends_as(message: &str, text: &str) -> bool {
    message
        .strip_suffix(text)
        .is_some_and(|before| before.is_empty() || before.ends_with(": "))
}

/// The texts a `GVfs` backend gives for a server that dropped the connection:
/// its own, and the system's for a connection that was aborted or reset.
fn says_connection_lost(message: &str) -> bool {
    let own = [
        "The connection is closed (the underlying SSH process exited)",
        "Channel blocked",
    ];
    if own.iter().any(|text| ends_as(message, &gvfs_text(text))) {
        return true;
    }
    // ECONNABORTED, ECONNRESET and EPIPE as Linux numbers them.
    cfg!(target_os = "linux")
        && [103, 104, 32].into_iter().any(|number| {
            let system = io::Error::from_raw_os_error(number).to_string();
            let text = system
                .rsplit_once(" (os error ")
                .map_or(system.as_str(), |(text, _)| text);
            ends_as(message, text)
        })
}

/// The error of a stream of `GIO`, seen through the standard traits, as
/// [`gio_source`] has it.
pub(crate) fn stream_source(error: io::Error) -> io::Error {
    match error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<glib::Error>())
    {
        Some(inner) => gio_source(inner),
        None => error,
    }
}

const NETWORK_SCHEMES: &[&str] = &["afp", "dav", "davs", "ftp", "sftp", "smb"];

/// Sets what `capabilities` says about `GVfs` from the URI schemes GIO can
/// open (see [`supported_uri_schemes`]).
pub fn set_gvfs_capabilities(
    capabilities: &mut Capabilities,
    is_windows: bool,
    supported_schemes: &[String],
) {
    let schemes = || supported_schemes.iter().map(String::as_str);
    let serves = |wanted: &[&str]| {
        !is_windows
            && schemes().any(|scheme| {
                wanted
                    .iter()
                    .any(|wanted| scheme.eq_ignore_ascii_case(wanted))
            })
    };
    capabilities.network_gvfs = supports_network_gvfs(is_windows, schemes());
    capabilities.gvfs_sftp = serves(&["sftp"]);
    capabilities.gvfs_ftp = serves(&["ftp", "ftps", "ftpis"]);
}

fn supports_network_gvfs<'a>(
    is_windows: bool,
    supported_schemes: impl IntoIterator<Item = &'a str>,
) -> bool {
    !is_windows
        && supported_schemes.into_iter().any(|scheme| {
            NETWORK_SCHEMES
                .iter()
                .any(|network_scheme| scheme.eq_ignore_ascii_case(network_scheme))
        })
}

#[cfg(all(unix, target_os = "linux"))]
fn trash_with_portal(path: &Path) -> Result<(), VfsError> {
    let location = path.display().to_string();
    let file = open_for_portal(path).map_err(|error| VfsError::from_io(&location, error))?;
    let connection = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>)
        .map_err(|error| portal_io_error(&location, error))?;
    let descriptors = gio::UnixFDList::new();
    let descriptor_index = descriptors
        .append(&file)
        .map_err(|error| portal_io_error(&location, error))?;
    let reply_type = glib::VariantTy::new("(u)")
        .map_err(|error| portal_io_error(&location, io::Error::other(error)))?;
    let (reply, _) = connection
        .call_with_unix_fd_list_sync(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Trash",
            "TrashFile",
            Some(&(glib::variant::Handle(descriptor_index),).to_variant()),
            Some(reply_type),
            gio::DBusCallFlags::NONE,
            30_000,
            Some(&descriptors),
            None::<&gio::Cancellable>,
        )
        .map_err(|error| portal_io_error(&location, error))?;

    match reply.get::<(u32,)>().map(|(result,)| result) {
        Some(1) => Ok(()),
        Some(0) => Err(portal_io_error(
            &location,
            io::Error::other(lcmd_core::i18n::gettext(
                "the desktop portal could not move this item to Trash",
            )),
        )),
        Some(result) => Err(portal_io_error(
            &location,
            io::Error::other(
                // Translators: {result} is a number the desktop portal returned.
                lcmd_core::i18n::gettext(
                    "the desktop portal returned an unsupported Trash result: {result}",
                )
                .fill(&[("result", &result)]),
            ),
        )),
        None => Err(portal_io_error(
            &location,
            io::Error::other(lcmd_core::i18n::gettext(
                "the desktop portal returned an invalid Trash response",
            )),
        )),
    }
}

#[cfg(all(unix, target_os = "linux"))]
fn open_for_portal(path: &Path) -> io::Result<rustix::fd::OwnedFd> {
    use std::path::Component;

    use rustix::fs::{AtFlags, FileType, Mode, OFlags, fstat, open, openat, statat};

    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let file_name = absolute
        .file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let canonical_parent = absolute
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?
        .canonicalize()?;
    let canonical_path = canonical_parent.join(file_name);
    let mut names = Vec::new();
    for component in canonical_path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => names.push(name.to_os_string()),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    lcmd_core::i18n::gettext("path is not canonical"),
                ));
            }
        }
    }
    let (leaf, parents) = names
        .split_last()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let directory_flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut directory = open("/", directory_flags, Mode::empty())?;
    for parent in parents {
        directory = openat(&directory, parent, directory_flags, Mode::empty())?;
    }

    let before = statat(&directory, leaf, AtFlags::SYMLINK_NOFOLLOW)?;
    let flags = match FileType::from_raw_mode(before.st_mode) {
        FileType::RegularFile => OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        FileType::Directory => {
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
        }
        FileType::Symlink => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                lcmd_core::i18n::gettext("the desktop portal cannot trash symbolic links"),
            ));
        }
        file_type => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                // Translators: {kind} is a file type name in English (a device, a socket, ...).
                lcmd_core::i18n::gettext("the desktop portal cannot trash {kind} files")
                    .fill(&[("kind", &format!("{file_type:?}"))]),
            ));
        }
    };
    let file = openat(&directory, leaf, flags, Mode::empty())?;
    let after = fstat(&file)?;
    if (after.st_dev, after.st_ino) != (before.st_dev, before.st_ino) {
        return Err(io::Error::other(lcmd_core::i18n::gettext(
            "the file changed while opening it for Trash",
        )));
    }
    if FileType::from_raw_mode(after.st_mode) == FileType::Directory {
        Ok(openat(
            &file,
            ".",
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?)
    } else {
        Ok(file)
    }
}

#[cfg(not(all(unix, target_os = "linux")))]
fn trash_with_portal(path: &Path) -> Result<(), VfsError> {
    let _ = path;
    Err(VfsError::Unsupported)
}

#[cfg(all(unix, target_os = "linux"))]
fn portal_io_error(location: &str, error: impl std::fmt::Display) -> VfsError {
    VfsError::Io {
        location: location.to_owned(),
        source: io::Error::other(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_servers_failure_keeps_what_went_wrong_and_its_message() {
        for (code, sentence) in [
            (gio::IOErrorEnum::TimedOut, "There was no answer in time."),
            (gio::IOErrorEnum::BrokenPipe, "The connection was lost."),
            (gio::IOErrorEnum::NotMounted, "The connection was lost."),
            (gio::IOErrorEnum::NoSpace, "There is not enough free space."),
            (
                gio::IOErrorEnum::HostNotFound,
                "The server cannot be reached.",
            ),
        ] {
            let error = glib::Error::new(code, "the technical text");
            let mapped = gio_io_error(&Location::local("/x"), &error);
            assert_eq!(
                lcmd_core::plain_error::sentence(&mapped).as_deref(),
                Some(sentence),
                "{code:?}"
            );
            assert!(mapped.to_string().contains("the technical text"));
        }
        // A mount that is gone was asked nothing, so nothing is left there.
        let gone = glib::Error::new(gio::IOErrorEnum::NotMounted, "gone");
        assert!(gio_io_error(&Location::local("/x"), &gone).is_not_connected());
        let closed = glib::Error::new(gio::IOErrorEnum::BrokenPipe, "closed");
        let closed = gio_io_error(&Location::local("/x"), &closed);
        assert!(closed.is_connection_error() && !closed.is_not_connected());
        // General failures of `GVfs`, known by their texts.
        let own = [
            "The connection is closed (the underlying SSH process exited)",
            "Channel blocked",
        ];
        // The texts of the system, from a `GVfs` that runs on Linux only.
        let system: &[&str] = if cfg!(target_os = "linux") {
            &[
                "Software caused connection abort",
                "Error writing file: Connection reset by peer",
            ]
        } else {
            &[]
        };
        for text in own.iter().chain(system) {
            let error = glib::Error::new(gio::IOErrorEnum::Failed, text);
            let mapped = gio_io_error(&Location::local("/x"), &error);
            assert_eq!(
                lcmd_core::plain_error::sentence(&mapped).as_deref(),
                Some("The connection was lost."),
                "{text}"
            );
            assert!(mapped.to_string().contains(*text));
        }
        let unknown = glib::Error::new(gio::IOErrorEnum::Failed, "Unknown reason");
        let mapped = gio_io_error(&Location::local("/x"), &unknown);
        assert!(
            lcmd_core::plain_error::sentence(&mapped)
                .is_some_and(|sentence| sentence.contains("did not say why"))
        );
        assert!(mapped.to_string().contains("Unknown reason"));
        // As the write of a stream hands it on.
        let written = io::Error::other(glib::Error::new(
            gio::IOErrorEnum::Failed,
            "Channel blocked",
        ));
        assert_eq!(
            stream_source(written).kind(),
            io::ErrorKind::ConnectionAborted
        );
        let odd = glib::Error::new(gio::IOErrorEnum::Failed, "odd");
        let mapped = gio_io_error(&Location::local("/x"), &odd);
        assert_eq!(lcmd_core::plain_error::sentence(&mapped), None);
    }

    #[test]
    fn a_files_only_application_cannot_be_given_a_remote_file_without_a_path() {
        let app = |line: &str| {
            gio::AppInfo::create_from_commandline(line, Some("Test"), gio::AppInfoCreateFlags::NONE)
                .unwrap()
        };
        let locations = [
            Location::Local("/tmp/a.md".into()),
            Location::Remote {
                uri: "sftp://unmounted.invalid/b.md".to_owned(),
            },
        ];
        let files = app("true %f");
        assert_eq!(
            GioPlatform::out_of_reach(&files, &locations),
            Some(&locations[1])
        );
        assert_eq!(GioPlatform::out_of_reach(&files, &locations[..1]), None);
        // GLib on Windows never reports that a command line takes URIs.
        if cfg!(unix) {
            assert_eq!(GioPlatform::out_of_reach(&app("true %u"), &locations), None);
        }
    }

    #[test]
    fn a_launch_error_has_no_error_number() {
        let error = LaunchError::from_io(&io::Error::from_raw_os_error(2)).to_string();
        assert!(!error.is_empty() && !error.contains("os error"), "{error}");
        let own = LaunchError::from_io(&io::Error::other("not this type"));
        assert_eq!(own.to_string(), "not this type");
    }

    /// GIO lists some packages without the types they open (Photos).
    #[cfg(windows)]
    #[test]
    fn every_packaged_application_of_a_type_is_offered_once() {
        for extension in [".png", ".txt", ".mp3", ".lcmdzzz"] {
            let packages = lcmd_core::platform::packaged_app::Handlers::for_extension(extension);
            let offered = GioPlatform::apps_for_type(extension);
            for app in gio::AppInfo::all() {
                if !packaged_id(&app).is_some_and(|id| packages.contains(&id)) {
                    continue;
                }
                let name = app.display_name();
                let same = offered.iter().filter(|other| other.name == name).count();
                assert_eq!(same, 1, "{extension}: {name}");
            }
            let defaults = offered.iter().filter(|app| app.default).count();
            assert!(defaults <= 1, "{extension}: {defaults}");
            assert!(offered.iter().all(|app| !app.name.starts_with("@{")));
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_program_registered_without_quotes_is_started_directly() {
        let app = |line: &str| {
            gio::AppInfo::create_from_commandline(line, Some("Test"), gio::AppInfoCreateFlags::NONE)
        };
        if let Ok(quoted) = app(r#""C:\My Tools\a.exe" "%1""#) {
            assert!(unquoted_program(&quoted).is_none());
        }
        // A copy of a program that ends by itself, in a folder with a space.
        let folder = std::env::temp_dir().join(format!("lcmd unquoted {}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join("tool.exe");
        let system = std::env::var_os("SystemRoot").unwrap();
        std::fs::copy(Path::new(&system).join(r"System32\where.exe"), &program).unwrap();
        let command = RegisteredCommand::parse(&format!("{} /q %1", program.display())).unwrap();
        assert!(command.unquoted_program);
        let file = local_paths(&[Location::Local(folder.join("a b.txt"))]).unwrap();
        // Without a question for rights the answer is there at once.
        let start = || {
            let told = std::rc::Rc::new(std::cell::RefCell::new(None));
            let tell = std::rc::Rc::clone(&told);
            start_program(&command, &file, move |result| {
                *tell.borrow_mut() = Some(result);
            });
            told.take()
        };
        assert_eq!(start(), Some(Ok(())));
        assert_eq!(local_paths(&[]), None);
        std::fs::rename(&program, folder.join("gone.exe")).unwrap();
        assert!(matches!(start(), Some(Err(_))));
        // The program may still run for a moment.
        for _ in 0..50 {
            if std::fs::remove_dir_all(&folder).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// Elsewhere the launch is synchronous, and a failure is told in the
    /// system's own words, without "I/O error at" the file, which is fine.
    #[cfg(unix)]
    #[test]
    fn a_failed_launch_reports_the_reason_only() {
        let app = gio::AppInfo::create_from_commandline(
            "/nonexistent/lcmd-test-program %f",
            Some("Gone"),
            gio::AppInfoCreateFlags::NONE,
        );
        // GLib already refuses to describe some missing programs.
        let Ok(app) = app else { return };
        for locations in [vec![Location::Local("/tmp/a.png".into())], Vec::new()] {
            let result = std::rc::Rc::new(std::cell::RefCell::new(None));
            let reported = result.clone();
            GioPlatform::launch_async(&app, &locations, None, move |outcome| {
                reported.replace(Some(outcome));
            });
            let outcome = result.borrow_mut().take();
            let error = outcome.expect("reported at once").unwrap_err().to_string();
            assert!(
                !error.is_empty() && !error.contains("a.png") && !error.contains("I/O error"),
                "{error}"
            );
        }
    }

    #[test]
    fn platform_preserves_basic_capabilities_and_reports_network_support() {
        let gio = GioPlatform.capabilities();
        let basic = BasicPlatform.capabilities();
        assert_eq!(gio.trash, basic.trash);
        assert_eq!(gio.unix_perms, basic.unix_perms);
        assert_eq!(gio.windows_attrs, basic.windows_attrs);
        assert_eq!(gio.archive_support, basic.archive_support);
        assert_eq!(gio.seven_zip, basic.seven_zip);
        assert_eq!(gio.unrar, basic.unrar);
        assert_eq!(gio.terminal_embedded, basic.terminal_embedded);
        assert_eq!(gio.flatpak_sandbox, basic.flatpak_sandbox);
        assert_eq!(gio.appimage, basic.appimage);
        assert!(!cfg!(windows) || !gio.network_gvfs);
    }

    #[test]
    fn network_capability_requires_a_gvfs_network_scheme_and_is_disabled_on_windows() {
        assert!(!supports_network_gvfs(false, ["file", "http"]));
        assert!(supports_network_gvfs(false, ["file", "smb"]));
        assert!(supports_network_gvfs(false, ["SFTP"]));
        assert!(!supports_network_gvfs(true, ["smb", "sftp"]));

        let detected = |is_windows, schemes: &[&str]| {
            let schemes: Vec<String> = schemes.iter().map(ToString::to_string).collect();
            let mut capabilities = Capabilities::default();
            set_gvfs_capabilities(&mut capabilities, is_windows, &schemes);
            (
                capabilities.network_gvfs,
                capabilities.gvfs_sftp,
                capabilities.gvfs_ftp,
            )
        };
        assert_eq!(detected(false, &["file"]), (false, false, false));
        assert_eq!(detected(false, &["file", "smb"]), (true, false, false));
        assert_eq!(detected(false, &["SFTP", "ftps"]), (true, true, true));
        assert_eq!(detected(true, &["sftp", "ftp"]), (false, false, false));
    }

    #[test]
    fn app_info_locations_accept_local_and_remote_but_reject_virtual_locations() {
        assert!(
            uri_for_location(&Location::local("/tmp/file"))
                .unwrap()
                .starts_with("file://")
        );
        assert_eq!(
            uri_for_location(&Location::Remote {
                uri: "smb://server/share/file".to_owned()
            })
            .unwrap(),
            "smb://server/share/file"
        );
        assert!(matches!(
            uri_for_location(&Location::Virtual {
                id: "trash".to_owned()
            }),
            Err(VfsError::Unsupported)
        ));
    }

    #[test]
    fn portal_trash_uses_a_unix_fd_handle_parameter() {
        let parameters = (glib::variant::Handle(0),).to_variant();
        assert_eq!(parameters.type_().as_str(), "(h)");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn portal_handles_files_and_directories_but_rejects_symlinks() {
        use std::fs;
        use std::os::unix::fs::symlink;

        let root = std::env::temp_dir().join(format!("lcmd-gio-portal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("directory")).expect("create portal test directory");
        fs::write(root.join("file"), b"file").expect("create portal test file");
        symlink(root.join("file"), root.join("link")).expect("create portal test symlink");

        assert!(open_for_portal(&root.join("file")).is_ok());
        assert!(open_for_portal(&root.join("directory")).is_ok());
        assert_eq!(
            open_for_portal(&root.join("link"))
                .expect_err("portal must not follow symlinks")
                .kind(),
            io::ErrorKind::Unsupported
        );

        fs::remove_dir_all(root).expect("remove portal test files");
    }
}
