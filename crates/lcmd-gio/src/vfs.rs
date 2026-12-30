use std::ffi::OsString;
use std::io::{self, Read, Seek, Write};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use gio::prelude::*;
use lcmd_core::{
    Attrs, CancelToken, Entry, EntryKind, FsInfo, Location, Properties, PropertyKey, PropertyValue,
    ReadOnlyFolders, ReadSeek, Vfs, VfsCaps, VfsError, WriteOpts, job_scope, property,
};

use crate::blocking::{self, Call, GRACE};
use crate::info::{self, keys};

const INFO_ATTRIBUTES: &str = concat!(
    "standard::name,standard::type,standard::size,standard::is-hidden,",
    "standard::is-symlink,standard::symlink-target,standard::content-type,",
    "time::modified,unix::mode,unix::uid,unix::gid,access::can-write,",
    "time::access,time::changed,owner::user,owner::group,etag::value,",
    "standard::display-name,access::can-read,access::can-delete,",
    "access::can-rename,access::can-trash"
);

#[derive(Clone, Copy, Debug, Default)]
pub struct GioVfs;

impl GioVfs {
    fn file(location: &Location) -> Result<gio::File, VfsError> {
        match location {
            Location::Local(path) => Ok(gio::File::for_path(path)),
            Location::Remote { uri } => {
                if !Self::is_absolute_uri(uri) {
                    return Err(VfsError::Io {
                        location: location.to_string(),
                        source: io::Error::new(
                            io::ErrorKind::InvalidInput,
                            lcmd_core::i18n::gettext("remote locations must use an absolute URI"),
                        ),
                    });
                }
                Ok(crate::file_for_uri(uri))
            }
            Location::Archive { .. } | Location::Virtual { .. } => Err(VfsError::Unsupported),
        }
    }

    fn is_absolute_uri(uri: &str) -> bool {
        let Some((scheme, rest)) = uri.split_once(':') else {
            return false;
        };
        let mut scheme_bytes = scheme.bytes();
        if !scheme_bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic())
            || !scheme_bytes
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-'))
        {
            return false;
        }

        let bytes = rest.as_bytes();
        let mut index = 0;
        while let Some(&byte) = bytes.get(index) {
            if byte == b'%' {
                if !bytes
                    .get(index + 1..index + 3)
                    .is_some_and(|escape| escape.iter().all(u8::is_ascii_hexdigit))
                {
                    return false;
                }
                index += 3;
            } else if byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'-' | b'.'
                        | b'_'
                        | b'~'
                        | b':'
                        | b'/'
                        | b'?'
                        | b'#'
                        | b'['
                        | b']'
                        | b'@'
                        | b'!'
                        | b'$'
                        | b'&'
                        | b'\''
                        | b'('
                        | b')'
                        | b'*'
                        | b'+'
                        | b','
                        | b';'
                        | b'='
                )
            {
                index += 1;
            } else {
                return false;
            }
        }
        true
    }

    fn child_location(parent: &Location, file: &gio::File) -> Location {
        match parent {
            Location::Local(_) => file.path().map_or_else(
                || Location::Remote {
                    uri: file.uri().to_string(),
                },
                Location::Local,
            ),
            Location::Remote { .. } => Location::Remote {
                uri: file.uri().to_string(),
            },
            Location::Archive { .. } | Location::Virtual { .. } => {
                unreachable!("unsupported locations do not have GIO children")
            }
        }
    }

    fn map_error(location: &Location, error: &glib::Error) -> VfsError {
        match error.kind::<gio::IOErrorEnum>() {
            Some(gio::IOErrorEnum::NotFound) => VfsError::NotFound(location.to_string()),
            Some(gio::IOErrorEnum::PermissionDenied) => {
                VfsError::PermissionDenied(location.to_string())
            }
            Some(gio::IOErrorEnum::Cancelled) => VfsError::Cancelled,
            _ => VfsError::Io {
                location: location.to_string(),
                source: crate::gio_source(error),
            },
        }
    }

    fn map_error_with_cancel(
        location: &Location,
        error: &glib::Error,
        cancel: &CancelToken,
    ) -> VfsError {
        if cancel.is_cancelled() {
            VfsError::Cancelled
        } else {
            Self::map_error(location, error)
        }
    }

    fn check_cancel(cancel: &CancelToken) -> Result<(), VfsError> {
        if cancel.is_cancelled() {
            Err(VfsError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Resolves a symlink entry's target kind with the one follow-query that was already
    /// needed to detect broken links; non-links cost nothing.
    fn resolve_symlink(
        file: &gio::File,
        entry: &mut Entry,
        cancellable: &gio::Cancellable,
    ) -> Result<(), VfsError> {
        let EntryKind::Symlink { broken, to_dir, .. } = &mut entry.kind else {
            return Ok(());
        };
        match file.query_info(
            "standard::type",
            gio::FileQueryInfoFlags::NONE,
            Some(cancellable),
        ) {
            Ok(info) => {
                *broken = false;
                *to_dir = info.file_type() == gio::FileType::Directory;
            }
            Err(error) if error.kind::<gio::IOErrorEnum>() == Some(gio::IOErrorEnum::NotFound) => {
                *broken = true;
                *to_dir = false;
            }
            Err(error) => return Err(Self::map_error(&entry.location, &error)),
        }
        Ok(())
    }

    /// Whether the location's scheme keeps Unix permissions. `GVfs` makes up mode
    /// bits for SMB, FTP, `WebDAV` and AFP (typically `0755` or `0644` for
    /// everything); entries there carry no mode, owner or group.
    fn keeps_unix_modes(location: &Location) -> bool {
        match location {
            Location::Remote { uri } => info::uri_scheme(uri).is_none_or(|scheme| {
                info::scheme_profile(&scheme).traits.permissions
                    == lcmd_core::PermissionModel::Posix
            }),
            _ => true,
        }
    }

    /// Whether the time of a file on this place can be set: where Unix
    /// permissions are kept, and on SMB, which has none but takes the time.
    fn sets_times(location: &Location) -> bool {
        Self::keeps_unix_modes(location)
            || matches!(location, Location::Remote { uri }
                if info::uri_scheme(uri).is_some_and(|scheme| scheme.eq_ignore_ascii_case("smb")))
    }

    fn is_symlink(info: &gio::FileInfo) -> bool {
        info.has_attribute(gio::FILE_ATTRIBUTE_STANDARD_IS_SYMLINK) && info.is_symlink()
    }

    fn entry_from_info(location: Location, info: &gio::FileInfo) -> Entry {
        let name = info
            .name()
            .file_name()
            .map(OsString::from)
            .unwrap_or_default();
        // Backends leave attributes out of the reply (SMB and WebDAV have no
        // `is-symlink`, FTP may have no size): reading a missing one makes GLib
        // log a critical.
        let link_target = || {
            info.has_attribute(gio::FILE_ATTRIBUTE_STANDARD_SYMLINK_TARGET)
                .then(|| info.symlink_target())
                .flatten()
                .unwrap_or_default()
                .into_os_string()
        };
        let kind = if Self::is_symlink(info) {
            EntryKind::Symlink {
                target: link_target(),
                broken: false,
                to_dir: false,
            }
        } else {
            match info.file_type() {
                gio::FileType::Regular => EntryKind::File,
                gio::FileType::Directory => EntryKind::Dir,
                gio::FileType::SymbolicLink => EntryKind::Symlink {
                    target: link_target(),
                    broken: false,
                    to_dir: false,
                },
                _ => EntryKind::Special,
            }
        };
        let modes = Self::keeps_unix_modes(&location);
        let mode = (modes && info.has_attribute("unix::mode"))
            .then(|| info.attribute_uint32("unix::mode"));
        let uid =
            (modes && info.has_attribute("unix::uid")).then(|| info.attribute_uint32("unix::uid"));
        let gid =
            (modes && info.has_attribute("unix::gid")).then(|| info.attribute_uint32("unix::gid"));
        let modified = info
            .has_attribute("time::modified")
            .then(|| info.attribute_uint64("time::modified"))
            .and_then(system_time_from_unix_seconds);
        let size = info
            .has_attribute(gio::FILE_ATTRIBUTE_STANDARD_SIZE)
            .then(|| info.size())
            .and_then(|size| u64::try_from(size).ok());

        Entry {
            name: name.clone(),
            location,
            kind,
            size,
            modified,
            created: None,
            attrs: Attrs {
                unix_mode: mode,
                uid,
                gid,
                readonly: info.has_attribute("access::can-write")
                    && !info.boolean("access::can-write"),
                hidden: (info.has_attribute(gio::FILE_ATTRIBUTE_STANDARD_IS_HIDDEN)
                    && info.is_hidden())
                    || name.to_string_lossy().starts_with('.'),
                windows_flags: 0,
            },
            content_type: info
                .has_attribute(gio::FILE_ATTRIBUTE_STANDARD_CONTENT_TYPE)
                .then(|| info.content_type())
                .flatten()
                .map(|value| value.to_string()),
            extra: Self::extra_properties(info, &name),
        }
    }

    /// The properties of one entry from the attributes of the same query: one `Arc`
    /// when there is any value, nothing otherwise.
    fn extra_properties(info: &gio::FileInfo, name: &OsString) -> Properties {
        let text = |attribute: &str| {
            info.has_attribute(attribute)
                .then(|| info.attribute_string(attribute))
                .flatten()
                .filter(|value| !value.is_empty())
                .map(|value| PropertyValue::text(value.as_str()))
        };
        let flag = |attribute: &str| {
            info.has_attribute(attribute)
                .then(|| PropertyValue::Bool(info.boolean(attribute)))
        };
        let time = |attribute: &str| {
            info.has_attribute(attribute)
                .then(|| info.attribute_uint64(attribute))
                .and_then(system_time_from_unix_seconds)
                .map(PropertyValue::Time)
        };
        let display_name = info
            .has_attribute("standard::display-name")
            .then(|| info.display_name())
            .filter(|display| name.to_str() != Some(display.as_str()))
            .map(|display| PropertyValue::text(display.as_str()));
        // Status change time is only meaningful where the backend has Unix semantics.
        let changed = info
            .has_attribute("unix::mode")
            .then(|| time("time::changed"))
            .flatten();
        [
            (property::keys::ACCESSED, time("time::access")),
            (property::keys::UNIX_CTIME, changed),
            (keys::OWNER, text("owner::user")),
            (keys::GROUP, text("owner::group")),
            (keys::ETAG, text("etag::value")),
            (keys::DISPLAY_NAME, display_name),
            (keys::CAN_READ, flag("access::can-read")),
            (keys::CAN_WRITE, flag("access::can-write")),
            (keys::CAN_DELETE, flag("access::can-delete")),
            (keys::CAN_RENAME, flag("access::can-rename")),
            (keys::CAN_TRASH, flag("access::can-trash")),
        ]
        .into_iter()
        .filter_map(|(key, value)| Some((PropertyKey::from_static(key), value?)))
        .collect()
    }

    /// Removes one file or empty folder.
    fn delete(location: &Location) -> Result<(), VfsError> {
        let target = location.clone();
        blocking::call(location, &Call::Change { to: None }, move |cancellable| {
            Self::file(&target)?
                .delete(Some(cancellable))
                .map_err(|error| Self::map_error(&target, &error))
        })?;
        if let Some(job) = job_scope::current() {
            job.removed(location);
        }
        Ok(())
    }

    /// Whether `location` is a folder itself (not a link to one).
    fn is_folder(location: &Location) -> Result<bool, VfsError> {
        let target = location.clone();
        blocking::call(location, &Call::Query, move |cancellable| {
            let info = Self::file(&target)?
                .query_info(
                    INFO_ATTRIBUTES,
                    gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                    Some(cancellable),
                )
                .map_err(|error| Self::map_error(&target, &error))?;
            Ok(info.file_type() == gio::FileType::Directory && !Self::is_symlink(&info))
        })
    }

    fn children(location: &Location) -> Result<Vec<Location>, VfsError> {
        let target = location.clone();
        blocking::call(location, &Call::Query, move |cancellable| {
            let enumerator = Self::file(&target)?
                .enumerate_children(
                    INFO_ATTRIBUTES,
                    gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                    Some(cancellable),
                )
                .map_err(|error| Self::map_error(&target, &error))?;
            let mut children = Vec::new();
            while let Some(info) = enumerator
                .next_file(Some(cancellable))
                .map_err(|error| Self::map_error(&target, &error))?
            {
                children.push(Self::child_location(&target, &enumerator.child(&info)));
            }
            Ok(children)
        })
    }

    fn exists(location: &Location) -> bool {
        let target = location.clone();
        blocking::call(location, &Call::Query, move |cancellable| {
            Ok(Self::file(&target)?.query_exists(Some(cancellable)))
        })
        .unwrap_or(false)
    }

    /// Removes `location` and what is in it; `cancel`, when given, ends the
    /// walk, and counts what is gone.
    fn remove_recursive(location: &Location, cancel: Option<&CancelToken>) -> Result<(), VfsError> {
        cancel.map_or(Ok(()), Self::check_cancel)?;
        if Self::is_folder(location)? {
            // The first entry that could not be removed; the rest is removed.
            let mut first = None;
            for child in Self::children(location)? {
                if let Err(error) = Self::remove_recursive(&child, cancel) {
                    // A cancel, or a folder that is gone (a lost
                    // connection), ends the walk.
                    if matches!(error, VfsError::Cancelled) || !Self::exists(location) {
                        return Err(error);
                    }
                    first.get_or_insert(error);
                }
            }
            if let Some(error) = first {
                return Err(error);
            }
        }
        Self::delete(location)?;
        if let Some(cancel) = cancel {
            cancel.add_progress(1);
        }
        Ok(())
    }

    /// Starts monitoring a directory using GIO and forwards its native change events.
    ///
    /// The caller owns the returned monitor and should cancel it when monitoring is no
    /// longer needed. GIO backends may coalesce events or report that monitoring is
    /// unsupported for a particular URI.
    ///
    /// # Errors
    ///
    /// Returns an error if `location` is unsupported or the backend cannot monitor it.
    pub fn monitor_directory<F>(
        &self,
        location: &Location,
        callback: F,
    ) -> Result<gio::FileMonitor, VfsError>
    where
        F: Fn(&gio::File, Option<&gio::File>, gio::FileMonitorEvent) + 'static,
    {
        let file = Self::file(location)?;
        let monitor = file
            .monitor_directory(
                gio::FileMonitorFlags::WATCH_MOVES,
                None::<&gio::Cancellable>,
            )
            .map_err(|error| {
                // Most GVfs backends (sftp, smb, ftp, dav) have no monitors.
                if error.matches(gio::IOErrorEnum::NotSupported) {
                    VfsError::Unsupported
                } else {
                    Self::map_error(location, &error)
                }
            })?;
        monitor.connect_changed(move |_, file, other_file, event| {
            callback(file, other_file, event);
        });
        Ok(monitor)
    }

    /// Lists the folder on this thread, giving each entry to `sink`.
    fn enumerate(
        location: &Location,
        cancel: &CancelToken,
        cancellable: &gio::Cancellable,
        sink: &mut dyn FnMut(Entry) -> Result<(), VfsError>,
    ) -> Result<(), VfsError> {
        Self::check_cancel(cancel)?;
        let file = Self::file(location)?;
        let enumerator = file
            .enumerate_children(
                INFO_ATTRIBUTES,
                gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                Some(cancellable),
            )
            .map_err(|error| Self::map_error_with_cancel(location, &error, cancel))?;
        loop {
            Self::check_cancel(cancel)?;
            let next_info = enumerator
                .next_file(Some(cancellable))
                .map_err(|error| Self::map_error_with_cancel(location, &error, cancel))?;
            Self::check_cancel(cancel)?;
            let Some(info) = next_info else {
                return Ok(());
            };
            // A slow device is still answering while the batch fills.
            cancel.tick();
            let child = enumerator.child(&info);
            let child_location = Self::child_location(location, &child);
            let mut entry = Self::entry_from_info(child_location, &info);
            Self::resolve_symlink(&child, &mut entry, cancellable)?;
            Self::check_cancel(cancel)?;
            sink(entry)?;
        }
    }

    /// [`Self::enumerate`] on a thread of its own, so that a cancelled job
    /// does not wait for a server that stopped answering.
    fn enumerate_in_job(
        job: &job_scope::JobScope,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Entry) -> Result<(), VfsError>,
    ) -> Result<(), VfsError> {
        if job.is_stalled(&blocking::server(location)) {
            return Err(VfsError::Cancelled);
        }
        let cancellable = gio::Cancellable::new();
        let (reply, answer) = mpsc::sync_channel(64);
        let (target, token, stop) = (location.clone(), cancel.clone(), cancellable.clone());
        thread::Builder::new()
            .name("lcmd-gio-list".to_owned())
            .spawn(move || {
                let listed = Self::enumerate(&target, &token, &stop, &mut |entry| {
                    reply.send(Some(Ok(entry))).map_err(|_| VfsError::Cancelled)
                });
                let _ = reply.send(listed.err().map(Err));
            })
            .map_err(|error| VfsError::from_io(&location, error))?;
        loop {
            match blocking::wait(&answer, Some(cancel), Duration::ZERO) {
                Ok(Some(Some(entry))) => sink(entry?)?,
                Ok(Some(None)) => return Ok(()),
                Ok(None) => {
                    cancellable.cancel();
                    return Err(VfsError::Cancelled);
                }
                Err(error) => {
                    return Err(VfsError::Io {
                        location: location.to_string(),
                        source: io::Error::other(error.to_string()),
                    });
                }
            }
        }
    }

    fn stat_now(location: &Location, cancellable: &gio::Cancellable) -> Result<Entry, VfsError> {
        let file = Self::file(location)?;
        let info = file
            .query_info(
                INFO_ATTRIBUTES,
                gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                Some(cancellable),
            )
            .map_err(|error| Self::map_error(location, &error))?;
        let mut entry = Self::entry_from_info(location.clone(), &info);
        Self::resolve_symlink(&file, &mut entry, cancellable)?;
        Ok(entry)
    }

    /// Opens a reader that stops at once when `cancel` is cancelled. Without
    /// one, the reader of a job gives the server a while, as its other calls
    /// do.
    fn open_read_worker(
        location: &Location,
        cancel: Option<&CancelToken>,
    ) -> Result<GioReader, VfsError> {
        let job = job_scope::current();
        if let Some(job) = &job
            && job.is_stalled(&blocking::server(location))
        {
            return Err(VfsError::Cancelled);
        }
        let patience = if cancel.is_some() {
            Duration::ZERO
        } else {
            GRACE
        };
        let cancel = cancel.or_else(|| job.as_ref().map(|job| job.cancel()));
        let (sender, receiver) = mpsc::channel();
        let (started, startup) = mpsc::sync_channel(1);
        let worker_location = location.clone();
        thread::Builder::new()
            .name("lcmd-gio-reader".to_owned())
            .spawn(move || {
                let file = match Self::file(&worker_location) {
                    Ok(file) => file,
                    Err(error) => {
                        let _ = started.send(Err(error));
                        return;
                    }
                };
                let stream = match file.read(None::<&gio::Cancellable>) {
                    Ok(stream) => stream,
                    Err(error) => {
                        let _ = started.send(Err(Self::map_error(&worker_location, &error)));
                        return;
                    }
                };
                let _ = started.send(Ok(()));
                let mut stream = stream.into_read();
                while let Ok(command) = receiver.recv() {
                    match command {
                        ReaderCommand::Read(size, reply) => {
                            let mut buffer = vec![0; size];
                            let result = stream
                                .read(&mut buffer)
                                .map(|count| {
                                    buffer.truncate(count);
                                    buffer
                                })
                                .map_err(crate::stream_source);
                            let _ = reply.send(result);
                        }
                        ReaderCommand::Seek(position, reply) => {
                            let _ = reply.send(stream.seek(position));
                        }
                        ReaderCommand::Close(reply) => {
                            let result = stream
                                .into_input_stream()
                                .close(None::<&gio::Cancellable>)
                                .map_err(|error| io::Error::other(error.message().to_string()));
                            let _ = reply.send(result);
                            break;
                        }
                    }
                }
            })
            .map_err(|error| VfsError::from_io(&location, error))?;
        match blocking::wait(&startup, cancel, patience) {
            Ok(Some(opened)) => opened?,
            Ok(None) => return Err(VfsError::Cancelled),
            Err(error) => {
                return Err(VfsError::Io {
                    location: location.to_string(),
                    source: io::Error::other(error.to_string()),
                });
            }
        }
        Ok(GioReader {
            sender,
            cancel: cancel.cloned(),
            patience,
            abandoned: false,
        })
    }

    fn open_write_flagged(
        location: &Location,
        create: gio::FileCreateFlags,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Self::check_cancel(cancel)?;
        match Self::open_write_worker(location, false, create, Some(cancel)) {
            Ok(writer) => Ok(Box::new(writer)),
            Err(error) => {
                Self::check_cancel(cancel)?;
                Err(error)
            }
        }
    }

    fn open_write_worker(
        location: &Location,
        append: bool,
        create: gio::FileCreateFlags,
        cancel: Option<&CancelToken>,
    ) -> Result<GioWriter, VfsError> {
        let job = job_scope::current();
        if let Some(job) = &job
            && job.is_stalled(&blocking::server(location))
        {
            return Err(VfsError::Cancelled);
        }
        let cancel = cancel
            .or_else(|| job.as_ref().map(|job| job.cancel()))
            .cloned();
        // Cancelled only when the writer is left behind: closing then
        // discards what a `replace` wrote instead of committing it.
        let cancellable = gio::Cancellable::new();
        let worker_cancellable = cancellable.clone();
        let (sender, receiver) = mpsc::channel();
        let (started, startup) = mpsc::sync_channel(1);
        let worker_location = location.clone();
        thread::Builder::new()
            .name("lcmd-gio-writer".to_owned())
            .spawn(move || {
                let file = match Self::file(&worker_location) {
                    Ok(file) => file,
                    Err(error) => {
                        let _ = started.send(Err(error));
                        return;
                    }
                };
                let opened = if append {
                    file.append_to(create, Some(&worker_cancellable))
                } else {
                    file.replace(None, false, create, Some(&worker_cancellable))
                };
                let stream = match opened {
                    Ok(stream) => stream,
                    Err(error) => {
                        let _ = started.send(Err(Self::map_error(&worker_location, &error)));
                        return;
                    }
                };
                if started.send(Ok(())).is_err() {
                    // Nobody waits any more.
                    let _ = stream.close(Some(&worker_cancellable));
                    return;
                }
                let mut stream = stream.into_write();
                while let Ok(command) = receiver.recv() {
                    match command {
                        WriterCommand::Write(buffer, reply) => {
                            let _ = reply.send(stream.write(&buffer).map_err(crate::stream_source));
                        }
                        WriterCommand::Flush(reply) | WriterCommand::Close(reply) => {
                            // Closing a replace stream commits it; flush is the fallible commit boundary.
                            let flush_result = stream.flush().map_err(crate::stream_source);
                            let close_result = stream
                                .into_output_stream()
                                .close(Some(&worker_cancellable))
                                .map_err(|error| crate::gio_source(&error));
                            let _ = reply.send(flush_result.and(close_result));
                            break;
                        }
                    }
                }
            })
            .map_err(|error| VfsError::from_io(&location, error))?;
        let mut writer = GioWriter {
            sender,
            location: location.clone(),
            cancel,
            cancellable,
            finish_result: None,
            abandoned: false,
        };
        match writer.answer(&startup) {
            Ok(opened) => opened?,
            Err(error) if writer.abandoned => {
                let _ = error;
                return Err(VfsError::Cancelled);
            }
            Err(error) => {
                return Err(VfsError::Io {
                    location: location.to_string(),
                    source: error,
                });
            }
        }
        Ok(writer)
    }
}

/// Whether the file at `location` (not local: a `GVfs` location such as
/// `smb://host/share/disk.img`) named `name` is browsed like a folder, as
/// [`lcmd_core::vfs::archive::is_archive_file`] decides for a local file: by its
/// name, or for the names that need it by its content
/// ([`lcmd_core::vfs::archive::probe_archive_reader`], mostly less than 64 KiB read
/// through a seekable GIO stream, at most 512 pieces of 4 KiB). Blocks on the network:
/// call it off the main thread.
///
/// # Errors
///
/// The file cannot be opened for reading (permission, network); the caller
/// can then open it as an archive anyway, so that its error page says why.
pub fn probe_archive(location: &Location, name: &str) -> Result<bool, VfsError> {
    if lcmd_core::vfs::archive::is_archive_name(name) {
        return Ok(true);
    }
    if !lcmd_core::vfs::archive::needs_content_probe(name) {
        return Ok(false);
    }
    let folder = lcmd_core::parent_location(location)
        .and_then(|folder| lcmd_core::location_name(&folder))
        .map(|folder| folder.to_string_lossy().into_owned());
    if lcmd_core::vfs::archive::is_outside_maildir(name, folder.as_deref()) {
        return Ok(false);
    }
    let mut reader = GioVfs::open_read_worker(location, None)?;
    let Ok(len) = reader.seek(io::SeekFrom::End(0)) else {
        return Ok(false);
    };
    Ok(lcmd_core::vfs::archive::probe_archive_reader(
        name,
        &mut reader,
        len,
    ))
}

enum ReaderCommand {
    Read(usize, SyncSender<io::Result<Vec<u8>>>),
    Seek(io::SeekFrom, SyncSender<io::Result<u64>>),
    Close(SyncSender<io::Result<()>>),
}

struct GioReader {
    sender: Sender<ReaderCommand>,
    cancel: Option<CancelToken>,
    /// How long after a cancel an answer is still waited for.
    patience: Duration,
    /// A cancelled wait left the thread in its call: nothing waits for it again.
    abandoned: bool,
}

impl GioReader {
    fn answer<T>(&mut self, answer: &Receiver<T>) -> io::Result<T> {
        match blocking::wait(answer, self.cancel.as_ref(), self.patience) {
            Ok(Some(value)) => Ok(value),
            Ok(None) => {
                self.abandoned = true;
                Err(cancelled_read())
            }
            Err(error) => Err(io::Error::new(io::ErrorKind::BrokenPipe, error.to_string())),
        }
    }
}

/// Not `ErrorKind::Interrupted`, which `read_exact` and `io::copy` retry.
fn cancelled_read() -> io::Error {
    io::Error::other("the read was cancelled")
}

impl Read for GioReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.abandoned {
            return Err(cancelled_read());
        }
        let (reply, result) = mpsc::sync_channel(1);
        self.sender
            .send(ReaderCommand::Read(buffer.len(), reply))
            .map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error.to_string()))?;
        let data = self.answer(&result)??;
        buffer[..data.len()].copy_from_slice(&data);
        Ok(data.len())
    }
}

impl Seek for GioReader {
    fn seek(&mut self, position: io::SeekFrom) -> io::Result<u64> {
        if self.abandoned {
            return Err(cancelled_read());
        }
        let (reply, result) = mpsc::sync_channel(1);
        self.sender
            .send(ReaderCommand::Seek(position, reply))
            .map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error.to_string()))?;
        self.answer(&result)?
    }
}

impl Drop for GioReader {
    fn drop(&mut self) {
        let (reply, result) = mpsc::sync_channel(1);
        if self.sender.send(ReaderCommand::Close(reply)).is_ok() && !self.abandoned {
            // A cancelled job must not wait for a server that does not answer.
            let _ = blocking::wait(&result, self.cancel.as_ref(), self.patience);
        }
    }
}

enum WriterCommand {
    Write(Vec<u8>, SyncSender<io::Result<usize>>),
    Flush(SyncSender<io::Result<()>>),
    Close(SyncSender<io::Result<()>>),
}

struct GioWriter {
    sender: Sender<WriterCommand>,
    location: Location,
    cancel: Option<CancelToken>,
    cancellable: gio::Cancellable,
    finish_result: Option<Result<(), (io::ErrorKind, String)>>,
    /// A cancelled wait left the thread in its call: nothing waits for it again.
    abandoned: bool,
}

impl GioWriter {
    fn answer<T>(&mut self, answer: &Receiver<T>) -> io::Result<T> {
        if !self.abandoned {
            match blocking::wait(answer, self.cancel.as_ref(), GRACE) {
                Ok(Some(value)) => return Ok(value),
                Ok(None) => {
                    self.abandoned = true;
                    self.cancellable.cancel();
                    if let Some(job) = job_scope::current() {
                        job.set_stalled(&blocking::server(&self.location));
                        job.leave_unfinished(&self.location, None);
                    }
                }
                Err(error) => {
                    return Err(io::Error::new(io::ErrorKind::BrokenPipe, error.to_string()));
                }
            }
        }
        Err(io::Error::other("the write was cancelled"))
    }
}

impl Write for GioWriter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.abandoned {
            return Err(io::Error::other("the write was cancelled"));
        }
        if self.finish_result.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                lcmd_core::i18n::gettext("write stream has already been committed"),
            ));
        }
        let (reply, result) = mpsc::sync_channel(1);
        self.sender
            .send(WriterCommand::Write(buffer.to_vec(), reply))
            .map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error.to_string()))?;
        self.answer(&result)?
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(result) = &self.finish_result {
            return result
                .as_ref()
                .copied()
                .map_err(|(kind, message)| io::Error::new(*kind, message.clone()));
        }
        let (reply, result) = mpsc::sync_channel(1);
        self.sender
            .send(WriterCommand::Flush(reply))
            .map_err(|error| io::Error::new(io::ErrorKind::BrokenPipe, error.to_string()))?;
        let finish_result = self.answer(&result)?;
        self.finish_result = Some(
            finish_result
                .as_ref()
                .copied()
                .map_err(|error| (error.kind(), error.to_string())),
        );
        finish_result
    }
}

impl Drop for GioWriter {
    fn drop(&mut self) {
        if self.finish_result.is_some() {
            return;
        }
        let (reply, result) = mpsc::sync_channel(1);
        if self.sender.send(WriterCommand::Close(reply)).is_ok() {
            let _ = self.answer(&result);
        }
    }
}

fn system_time_from_unix_seconds(seconds: u64) -> Option<SystemTime> {
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds))
}

/// How long a server is given to be connected to again.
const RECONNECT_PATIENCE: Duration = Duration::from_secs(5);

/// Mounts what holds `file` with no one to ask: what `GVfs` has saved, or a
/// key, has to do. Whether it is mounted now.
fn mount_silently(file: &gio::File, patience: Duration) -> bool {
    // On a context of its own, so that any thread may call this.
    let context = glib::MainContext::new();
    context
        .with_thread_default(|| {
            let cancellable = gio::Cancellable::new();
            let (done, waiting) = mpsc::channel();
            file.mount_enclosing_volume(
                gio::MountMountFlags::NONE,
                None::<&gio::MountOperation>,
                Some(&cancellable),
                move |mounted| {
                    let _ = done.send(mounted.map_or_else(
                        |error| error.matches(gio::IOErrorEnum::AlreadyMounted),
                        |()| true,
                    ));
                },
            );
            let deadline = Instant::now() + patience;
            loop {
                context.iteration(false);
                if let Ok(mounted) = waiting.try_recv() {
                    return mounted;
                }
                if Instant::now() >= deadline {
                    cancellable.cancel();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
        .unwrap_or(false)
}

impl Vfs for GioVfs {
    fn capabilities(&self) -> VfsCaps {
        VfsCaps::READ
            | VfsCaps::WRITE
            | VfsCaps::CREATE_DIR
            | VfsCaps::REMOVE
            | VfsCaps::RENAME
            | VfsCaps::MOVE
            | VfsCaps::WATCH
            | VfsCaps::SEEK
    }

    /// Describes the file system at `location` through its URI scheme and a bounded,
    /// cached `query_filesystem_info` (see [`info`](crate::info)). Call from a worker
    /// thread: a cache miss can block for up to [`info::QUERY_TIMEOUT`].
    fn info(&self, location: &Location) -> FsInfo {
        let Ok(file) = Self::file(location) else {
            return FsInfo::basic(VfsCaps::empty());
        };
        let uri = match location {
            Location::Remote { uri } => Some(uri.as_str()),
            _ => None,
        };
        let scheme = uri
            .and_then(info::uri_scheme)
            .unwrap_or_else(|| "file".to_owned());
        let facts = info::facts_for(&file, &scheme, uri);
        info::build_info(&scheme, &facts, self.capabilities())
    }

    fn read_dir(
        &self,
        location: &Location,
        cancel: &CancelToken,
        sink: &mut dyn FnMut(Vec<Entry>),
    ) -> Result<(), VfsError> {
        let mut batch = Vec::with_capacity(500);
        let mut collect = |entry| {
            batch.push(entry);
            if batch.len() == 500 {
                Self::check_cancel(cancel)?;
                sink(std::mem::replace(&mut batch, Vec::with_capacity(500)));
                Self::check_cancel(cancel)?;
            }
            Ok(())
        };
        match job_scope::current() {
            Some(job) => Self::enumerate_in_job(&job, location, cancel, &mut collect)?,
            None => Self::enumerate(location, cancel, &gio::Cancellable::new(), &mut collect)?,
        }
        Self::check_cancel(cancel)?;
        if !batch.is_empty() {
            sink(batch);
            Self::check_cancel(cancel)?;
        }
        Ok(())
    }

    fn stat(&self, location: &Location) -> Result<Entry, VfsError> {
        let target = location.clone();
        blocking::call(location, &Call::Query, move |cancellable| {
            Self::stat_now(&target, cancellable)
        })
    }

    fn stat_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Entry, VfsError> {
        Self::check_cancel(cancel)?;
        let entry = match self.stat(location) {
            Ok(entry) => entry,
            Err(error) => {
                Self::check_cancel(cancel)?;
                return Err(error);
            }
        };
        Self::check_cancel(cancel)?;
        Ok(entry)
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Ok(Box::new(Self::open_read_worker(location, None)?))
    }

    fn open_read_with_cancel(
        &self,
        location: &Location,
        cancel: &CancelToken,
    ) -> Result<Box<dyn ReadSeek + Send>, VfsError> {
        Self::check_cancel(cancel)?;
        let stream = match Self::open_read_worker(location, Some(cancel)) {
            Ok(stream) => stream,
            Err(error) => {
                Self::check_cancel(cancel)?;
                return Err(error);
            }
        };
        Self::check_cancel(cancel)?;
        Ok(Box::new(stream))
    }

    fn open_write(
        &self,
        location: &Location,
        _opts: WriteOpts,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Ok(Box::new(Self::open_write_worker(
            location,
            false,
            gio::FileCreateFlags::NONE,
            None,
        )?))
    }

    fn open_write_with_cancel(
        &self,
        location: &Location,
        _opts: WriteOpts,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Self::open_write_flagged(location, gio::FileCreateFlags::NONE, cancel)
    }

    fn open_new_with_mode(
        &self,
        location: &Location,
        mode: Option<u32>,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        let private =
            Self::keeps_unix_modes(location) && mode.is_some_and(lcmd_core::vfs::closes_to_others);
        let create = if private {
            gio::FileCreateFlags::PRIVATE
        } else {
            gio::FileCreateFlags::NONE
        };
        Self::open_write_flagged(location, create, cancel)
    }

    fn supports_append(&self, location: &Location) -> bool {
        matches!(location, Location::Remote { .. })
    }

    fn open_append(
        &self,
        location: &Location,
        offset: u64,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        // GIO appends but cannot cut a file: a file that is not exactly
        // `offset` bytes long is not resumed.
        if self.stat(location)?.size != Some(offset) {
            return Err(VfsError::Unsupported);
        }
        Ok(Box::new(Self::open_write_worker(
            location,
            true,
            gio::FileCreateFlags::NONE,
            None,
        )?))
    }

    fn open_append_with_cancel(
        &self,
        location: &Location,
        offset: u64,
        cancel: &CancelToken,
    ) -> Result<Box<dyn Write + Send>, VfsError> {
        Self::check_cancel(cancel)?;
        if self.stat(location)?.size != Some(offset) {
            return Err(VfsError::Unsupported);
        }
        Ok(Box::new(Self::open_write_worker(
            location,
            true,
            gio::FileCreateFlags::NONE,
            Some(cancel),
        )?))
    }

    fn create_file(&self, location: &Location) -> Result<(), VfsError> {
        let target = location.clone();
        blocking::call(location, &Call::Change { to: None }, move |cancellable| {
            let stream = Self::file(&target)?
                .create(gio::FileCreateFlags::NONE, Some(cancellable))
                .map_err(|error| match error.kind::<gio::IOErrorEnum>() {
                    Some(gio::IOErrorEnum::Exists) => VfsError::already_exists(&target),
                    _ => Self::map_error(&target, &error),
                })?;
            stream
                .close(Some(cancellable))
                .map_err(|error| Self::map_error(&target, &error))
        })
    }

    fn create_dir(&self, location: &Location) -> Result<(), VfsError> {
        let target = location.clone();
        blocking::call(location, &Call::Change { to: None }, move |cancellable| {
            Self::file(&target)?
                .make_directory(Some(cancellable))
                .map_err(|error| Self::map_error(&target, &error))
        })
    }

    /// Keeps the permissions of a copy on a server that keeps Unix modes (SFTP,
    /// not FTP, SMB or `WebDAV`). A server that does not take them leaves the
    /// copy with those it gave: that is no reason to fail the copy.
    fn set_permissions(&self, location: &Location, mode: u32) -> Result<(), VfsError> {
        if !Self::keeps_unix_modes(location) {
            return Err(VfsError::Unsupported);
        }
        let target = location.clone();
        blocking::call(location, &Call::Change { to: None }, move |cancellable| {
            Self::file(&target)?
                .set_attribute_uint32(
                    gio::FILE_ATTRIBUTE_UNIX_MODE,
                    mode & 0o7777,
                    gio::FileQueryInfoFlags::NONE,
                    Some(cancellable),
                )
                .map_err(|error| match Self::map_error(&target, &error) {
                    VfsError::Cancelled => VfsError::Cancelled,
                    _ => VfsError::Unsupported,
                })
        })
    }

    /// Keeps the time of a copy on SFTP and SMB (FTP and `WebDAV` cannot be told
    /// it). A server that does not take it leaves the copy with the time it
    /// gave, as before: that is no reason to fail the copy.
    fn set_modified(&self, location: &Location, modified: SystemTime) -> Result<(), VfsError> {
        let seconds = modified
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| VfsError::Unsupported)?
            .as_secs();
        if !Self::sets_times(location) {
            return Err(VfsError::Unsupported);
        }
        let target = location.clone();
        blocking::call(location, &Call::Change { to: None }, move |cancellable| {
            Self::file(&target)?
                .set_attribute_uint64(
                    gio::FILE_ATTRIBUTE_TIME_MODIFIED,
                    seconds,
                    gio::FileQueryInfoFlags::NONE,
                    Some(cancellable),
                )
                .map_err(|error| match Self::map_error(&target, &error) {
                    VfsError::Cancelled => VfsError::Cancelled,
                    _ => VfsError::Unsupported,
                })
        })
    }

    fn reconnect(&self, location: &Location) -> bool {
        let Ok(file) = Self::file(location) else {
            return false;
        };
        mount_silently(&file, RECONNECT_PATIENCE)
    }

    fn remove(&self, location: &Location, recursive: bool) -> Result<(), VfsError> {
        if recursive {
            Self::remove_recursive(location, None)
        } else {
            Self::delete(location)
        }
    }

    fn remove_tree(
        &self,
        location: &Location,
        _read_only: ReadOnlyFolders,
        cancel: &CancelToken,
    ) -> Result<(), VfsError> {
        Self::remove_recursive(location, Some(cancel))
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), VfsError> {
        let (source, destination) = (from.clone(), to.clone());
        blocking::call(from, &Call::Change { to: Some(to) }, move |cancellable| {
            Self::file(&source)?
                .move_(
                    &Self::file(&destination)?,
                    gio::FileCopyFlags::NONE,
                    Some(cancellable),
                    None,
                )
                .map_err(|error| Self::map_error(&destination, &error))
        })
    }
}

#[cfg(test)]
#[path = "../../lcmd-formats/tests/support/outlook_builder.rs"]
mod outlook_builder;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::{Read, Write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("lcmd-gio-vfs-{}-{id}", std::process::id()));
            fs::create_dir(&path).expect("create test directory");
            Self(path)
        }

        fn location(&self) -> Location {
            Location::Local(self.0.clone())
        }

        fn file_uri(&self) -> Location {
            Location::Remote {
                uri: gio::File::for_path(&self.0).uri().to_string(),
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_keeps_the_permissions_of_its_source_where_the_place_keeps_modes() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = TempDir::new();
        fs::write(temp.0.join("copy"), "x").unwrap();
        fs::create_dir(temp.0.join("folder")).unwrap();
        let Location::Remote { uri } = temp.file_uri() else {
            unreachable!()
        };
        let remote = |uri: String| Location::Remote { uri };
        for (name, mode) in [("copy", 0o600), ("copy", 0o640), ("folder", 0o700)] {
            GioVfs
                .set_permissions(&remote(format!("{uri}/{name}")), mode)
                .unwrap();
            let now = fs::metadata(temp.0.join(name)).unwrap().permissions();
            assert_eq!(now.mode() & 0o7777, mode, "{name}");
        }
        // Refused, and asked of a place that makes its modes up: left out.
        for location in [
            remote(format!("{uri}/missing")),
            remote("ftp://example.invalid/copy".into()),
        ] {
            assert!(matches!(
                GioVfs.set_permissions(&location, 0o600),
                Err(VfsError::Unsupported)
            ));
        }
    }

    #[test]
    fn a_copy_keeps_the_time_of_its_source_where_the_place_keeps_times() {
        let temp = TempDir::new();
        fs::write(temp.0.join("copy"), "x").unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_mins(25_000_000);
        let Location::Remote { uri } = temp.file_uri() else {
            unreachable!()
        };
        let copy = Location::Remote {
            uri: format!("{uri}/copy"),
        };
        GioVfs.set_modified(&copy, time).unwrap();
        let modified = fs::metadata(temp.0.join("copy")).unwrap().modified();
        assert_eq!(modified.unwrap(), time);
        // SMB takes the time too.
        assert!(GioVfs::sets_times(&Location::Remote {
            uri: "smb://example.invalid/share/copy".into()
        }));
        assert!(GioVfs::sets_times(&copy));
        // It has no Unix permissions: none are sent.
        assert!(matches!(
            GioVfs.set_permissions(
                &Location::Remote {
                    uri: "smb://example.invalid/share/copy".into()
                },
                0o644
            ),
            Err(VfsError::Unsupported)
        ));
        // A time the place makes up is not set, and nothing is asked of it.
        let ftp = Location::Remote {
            uri: "ftp://example.invalid/copy".into(),
        };
        assert!(matches!(
            GioVfs.set_modified(&ftp, time),
            Err(VfsError::Unsupported)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_private_file_is_private_while_it_is_written() {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = TempDir::new();
        let Location::Remote { uri } = temp.file_uri() else {
            unreachable!()
        };
        for (name, mode, private) in [("key", 0o600, true), ("page", 0o644, false)] {
            let file = Location::Remote {
                uri: format!("{uri}/{name}"),
            };
            let mut writer = GioVfs
                .open_new_with_mode(&file, Some(mode), &CancelToken::default())
                .unwrap();
            writer.write_all(b"content").unwrap();
            let made: Vec<u32> = fs::read_dir(&temp.0)
                .unwrap()
                .map(|entry| entry.unwrap().metadata().unwrap().permissions().mode())
                .collect();
            if private {
                assert!(
                    !made.is_empty() && made.iter().all(|mode| mode.trailing_zeros() >= 6),
                    "{made:?}"
                );
            }
            writer.flush().unwrap();
            drop(writer);
            assert_eq!(fs::read(temp.0.join(name)).unwrap(), b"content");
        }
    }

    /// SMB, `WebDAV` and FTP replies lack `is-symlink` or the size; reading a
    /// missing attribute makes `GLib` log a critical.
    #[test]
    fn a_reply_without_attributes_is_read_without_criticals() {
        let criticals = std::sync::Arc::new(AtomicU64::new(0));
        let seen = std::sync::Arc::clone(&criticals);
        let handler = gio::glib::log_set_handler(
            Some("GLib-GIO"),
            gio::glib::LogLevels::all(),
            false,
            false,
            move |_, _, _| {
                seen.fetch_add(1, Ordering::Relaxed);
            },
        );
        let info = gio::FileInfo::new();
        info.set_name("a");
        info.set_file_type(gio::FileType::Regular);
        let entry = GioVfs::entry_from_info(
            Location::Remote {
                uri: "smb://host/share/a".into(),
            },
            &info,
        );
        gio::glib::log_remove_handler(Some("GLib-GIO"), handler);
        assert_eq!(criticals.load(Ordering::Relaxed), 0);
        assert_eq!(entry.kind, EntryKind::File);
        assert_eq!(entry.size, None);
    }

    #[test]
    fn local_locations_support_listing_streams_mutations_and_recursive_remove() {
        let root = TempDir::new();
        let vfs = GioVfs;
        let root_location = root.location();
        let directory = root.0.join("nested");
        let file = directory.join("report.txt");

        vfs.create_dir(&Location::local(&directory)).unwrap();
        {
            let mut writer = vfs.open_write(&Location::local(&file), WriteOpts).unwrap();
            writer.write_all(b"gio contents").unwrap();
            writer.flush().unwrap();
        }

        let mut entries = Vec::new();
        vfs.read_dir(&root_location, &CancelToken::default(), &mut |batch| {
            entries.extend(batch);
        })
        .unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].is_dir());

        let location = Location::local(&file);
        assert_eq!(vfs.stat(&location).unwrap().size, Some(12));
        // Readers are dropped before renaming: Windows cannot rename an open file.
        {
            let mut reader = vfs.open_read(&location).unwrap();
            assert_eq!(reader.seek(io::SeekFrom::Start(4)).unwrap(), 4);
            let mut suffix = Vec::new();
            reader.read_to_end(&mut suffix).unwrap();
            assert_eq!(suffix, b"contents");
        }
        {
            let mut reader = vfs.open_read(&location).unwrap();
            let mut content = Vec::new();
            reader.read_to_end(&mut content).unwrap();
            assert_eq!(content, b"gio contents");
        }

        let renamed = Location::local(directory.join("renamed.txt"));
        vfs.rename(&location, &renamed).unwrap();
        assert!(vfs.stat(&renamed).is_ok());
        vfs.remove(&Location::local(&directory), true).unwrap();
        assert!(matches!(vfs.stat(&renamed), Err(VfsError::NotFound(_))));
    }

    /// Deleting a folder removes what it can and reports the first failure.
    #[cfg(unix)]
    #[test]
    fn a_recursive_remove_goes_on_past_what_cannot_be_removed() {
        use std::os::unix::fs::PermissionsExt;

        let root = TempDir::new();
        let tree = root.0.join("tree");
        let mode = |path: &std::path::Path, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        for index in 0..8 {
            for kind in ["locked", "open"] {
                let folder = tree.join(format!("{kind}{index}"));
                fs::create_dir_all(&folder).unwrap();
                fs::write(folder.join("file"), b"data").unwrap();
            }
            mode(&tree.join(format!("locked{index}")), 0o555);
        }
        let result = GioVfs.remove(&Location::local(&tree), true);
        let left: Vec<_> = (0..8)
            .map(|index| tree.join(format!("open{index}")).exists())
            .collect();
        let kept = (0..8).all(|index| tree.join(format!("locked{index}/file")).exists());
        for index in 0..8 {
            mode(&tree.join(format!("locked{index}")), 0o755);
        }
        assert!(
            matches!(result, Err(VfsError::PermissionDenied(_))),
            "{result:?}"
        );
        assert_eq!(left, [false; 8], "everything else is removed");
        assert!(kept);
    }

    #[test]
    fn a_delete_job_can_be_cancelled_in_a_folder_and_counts_what_is_gone() {
        let root = TempDir::new();
        let tree = root.0.join("tree");
        fs::create_dir(&tree).unwrap();
        fs::write(tree.join("file"), b"data").unwrap();
        let location = Location::local(&tree);
        let cancelled = CancelToken::default();
        cancelled.cancel();
        assert!(matches!(
            GioVfs.remove_tree(&location, ReadOnlyFolders::Ask, &cancelled),
            Err(VfsError::Cancelled)
        ));
        assert!(tree.join("file").exists());
        let cancel = CancelToken::default();
        let _job = job_scope::enter(cancel.clone());
        GioVfs
            .remove_tree(&location, ReadOnlyFolders::Ask, &cancel)
            .unwrap();
        assert!(!tree.exists());
        assert_eq!(cancel.progress(), 2);
    }

    /// An MBR with one Linux partition, 64 KiB long.
    fn mbr_image() -> Vec<u8> {
        let mut image = vec![0; 64 * 1024];
        image[446 + 4] = 0x83;
        image[446 + 8..446 + 12].copy_from_slice(&1_u32.to_le_bytes());
        image[446 + 12..446 + 16].copy_from_slice(&100_u32.to_le_bytes());
        image[510] = 0x55;
        image[511] = 0xAA;
        image
    }

    /// An ISO 9660 image: a primary and a terminator descriptor.
    fn iso_image() -> Vec<u8> {
        let mut image = vec![0; 40 * 2048];
        for (index, kind) in [(16, 1_u8), (17, 255)] {
            let at = index * 2048;
            image[at] = kind;
            image[at + 1..at + 6].copy_from_slice(b"CD001");
            image[at + 6] = 1;
        }
        image
    }

    #[test]
    fn remote_files_are_probed_by_content_like_local_ones() {
        let root = TempDir::new();
        fs::create_dir(root.0.join("cur")).unwrap();
        let message = b"Subject: x\n\ntext".to_vec();
        let cases: [(&str, Vec<u8>); 16] = [
            // Archives and images named after a time are no messages.
            ("1700000000.disk.img", mbr_image()),
            ("cur/1700000000.disk.img", mbr_image()),
            ("1700000000.backup.tar.gz", b"\x1f\x8b\x08".to_vec()),
            ("cur/1700000000.site.zip", b"PK\x03\x04".to_vec()),
            ("cur/1700000000.M1P2.host", message.clone()),
            ("cur/1700000001.M1P2.host", b"no message".to_vec()),
            ("1700000000.M1P2.host", message),
            ("disk.img", mbr_image()),
            ("disc.img", iso_image()),
            ("notes.img", b"plain text, not an image".to_vec()),
            ("empty.img", Vec::new()),
            ("data.raw", mbr_image()),
            ("data.txt", mbr_image()),
            ("a.msg", outlook_builder::message().file()),
            ("text.msg", b"Subject: x\n\ntext".to_vec()),
            ("empty.oft", Vec::new()),
        ];
        for (name, bytes) in cases {
            let path = root.0.join(name);
            fs::write(&path, bytes).unwrap();
            let Location::Remote { uri } = root.file_uri() else {
                unreachable!()
            };
            let remote = Location::Remote {
                uri: format!("{uri}/{name}"),
            };
            let name = name.rsplit('/').next().unwrap();
            let local = lcmd_core::vfs::archive::is_archive_file(name, Some(&path));
            assert_eq!(probe_archive(&remote, name).unwrap(), local, "{name}");
            assert!(local || !name.starts_with("1700000000.") || name.contains("M1P2"));
            assert_eq!(local && name.contains(".msg"), name == "a.msg");
        }
        // Names that need no content decide without reading.
        let missing = Location::Remote {
            uri: "smb://192.0.2.1/share/none.zip".into(),
        };
        assert!(probe_archive(&missing, "none.zip").unwrap());
        assert!(!probe_archive(&missing, "none.txt").unwrap());
        assert!(!probe_archive(&missing, "1700000000.M1P2.host").unwrap());
    }

    #[test]
    fn an_unreadable_remote_image_is_an_error() {
        let root = TempDir::new();
        let Location::Remote { uri } = root.file_uri() else {
            unreachable!()
        };
        let missing = Location::Remote {
            uri: format!("{uri}/missing.img"),
        };
        assert!(probe_archive(&missing, "missing.img").is_err());
    }

    #[test]
    fn file_uri_locations_work_and_preserve_uri_children() {
        let root = TempDir::new();
        let uri_location = root.file_uri();
        let file = root.0.join("uri # file.txt");
        fs::write(&file, b"uri").unwrap();

        let mut entries = Vec::new();
        GioVfs
            .read_dir(&uri_location, &CancelToken::default(), &mut |batch| {
                entries.extend(batch);
            })
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert!(matches!(entries[0].location, Location::Remote { .. }));
        let file_location = &entries[0].location;
        assert_eq!(
            file_location,
            &Location::Remote {
                uri: gio::File::for_path(&file).uri().to_string()
            }
        );
        assert_eq!(GioVfs.stat(file_location).unwrap().size, Some(3));
        {
            // Dropped before the file is replaced: Windows cannot replace an open file.
            let mut reader = GioVfs.open_read(file_location).unwrap();
            let mut content = Vec::new();
            reader.read_to_end(&mut content).unwrap();
            assert_eq!(content, b"uri");
        }

        {
            let mut writer = GioVfs.open_write(file_location, WriteOpts).unwrap();
            writer.write_all(b"updated").unwrap();
            writer.flush().unwrap();
            assert!(writer.write(b"more").is_err());
            assert_eq!(fs::read(&file).unwrap(), b"updated");
        }

        let destination = Location::Remote {
            uri: gio::File::for_path(root.0.join("moved.txt"))
                .uri()
                .to_string(),
        };
        GioVfs.rename(file_location, &destination).unwrap();
        assert!(GioVfs.stat(&destination).is_ok());
        GioVfs.remove(&destination, false).unwrap();
        assert!(matches!(
            GioVfs.stat(&destination),
            Err(VfsError::NotFound(_))
        ));
        let created_directory = Location::Remote {
            uri: gio::File::for_path(root.0.join("created"))
                .uri()
                .to_string(),
        };
        GioVfs.create_dir(&created_directory).unwrap();
        GioVfs.remove(&created_directory, false).unwrap();
    }

    /// A TAR archive with one file (ustar headers, written by hand).
    fn tar_with(name: &str, data: &[u8]) -> Vec<u8> {
        let mut header = [0_u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..107].copy_from_slice(b"0000644");
        header[108..115].copy_from_slice(b"0000000");
        header[116..123].copy_from_slice(b"0000000");
        header[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
        header[136..147].copy_from_slice(b"00000000000");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        header[148..156].fill(b' ');
        let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
        header[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        let mut tar = header.to_vec();
        tar.extend_from_slice(data);
        tar.resize(tar.len().div_ceil(512) * 512 + 1024, 0);
        tar
    }

    #[test]
    fn archives_in_uri_locations_are_browsed_through_gio() {
        // The way `admin:///…` archives and disk images are read, with a
        // `file:` URI GIO can open without authentication.
        let root = TempDir::new();
        let path = root.0.join("my files #1.tar");
        fs::write(&path, tar_with("inside.txt", b"through gio")).unwrap();
        let registry = lcmd_core::VfsRegistry::default();
        registry.set_fallback_remote(
            std::sync::Arc::new(GioVfs),
            lcmd_core::RemoteSchemes::only(["file"]),
        );
        let container = Location::Remote {
            uri: gio::File::for_path(&path).uri().to_string(),
        };
        let archive_root = Location::Archive {
            container: Box::new(container),
            inner: lcmd_core::location::ArchivePath(PathBuf::new()),
        };
        let vfs = registry.resolve(&archive_root);
        let mut entries = Vec::new();
        vfs.read_dir(&archive_root, &CancelToken::default(), &mut |batch| {
            entries.extend(batch);
        })
        .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "inside.txt");
        let mut content = Vec::new();
        vfs.open_read(&entries[0].location)
            .unwrap()
            .read_to_end(&mut content)
            .unwrap();
        assert_eq!(content, b"through gio");
    }

    #[test]
    fn cancellation_and_unsupported_locations_are_reported() {
        let root = TempDir::new();
        let token = CancelToken::default();
        token.cancel();
        let mut batches = 0;
        assert!(matches!(
            GioVfs.read_dir(&root.location(), &token, &mut |_| batches += 1),
            Err(VfsError::Cancelled)
        ));
        assert_eq!(batches, 0);

        assert!(matches!(
            GioVfs.stat(&Location::Virtual {
                id: "unsupported".to_owned()
            }),
            Err(VfsError::Unsupported)
        ));

        assert!(matches!(
            GioVfs.stat(&Location::Remote {
                uri: "relative/path".to_owned()
            }),
            Err(VfsError::Io { source, .. }) if source.kind() == io::ErrorKind::InvalidInput
        ));
    }

    #[test]
    fn cancellation_from_the_final_listing_batch_is_reported() {
        let root = TempDir::new();
        fs::write(root.0.join("one"), b"1").unwrap();
        let cancel = CancelToken::default();
        let mut batches = 0;
        let result = GioVfs.read_dir(&root.location(), &cancel, &mut |_| {
            batches += 1;
            cancel.cancel();
        });
        assert!(matches!(result, Err(VfsError::Cancelled)));
        assert_eq!(batches, 1);
    }

    #[test]
    fn write_flush_reports_and_remembers_commit_failures() {
        let (sender, receiver) = mpsc::channel();
        let worker = thread::spawn(move || {
            if let WriterCommand::Flush(reply) = receiver.recv().unwrap() {
                reply
                    .send(Err(io::Error::other("injected commit failure")))
                    .unwrap();
            }
        });
        let mut writer = GioWriter {
            sender,
            location: Location::local("unused"),
            cancel: None,
            cancellable: gio::Cancellable::new(),
            finish_result: None,
            abandoned: false,
        };
        assert_eq!(
            writer.flush().unwrap_err().to_string(),
            "injected commit failure"
        );
        assert_eq!(
            writer.flush().unwrap_err().to_string(),
            "injected commit failure"
        );
        assert_eq!(
            writer.write(b"more").unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        worker.join().unwrap();
    }

    #[test]
    fn directory_monitor_can_be_created_and_cancelled() {
        let root = TempDir::new();
        let monitor = GioVfs
            .monitor_directory(&root.location(), |_, _, _| {})
            .unwrap();
        assert!(!monitor.is_cancelled());
        assert!(monitor.cancel());
        assert!(monitor.is_cancelled());
    }

    #[test]
    fn schemes_without_permissions_carry_no_modes() {
        let remote = |uri: &str| Location::Remote {
            uri: uri.to_owned(),
        };
        for uri in [
            "smb://nas/share/doc.txt",
            "SMB://nas/share",
            "ftp://host/a",
            "davs://host/a",
            "afp://host/v",
        ] {
            assert!(!GioVfs::keeps_unix_modes(&remote(uri)), "{uri}");
        }
        for uri in ["sftp://host/a", "nfs://host/a", "file:///tmp/a"] {
            assert!(GioVfs::keeps_unix_modes(&remote(uri)), "{uri}");
        }
        assert!(GioVfs::keeps_unix_modes(&Location::local("/tmp/a")));
    }

    #[test]
    fn info_describes_a_file_uri_location() {
        let root = TempDir::new();
        let vfs = GioVfs;
        for location in [root.location(), root.file_uri()] {
            let info = vfs.info(&location);
            assert!(vfs.capabilities().contains(info.caps));
            assert_eq!(info.read_only, None);
            assert!(info.allows(VfsCaps::WRITE));
        }
        let info = vfs.info(&root.file_uri());
        assert_eq!(info.kind.as_str(), "gvfs/file");
        assert_eq!(info.label, "Local file system");
        assert!(info.property(keys::OWNER).is_some());
        assert!(info.property(keys::CAN_TRASH).is_some());
        assert_eq!(
            vfs.info(&Location::Virtual { id: "x".into() }).caps,
            VfsCaps::empty()
        );
    }

    #[test]
    fn entries_carry_gvfs_extras_declared_in_the_info() {
        let root = TempDir::new();
        let vfs = GioVfs;
        fs::write(root.0.join("file.txt"), b"x").unwrap();
        let info = vfs.info(&root.location());
        let entry = vfs.stat(&Location::local(root.0.join("file.txt"))).unwrap();
        assert!(!entry.extra.is_empty());
        for (key, _) in entry.extra.iter() {
            assert!(info.knows_property(key), "{key} is not declared");
        }
        assert_eq!(
            entry.property(keys::CAN_READ),
            Some(PropertyValue::Bool(true))
        );
        assert!(entry.property(property::keys::ACCESSED).is_some());
        assert!(
            entry
                .property(keys::OWNER)
                .is_some_and(|owner| { owner.as_text().is_some_and(|name| !name.is_empty()) })
        );
        // The display name equals the file name, so it is not repeated.
        assert!(entry.property(keys::DISPLAY_NAME).is_none());
    }
}
