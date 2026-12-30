//! MIME-based local file activation, deliberately separate from URI-scheme opening.

use std::path::Path;
use std::process::{Child, Command};

use gio::prelude::*;
use lcmd_core::i18n::{Fill, gettext};
use lcmd_core::platform::shell_open::{Elevation, needs_elevation};

/// Why a file could not be opened with its default application.
#[derive(Debug)]
pub enum OpenError {
    /// No application is registered for the file's content type. The caller
    /// can offer its own chooser instead of reporting an error.
    NoDefaultApplication {
        /// The MIME type nothing is registered for.
        content_type: String,
    },
    /// Anything else: metadata, launching.
    Failed(glib::Error),
}

impl From<glib::Error> for OpenError {
    fn from(error: glib::Error) -> Self {
        Self::Failed(error)
    }
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoDefaultApplication { content_type } => {
                // Translators: {content_type} is a MIME type such as "text/plain".
                f.write_str(
                    &gettext("No default application for {content_type}")
                        .fill(&[("content_type", content_type)]),
                )
            }
            Self::Failed(error) => f.write_str(error.message()),
        }
    }
}

/// Opens the selected local file with its content type's default application.
///
/// Metadata is queried asynchronously, following symlinks. A `file:` scheme
/// handler can be a file manager, so it must not override the MIME association.
/// A missing association is [`OpenError::NoDefaultApplication`], found before
/// anything is launched; metadata and launch failures are
/// [`OpenError::Failed`]. Both reach `callback`.
pub fn launch_default_file_async(
    path: &Path,
    context: Option<&gio::AppLaunchContext>,
    callback: impl FnOnce(Result<(), OpenError>) + 'static,
) {
    let context = context.cloned().or_else(crate::host_launch_context);
    launch_default_file_with(
        &gio::File::for_path(path),
        |content_type| gio::AppInfo::default_for_type(content_type, false),
        move |app, file| app.launch(std::slice::from_ref(file), context.as_ref()),
        callback,
    );
}

/// Opens a remote file (a `GVfs` URI) with its content type's default
/// application, like [`launch_default_file_async`], but through GIO's URI
/// launcher (which also knows scheme handlers). The content type is looked up
/// first, so a missing association is [`OpenError::NoDefaultApplication`]
/// and not GIO's own error text. When the lookup itself fails, the URI
/// launcher is tried anyway and reports what is wrong.
pub fn launch_default_uri_async(
    uri: &str,
    context: Option<&gio::AppLaunchContext>,
    callback: impl FnOnce(Result<(), OpenError>) + 'static,
) {
    let context = context.cloned().or_else(crate::host_launch_context);
    let target = uri.to_owned();
    crate::file_for_uri(uri).query_info_async(
        "standard::content-type,standard::fast-content-type",
        gio::FileQueryInfoFlags::NONE,
        glib::Priority::DEFAULT,
        None::<&gio::Cancellable>,
        move |result| {
            if let Some(content_type) = result.ok().and_then(|info| known_type(&info))
                && gio::AppInfo::default_for_type(&content_type, false).is_none()
            {
                callback(Err(OpenError::NoDefaultApplication {
                    content_type: content_type.to_string(),
                }));
                return;
            }
            gio::AppInfo::launch_default_for_uri_async(
                &target,
                context.as_ref(),
                None::<&gio::Cancellable>,
                move |result| callback(result.map_err(OpenError::from)),
            );
        },
    );
}

/// The content type of `info`, or the one guessed from the name: `GVfs` leaves
/// `standard::content-type` out for a file of a server whose name says nothing.
fn known_type(info: &gio::FileInfo) -> Option<glib::GString> {
    [
        gio::FILE_ATTRIBUTE_STANDARD_CONTENT_TYPE,
        gio::FILE_ATTRIBUTE_STANDARD_FAST_CONTENT_TYPE,
    ]
    .into_iter()
    .filter(|name| info.has_attribute(name))
    .find_map(|name| info.attribute_string(name))
}

/// Opens a web or mail address in its default program.
///
/// On Windows the shell does it, on a background thread: GIO cannot start every
/// Store app ("Operation not supported"). It takes only `http`, `https` and
/// `mailto` addresses (`lcmd_core::platform::web_address`). Elsewhere GIO does.
///
/// Unlike [`launch_default_uri_async`] nothing is asked about the address first
/// (for `https` that would be a network request through `GVfs`). In a Flatpak
/// sandbox GIO hands the address to the `OpenURI` portal.
pub fn launch_web_address_async(
    address: &str,
    context: Option<&gio::AppLaunchContext>,
    callback: impl FnOnce(Result<(), glib::Error>) + 'static,
) {
    if cfg!(windows) {
        let address = address.to_owned();
        launch_off_thread(
            move || lcmd_core::platform::shell_open::open_web_address(&address),
            callback,
        );
        return;
    }
    let context = context.cloned().or_else(crate::host_launch_context);
    gio::AppInfo::launch_default_for_uri_async(
        address,
        context.as_ref(),
        None::<&gio::Cancellable>,
        callback,
    );
}

/// Opens the local file `path` as Explorer does (Windows), on a background
/// thread: the shell may wait for a share of a computer that is off.
pub fn launch_shell_file_async(
    path: &Path,
    callback: impl FnOnce(Result<(), glib::Error>) + 'static,
) {
    let path = path.to_owned();
    launch_off_thread(
        move || lcmd_core::platform::shell_open::open(&path),
        callback,
    );
}

/// Starts `command`. Where Windows needs more rights for its program than lcmd
/// has, the shell starts it instead and asks the user for them, on a background
/// thread; a "no" is no error, and `failed` is told what else went wrong then.
/// `Ok(None)`: the shell has it, and there is no child to wait for.
///
/// Not for a command with raw arguments (see [`Elevation::of`]).
///
/// # Errors
/// What [`Command::spawn`] reports.
pub fn spawn_or_ask(
    command: &mut Command,
    failed: impl FnOnce(glib::Error) + 'static,
) -> std::io::Result<Option<Child>> {
    match command.spawn() {
        Ok(child) => Ok(Some(child)),
        Err(error) if needs_elevation(&error) => {
            let Some(elevation) = Elevation::of(command) else {
                return Err(error);
            };
            launch_off_thread(
                move || elevation.run(),
                |result| {
                    if let Err(error) = result {
                        failed(error);
                    }
                },
            );
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Runs `launch`, a call into the Windows shell that may take long, on a
/// background thread and then `callback` on this one.
pub fn launch_off_thread(
    launch: impl FnOnce() -> std::io::Result<()> + Send + 'static,
    callback: impl FnOnce(Result<(), glib::Error>) + 'static,
) {
    let opened = gio::spawn_blocking(launch);
    glib::spawn_future_local(async move {
        let result = opened
            .await
            .unwrap_or_else(|_| Err(std::io::Error::other("the shell call panicked")));
        callback(
            result.map_err(|error| glib::Error::new(gio::IOErrorEnum::Failed, &error.to_string())),
        );
    });
}

/// Why [`launch_text_editor`] could not open the file.
#[derive(Debug)]
pub enum TextEditorError {
    /// No application is registered for `text/plain`.
    NoDefault,
    /// The application (or the fallback program) could not be started.
    Launch(String),
}

/// The content type whose default application is "the text editor".
pub const TEXT_TYPE: &str = "text/plain";

/// Opens a local file with the desktop's default application for `text/plain`,
/// whatever the file's own type is (so a `.html` or `.json` file opens in the
/// text editor, not in the browser).
///
/// Windows falls back to Notepad when no application is registered. That path is
/// not verified on a real Windows system.
///
/// # Errors
/// [`TextEditorError::NoDefault`] when nothing is registered (and, on Windows,
/// the fallback is not available), [`TextEditorError::Launch`] when starting fails.
pub fn launch_text_editor(
    path: &Path,
    context: Option<&gio::AppLaunchContext>,
) -> Result<(), TextEditorError> {
    if let Some(reason) = lcmd_core::platform::shell_open::refusal(path) {
        return Err(TextEditorError::Launch(reason));
    }
    let context = context.cloned().or_else(crate::host_launch_context);
    launch_text_editor_with(
        &gio::File::for_path(path),
        || gio::AppInfo::default_for_type(TEXT_TYPE, false),
        |app, file| app.launch(std::slice::from_ref(file), context.as_ref()),
        notepad,
    )
}

fn launch_text_editor_with<A>(
    file: &gio::File,
    resolve: impl FnOnce() -> Option<A>,
    launch: impl FnOnce(&A, &gio::File) -> Result<(), glib::Error>,
    fallback: impl FnOnce(&gio::File) -> Result<(), TextEditorError>,
) -> Result<(), TextEditorError> {
    let Some(app) = resolve() else {
        return fallback(file);
    };
    launch(&app, file).map_err(|error| TextEditorError::Launch(error.message().to_owned()))
}

#[cfg(windows)]
fn notepad(file: &gio::File) -> Result<(), TextEditorError> {
    let path = file.path().ok_or(TextEditorError::NoDefault)?;
    std::process::Command::new("notepad")
        .arg(path)
        .spawn()
        .map(drop)
        .map_err(|error| TextEditorError::Launch(error.to_string()))
}

#[cfg(not(windows))]
fn notepad(_file: &gio::File) -> Result<(), TextEditorError> {
    Err(TextEditorError::NoDefault)
}

fn launch_default_file_with<A: 'static>(
    file: &gio::File,
    resolve: impl FnOnce(&str) -> Option<A> + 'static,
    launch: impl FnOnce(&A, &gio::File) -> Result<(), glib::Error> + 'static,
    callback: impl FnOnce(Result<(), OpenError>) + 'static,
) {
    let selected = file.clone();
    file.query_info_async(
        "standard::content-type",
        gio::FileQueryInfoFlags::NONE,
        glib::Priority::DEFAULT,
        None::<&gio::Cancellable>,
        move |result| {
            let result = result.map_err(OpenError::from).and_then(|info| {
                let content_type = info.content_type().ok_or_else(|| {
                    OpenError::Failed(glib::Error::new(
                        gio::IOErrorEnum::Failed,
                        &gettext("File has no content type"),
                    ))
                })?;
                let app =
                    resolve(&content_type).ok_or_else(|| OpenError::NoDefaultApplication {
                        content_type: content_type.to_string(),
                    })?;
                launch(&app, &selected).map_err(OpenError::from)
            });
            callback(result);
        },
    );
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn a_file_without_a_content_type_has_its_fast_one() {
        let info = gio::FileInfo::new();
        assert_eq!(known_type(&info), None);
        info.set_attribute_string(
            gio::FILE_ATTRIBUTE_STANDARD_FAST_CONTENT_TYPE,
            "application/octet-stream",
        );
        assert_eq!(
            known_type(&info).as_deref(),
            Some("application/octet-stream")
        );
        info.set_content_type("message/rfc822");
        assert_eq!(known_type(&info).as_deref(), Some("message/rfc822"));
    }

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let path = std::env::current_dir().unwrap().join(format!(
                ".default-open-test-{}-{}",
                std::process::id(),
                NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn image(&self) -> PathBuf {
            let path = self.0.join("selected image.png");
            std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
            path
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn run(
        path: &Path,
        resolve: impl FnOnce(&str) -> Option<&'static str> + 'static,
        launch: impl FnOnce(&&'static str, &gio::File) -> Result<(), glib::Error> + 'static,
    ) -> Result<(), OpenError> {
        let context = glib::MainContext::new();
        let result = Rc::new(RefCell::new(None));
        let completed = result.clone();
        context
            .with_thread_default(|| {
                launch_default_file_with(
                    &gio::File::for_path(path),
                    resolve,
                    launch,
                    move |value| *completed.borrow_mut() = Some(value),
                );
                while result.borrow().is_none() {
                    context.iteration(true);
                }
            })
            .unwrap();
        result.borrow_mut().take().unwrap()
    }

    #[test]
    fn a_shell_call_that_hangs_does_not_block_the_main_loop() {
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let (release, held) = std::sync::mpsc::channel::<()>();
                let result = Rc::new(RefCell::new(None));
                let completed = result.clone();
                launch_off_thread(
                    move || {
                        // Ends by itself so that a failure cannot hang the run.
                        let _ = held.recv_timeout(std::time::Duration::from_secs(10));
                        Err(std::io::Error::other("no such share"))
                    },
                    move |value| *completed.borrow_mut() = Some(value),
                );
                for _ in 0..20 {
                    context.iteration(false);
                }
                assert!(result.borrow().is_none());
                release.send(()).unwrap();
                while result.borrow().is_none() {
                    context.iteration(true);
                }
                let error = result.borrow_mut().take().unwrap().unwrap_err();
                assert!(error.message().contains("no such share"));
            })
            .unwrap();
    }

    #[test]
    fn text_editor_is_launched_for_any_file_and_missing_default_is_reported() {
        let file = gio::File::for_path("/tmp/page.html");
        let launched = RefCell::new(Vec::new());
        launch_text_editor_with(
            &file,
            || Some("editor"),
            |app, file| {
                launched.borrow_mut().push((*app, file.path()));
                Ok(())
            },
            |_| panic!("no fallback with a default application"),
        )
        .unwrap();
        assert_eq!(
            launched.into_inner(),
            [("editor", Some(PathBuf::from("/tmp/page.html")))]
        );
        // The fallback is injected: the real one of Windows starts Notepad.
        let fallen_back = RefCell::new(Vec::new());
        let result = launch_text_editor_with(
            &file,
            || None::<&str>,
            |_, _| panic!("nothing to launch"),
            |file| {
                fallen_back.borrow_mut().push(file.path());
                Err(TextEditorError::NoDefault)
            },
        );
        assert!(matches!(result, Err(TextEditorError::NoDefault)));
        assert_eq!(
            fallen_back.into_inner(),
            [Some(PathBuf::from("/tmp/page.html"))]
        );
        // Elsewhere there is no program to fall back on.
        #[cfg(not(windows))]
        assert!(matches!(notepad(&file), Err(TextEditorError::NoDefault)));
        let failed = launch_text_editor_with(
            &file,
            || Some("editor"),
            |_, _| Err(glib::Error::new(gio::IOErrorEnum::Failed, "boom")),
            |_| panic!("no fallback when starting fails"),
        );
        assert!(matches!(failed, Err(TextEditorError::Launch(message)) if message == "boom"));
    }

    #[test]
    fn image_uses_mime_handler_with_selected_file_not_directory_or_scheme_opener() {
        let fixture = Fixture::new();
        let path = fixture.image();
        let expected = path.clone();
        run(
            &path,
            |content_type| {
                // Without a shared MIME database (GIO on Windows) the type is the extension.
                assert!(
                    content_type == "image/png" || (cfg!(windows) && content_type == ".png"),
                    "{content_type}"
                );
                Some("mock-image-viewer")
            },
            move |app, file| {
                assert_eq!(*app, "mock-image-viewer");
                assert_eq!(file.path(), Some(expected));
                Ok(())
            },
        )
        .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlink_uses_target_mime_but_passes_selected_link_to_handler() {
        let fixture = Fixture::new();
        let target = fixture.image();
        let link = fixture.0.join("selected-link");
        std::os::unix::fs::symlink(target, &link).unwrap();
        let expected = link.clone();
        run(
            &link,
            |content_type| {
                // Without a shared MIME database (GIO on Windows) the type is the extension.
                assert!(
                    content_type == "image/png" || (cfg!(windows) && content_type == ".png"),
                    "{content_type}"
                );
                Some("mock-image-viewer")
            },
            move |_, file| {
                assert_eq!(file.path(), Some(expected));
                Ok(())
            },
        )
        .unwrap();
    }

    #[test]
    fn metadata_failure_reaches_callback_without_launch() {
        let fixture = Fixture::new();
        let error = run(
            &fixture.0.join("missing.png"),
            |_| panic!("missing file must not resolve a handler"),
            |_, _| panic!("missing file must not launch"),
        )
        .unwrap_err();
        assert!(
            matches!(&error, OpenError::Failed(e) if e.matches(gio::IOErrorEnum::NotFound)),
            "{error:?}"
        );
    }

    #[test]
    fn missing_mime_association_reaches_callback_without_scheme_fallback() {
        let fixture = Fixture::new();
        let error = run(
            &fixture.image(),
            |_| None,
            |_, _| panic!("no MIME handler must not launch a directory/scheme handler"),
        )
        .unwrap_err();
        assert!(
            matches!(&error, OpenError::NoDefaultApplication { .. }),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("No default application for image/png")
                || (cfg!(windows) && message.contains("No default application for .png")),
            "{message}"
        );
    }

    #[test]
    fn handler_launch_failure_reaches_callback() {
        let fixture = Fixture::new();
        let error = run(
            &fixture.image(),
            |_| Some("mock-image-viewer"),
            |_, _| {
                Err(glib::Error::new(
                    gio::IOErrorEnum::PermissionDenied,
                    "mock handler launch denied",
                ))
            },
        )
        .unwrap_err();
        assert!(
            matches!(&error, OpenError::Failed(e) if e.matches(gio::IOErrorEnum::PermissionDenied)),
            "{error:?}"
        );
        assert_eq!(error.to_string(), "mock handler launch denied");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn isolated_file_scheme_does_not_override_image_mime_default() {
        const CHILD: &str = "LCMD_DEFAULT_OPEN_TEST_IMAGE";
        if let Some(path) = std::env::var_os(CHILD) {
            let path = PathBuf::from(path);
            let file = gio::File::for_path(&path);
            // This is the handler used by GIO's default URI-opening path.
            let uri_handler = file
                .query_default_handler(None::<&gio::Cancellable>)
                .unwrap();
            assert_eq!(uri_handler.id().as_deref(), Some("mock-directory.desktop"));
            let expected = path.clone();
            run(
                &path,
                |content_type| {
                    gio::AppInfo::default_for_type(content_type, false)
                        .filter(|app| app.id().as_deref() == Some("mock-image.desktop"))
                        .map(|_| "mock-image-viewer")
                },
                move |app, selected| {
                    assert_eq!(*app, "mock-image-viewer");
                    assert_eq!(selected.path(), Some(expected));
                    Ok(())
                },
            )
            .unwrap();
            return;
        }

        let fixture = Fixture::new();
        let applications = fixture.0.join("data/applications");
        let config = fixture.0.join("config");
        std::fs::create_dir_all(&applications).unwrap();
        std::fs::create_dir(&config).unwrap();
        let mime_database = glib::system_data_dirs()
            .into_iter()
            .rev()
            .map(|directory| directory.join("mime"))
            .find(|directory| directory.join("mime.cache").is_file())
            .expect("GIO file typing needs the shared MIME database");
        let mime_dir = fixture.0.join("data/mime");
        std::fs::create_dir(&mime_dir).unwrap();
        for item in std::fs::read_dir(mime_database).unwrap() {
            let item = item.unwrap();
            if item.file_type().unwrap().is_file() {
                std::fs::copy(item.path(), mime_dir.join(item.file_name())).unwrap();
            }
        }
        let test_executable = std::env::current_exe().unwrap();
        for (id, mime) in [
            ("mock-image", "image/png"),
            ("mock-directory", "inode/directory;x-scheme-handler/file"),
        ] {
            std::fs::write(
                applications.join(format!("{id}.desktop")),
                format!(
                    "[Desktop Entry]\nType=Application\nName={id}\n\
                     Exec=\"{}\" --list %f\nMimeType={mime};\n",
                    test_executable.display(),
                ),
            )
            .unwrap();
        }
        std::fs::write(
            config.join("mimeapps.list"),
            "[Default Applications]\n\
             image/png=mock-image.desktop;\n\
             inode/directory=mock-directory.desktop;\n\
             x-scheme-handler/file=mock-directory.desktop;\n",
        )
        .unwrap();
        // Fresh process avoids GIO's cached desktop associations and never changes
        // the caller's environment. All launches above are injected test seams.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "default_open::tests::isolated_file_scheme_does_not_override_image_mime_default",
                "--nocapture",
            ])
            .env(CHILD, fixture.image())
            .env("XDG_CONFIG_HOME", &config)
            .env("XDG_DATA_HOME", fixture.0.join("data"))
            .env("XDG_CONFIG_DIRS", &config)
            .env("XDG_DATA_DIRS", fixture.0.join("data"))
            .env("XDG_CURRENT_DESKTOP", "")
            .env("GIO_USE_VFS", "local")
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                "unix:path=/nonexistent-lcmd-test-bus",
            )
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "isolated association regression failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
