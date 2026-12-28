use std::ffi::OsStr;
use std::fs::{self};
use std::path::{Path, PathBuf};

use super::filtered::{
    child_location, is_single_component, lexical_path, resolved_path, source_name,
};
use crate::fileops::fault::{self, Point};
use crate::jobs::JobCtx;
use crate::{Location, VfsCaps, VfsError};

/// The native path of `location` when the job may use it with `std::fs` (a local
/// path of a session that is not elevated, see [`crate::VfsRegistry::native_path`]).
/// Every fast path of the copy engine for local files asks this first; without a
/// native path the job goes through the backend (`Vfs`) instead.
pub(super) fn local_path<'a>(ctx: &JobCtx, location: &'a Location) -> Option<&'a Path> {
    ctx.registry.native_path(location)
}

/// The path from which a link at `location` leads where it does: its own, or for one
/// in the trash that of its data.
pub(super) fn link_path(ctx: &JobCtx, location: &Location) -> Option<PathBuf> {
    if crate::trash::is_trash(location) {
        return ctx.registry.resolve(location).local_data(location);
    }
    local_path(ctx, location).map(Path::to_path_buf)
}

pub(super) fn reservation_target(target: &Location) -> Location {
    match target {
        Location::Local(path) => path
            .parent()
            .map_or_else(|| target.clone(), Location::local),
        _ => target.clone(),
    }
}

pub(super) fn destination_name(
    src: &Location,
    target: &Location,
    options: &super::CopyOptions,
    ctx: &JobCtx,
) -> Result<Location, VfsError> {
    let exact_destination = options.exact_destination;
    let mut name = source_name(src);
    // An item of the trash is located by its id, which is not its name and can be
    // a whole path (that of its record).
    let trashed =
        crate::trash::parse(src).is_some_and(|path| path.id.is_some() && path.rest.is_empty());
    if name.is_empty() || trashed {
        name = ctx.registry.resolve(src).stat(src)?.name;
    }
    // Security: the name comes from a record that others may have written.
    if trashed && !is_single_component(&name) {
        return Err(VfsError::from_io(
            src,
            std::io::Error::from(std::io::ErrorKind::InvalidFilename),
        ));
    }
    // One that is gone by now is no name to copy to.
    let is_folder = |path: &Path| path.is_dir() || ctx.was_target_folder(path);
    if let Some(mask) = options
        .rename_mask
        .as_deref()
        .filter(|_| !exact_destination)
    {
        // The target is the folder the masked names go into.
        name = super::name_mask::apply_name_mask(&name.to_string_lossy(), mask).into();
        return match target {
            Location::Local(path) if local_path(ctx, target).is_some() && is_folder(path) => {
                Ok(Location::Local(path.join(name)))
            }
            _ => match ctx.registry.resolve(target).stat(target) {
                Ok(entry) if entry.is_dir_like() => child_location(target, &name),
                Ok(_) => Err(VfsError::NotFound(target.to_string())),
                Err(missing) if missing.is_not_found() => {
                    Err(VfsError::NotFound(target.to_string()))
                }
                Err(error) => Err(error),
            },
        };
    }
    match target {
        Location::Local(path) if local_path(ctx, target).is_some() => {
            if exact_destination {
                return Ok(Location::Local(path.clone()));
            }
            if is_folder(path) {
                return Ok(Location::Local(path.join(name)));
            }
            match fs::symlink_metadata(path) {
                // A root (a drive, a share) that does not answer is no name
                // to copy to: say what is wrong with it.
                Err(error) if path.file_name().is_none() => Err(VfsError::from_io(target, error)),
                // Else a new name, or an existing file: an exact destination.
                _ => Ok(target.clone()),
            }
        }
        // Local files through the elevation helper: its `stat` does not follow a
        // link, so a link to a folder is a folder here, as `is_dir` above.
        Location::Local(_) if !exact_destination => match ctx.registry.resolve(target).stat(target)
        {
            Ok(entry) if entry.is_dir_like() => child_location(target, &name),
            Ok(_) => Ok(target.clone()),
            Err(missing) if missing.is_not_found() => Ok(target.clone()),
            Err(error) => Err(error),
        },
        Location::Remote { .. } | Location::Archive { .. } if !exact_destination => {
            match ctx.registry.resolve(target).stat(target) {
                Ok(entry) if entry.is_dir() => child_location(target, &name),
                Ok(_) => Ok(target.clone()),
                Err(missing) if missing.is_not_found() => Ok(target.clone()),
                Err(error) => Err(error),
            }
        }
        _ => Ok(target.clone()),
    }
}

pub(super) fn remote_child_location(parent: &Location, name: &OsStr) -> Result<Location, VfsError> {
    let Location::Remote { uri } = parent else {
        return Err(VfsError::Unsupported);
    };
    // Cloud locations have their own form (the child of the account level is
    // a bucket or container: `s3://bucket/`, not `s3:///bucket`).
    if let Ok(cloud) = crate::network::CloudUri::parse(uri) {
        return name
            .to_str()
            .and_then(|name| cloud.child(name))
            .map(|child| Location::Remote {
                uri: child.to_uri(),
            })
            .ok_or(VfsError::Unsupported);
    }
    let name = name
        .to_str()
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .filter(|name| !name.contains(['/', '\\']))
        .ok_or(VfsError::Unsupported)?;
    let (base, suffix) = split_uri_suffix(uri);
    let scheme_end = base.find("://").ok_or(VfsError::Unsupported)?;
    let authority_start = scheme_end + 3;
    let authority_end = base[authority_start..]
        .find('/')
        .map_or(base.len(), |offset| authority_start + offset);
    // An empty authority is fine (`admin:///etc`, `file:///x`): the path
    // starts right after `scheme://`.
    if scheme_end == 0 {
        return Err(VfsError::Unsupported);
    }

    let path_start = authority_end;
    let path = &base[path_start..];
    let encoded = percent_encode_segment(name);
    let trimmed_path = path.trim_end_matches('/');
    Ok(Location::Remote {
        uri: format!(
            "{}{}/{}{}",
            &base[..path_start],
            trimmed_path,
            encoded,
            suffix
        ),
    })
}

pub(super) fn split_uri_suffix(uri: &str) -> (&str, &str) {
    let suffix_start = uri
        .char_indices()
        .find_map(|(index, ch)| matches!(ch, '?' | '#').then_some(index))
        .unwrap_or(uri.len());
    uri.split_at(suffix_start)
}

pub(super) fn percent_encode_segment(segment: &str) -> String {
    let mut encoded = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            write!(encoded, "%{byte:02X}").expect("writing to a String cannot fail");
        }
    }
    encoded
}

pub(super) fn percent_decode_segment(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let (Some(high), Some(low)) = (
                bytes
                    .get(index + 1)
                    .and_then(|byte| (*byte as char).to_digit(16)),
                bytes
                    .get(index + 2)
                    .and_then(|byte| (*byte as char).to_digit(16)),
            )
        {
            decoded.push(u8::try_from((high << 4) | low).expect("two hex digits fit in a byte"));
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// The folders to create for `text` (a name, or a relative `/`-separated path)
/// in the remote folder `directory`, parents first; `None` for an empty text,
/// an absolute path, one with `.` or `..`, or a `directory` that is not remote.
#[must_use]
pub fn remote_folder_chain(directory: &Location, text: &str) -> Option<Vec<Location>> {
    if !matches!(directory, Location::Remote { .. }) || text.starts_with(['/', '\\']) {
        return None;
    }
    let mut current = directory.clone();
    let mut chain = Vec::new();
    for part in text.split(['/', '\\']).filter(|part| !part.is_empty()) {
        current = remote_child_location(&current, OsStr::new(part)).ok()?;
        chain.push(current.clone());
    }
    (!chain.is_empty()).then_some(chain)
}

pub(super) fn remote_sibling_location(
    location: &Location,
    name: &str,
) -> Result<Location, VfsError> {
    let Location::Remote { uri } = location else {
        return Err(VfsError::Unsupported);
    };
    let (base, suffix) = split_uri_suffix(uri);
    let Some(slash) = base.rfind('/') else {
        return Err(VfsError::Unsupported);
    };
    let parent = Location::Remote {
        uri: format!("{}{}", &base[..slash], suffix),
    };
    remote_child_location(&parent, OsStr::new(name))
}

/// Refuses `source` when it is a folder of a place that cannot delete folders,
/// for a job that would remove it (Delete, or with `moving` Move).
pub(super) fn require_removable(
    ctx: &JobCtx,
    source: &Location,
    moving: bool,
) -> Result<(), VfsError> {
    // Only file systems behind a URI (those of plugins) keep their folders.
    if !matches!(source, Location::Remote { .. }) {
        return Ok(());
    }
    let vfs = ctx.registry.resolve(source);
    if vfs.info(source).allows(VfsCaps::KEEPS_FOLDERS) && vfs.stat(source)?.is_dir() {
        return Err(VfsError::Denied(crate::policy::folders_kept(moving)));
    }
    Ok(())
}

/// Whether `location` is `parent` or inside it, with links resolved.
pub(super) fn location_is_within(location: &Location, parent: &Location, ctx: &JobCtx) -> bool {
    Resolved::new(location, ctx).is_within(&Resolved::new(parent, ctx))
}

/// A location as [`location_is_within`] compares it. Kept by who compares it with
/// many others: to resolve a local path asks the file system about every folder in it.
pub(super) struct Resolved(Option<Location>);

impl Resolved {
    pub(super) fn new(location: &Location, ctx: &JobCtx) -> Self {
        Self(match location {
            // Elevated: the path as written (links are not resolved here).
            Location::Local(path) if local_path(ctx, location).is_none() => {
                Some(Location::Local(lexical_path(path)))
            }
            Location::Local(path) => {
                let _ = fault::hit(Point::Resolve, path);
                resolved_path(path).ok().map(Location::Local)
            }
            _ => Some(location.clone()),
        })
    }

    pub(super) fn is_within(&self, parent: &Self) -> bool {
        let (Some(location), Some(parent)) = (&self.0, &parent.0) else {
            return false;
        };
        match (location, parent) {
            (Location::Local(location), Location::Local(parent)) => location.starts_with(parent),
            (
                Location::Archive {
                    container: location_container,
                    inner: location,
                },
                Location::Archive {
                    container: parent_container,
                    inner: parent,
                },
            ) => location_container == parent_container && location.0.starts_with(&parent.0),
            (Location::Remote { uri: location }, Location::Remote { uri: parent }) => {
                let (location, _) = split_uri_suffix(location);
                let (parent, _) = split_uri_suffix(parent);
                let parent = parent.trim_end_matches('/');
                location == parent
                    || location
                        .strip_prefix(parent)
                        .is_some_and(|suffix| suffix.starts_with('/'))
            }
            _ => false,
        }
    }
}
