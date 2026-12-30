//! RAR archives through an external tool (see [`crate::rar`]).
use std::any::Any;
use std::borrow::Cow;
use std::ffi::OsString;
use std::io::{self, Read};
use std::sync::Arc;
use std::time::Duration;

use crate::VfsError;
use crate::n_;
use crate::property::PropertyDescriptor;
use crate::rar::{self, RarError, RarTool, Selections};
use crate::vfs::CancelToken;
use crate::vfs::info::{FsKind, FsTraits, PermissionModel};

use super::tool_pass::{PassFile, ToolPasses};
use super::{
    ArchiveAccess, ArchiveFormat, ArchiveInput, IndexBuilder, Member, OpenContext, Probe, Suffixes,
    archive_traits, keys, property_descriptors,
};

/// RAR archives (`archive/rar`), recognised by their signature and listed and read by
/// 7-Zip or unrar. Only local files can be opened (the tool needs a path). Member
/// names reported by the tool are untrusted: control characters are refused besides
/// the checks of [`IndexBuilder::add`], and links are refused. Encrypted members (and
/// archives with encrypted names) are read with the archive's password through 7-Zip
/// only (see [`crate::rar`]). Modification times come from the listing (1 s).
#[derive(Clone, Debug, Default)]
pub struct RarFormat {
    /// Where to look for the tools instead of `PATH`.
    search_path: Option<OsString>,
}

impl RarFormat {
    /// Looks for the tools in `path` instead of `PATH` (tests simulate a missing tool).
    pub fn with_search_path(path: impl Into<OsString>) -> Self {
        Self {
            search_path: Some(path.into()),
        }
    }
}

/// What [`RarFormat::index`] keeps for reading members: the tool that listed the archive, the
/// members it cannot select by name alone, and whether it is a RAR 2.x volume set that only
/// `unrar` reads ([`rar::Listing::needs_unrar`]).
struct RarState {
    tool: RarTool,
    selections: Selections,
    needs_unrar: bool,
    passes: ToolPasses,
}

/// A member read with 7-Zip: a failure is explained. 7-Zip without RAR decoders (Debian's
/// `7zip`) says "Unsupported Method" for a packed member: [`rar::NO_DECODER_MESSAGE`]. For a
/// volume set made by RAR 2.x or older read with 7-Zip because `unrar` is not installed
/// (`old_volumes`), 7-Zip fails the CRC check of a member continued into the next volume:
/// [`rar::OLD_VOLUMES_MESSAGE`] instead of its error. Cancelling and password errors (which
/// ask for the password) stay as they are.
struct Explained<R> {
    inner: R,
    cancel: crate::vfs::CancelToken,
    old_volumes: bool,
}

impl<R: Read> Read for Explained<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf).map_err(|error| {
            let password = crate::PasswordError::of_io(&error).is_some()
                || error.get_ref().is_some_and(
                    <dyn std::error::Error + Send + Sync + 'static>::is::<
                        super::tool::PasswordRefused,
                    >,
                );
            if self.cancel.is_cancelled() || password {
                error
            } else if rar::is_unsupported_method(&error.to_string()) {
                io::Error::other(crate::i18n::gettext(rar::NO_DECODER_MESSAGE))
            } else if self.old_volumes {
                io::Error::other(crate::i18n::gettext(rar::OLD_VOLUMES_MESSAGE))
            } else {
                error
            }
        })
    }
}

impl ArchiveFormat for RarFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static("archive/rar")
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(n_!("RAR archive"))
    }

    fn suffixes(&self) -> Suffixes<'_> {
        Suffixes::Static(&[".rar"])
    }

    /// By the signature, also after the program of a self-extracting archive.
    fn detect(&self, probe: &Probe<'_>) -> bool {
        rar::has_rar_magic(probe.magic)
            || matches!(probe.sfx, Some(super::sfx::Payload::Rar { .. }))
    }

    fn access(&self) -> ArchiveAccess {
        ArchiveAccess::LocalPath
    }

    fn index(
        &self,
        input: ArchiveInput<'_>,
        builder: &mut IndexBuilder<'_>,
    ) -> Result<(), VfsError> {
        let Some(path) = input.local_path() else {
            return Err(builder.invalid(&self.nested_message()));
        };
        let tools = rar::detect_tools(self.search_path.as_deref());
        let map = |builder: &IndexBuilder<'_>, error: RarError| match error {
            RarError::Cancelled => VfsError::Cancelled,
            RarError::Encrypted if rar::can_decrypt(&tools) => builder.password_error(),
            RarError::Encrypted => builder.invalid(rar::UNRAR_PASSWORD_MESSAGE),
            other => builder.invalid(&other.to_string()),
        };
        let code_page = builder.config().zip_code_page();
        let listing = match rar::list_archive(path, &tools, code_page, builder.cancel()) {
            Err(RarError::Encrypted) if rar::can_decrypt(&tools) => {
                let Some(password) = builder.password() else {
                    return Err(builder.password_error());
                };
                let listing = rar::list_archive_with_password(
                    path,
                    &tools,
                    code_page,
                    builder.cancel(),
                    Some(password),
                )
                .map_err(|error| map(builder, error))?;
                builder.mark_password_used();
                listing
            }
            result => result.map_err(|error| map(builder, error))?,
        };
        builder.refuse_same_raw_names();
        let compressed = builder.archive_size();
        let mut files = Vec::new();
        for item in &listing.entries {
            builder.check_cancelled()?;
            if item.name.chars().any(char::is_control) {
                return Err(builder.invalid(crate::n_!("unsafe archive path")));
            }
            if item.link {
                return Err(builder.invalid(crate::n_!("archive links are not supported")));
            }
            if item.special {
                return Err(
                    builder.invalid(crate::n_!("special files in archives are not supported"))
                );
            }
            // A name in a DOS code page is shown decoded (`item.name`, which gets every
            // check below) and selected by the stored bytes the tool listed.
            let stored_name = item
                .raw_name
                .as_deref()
                .map(|raw| Arc::from(super::member_names::display_raw(raw)));
            let member = if item.is_dir {
                Member {
                    modified: item.modified,
                    encrypted: Some(item.encrypted),
                    stored_name,
                    ..Member::directory()
                }
            } else {
                Member {
                    modified: item.modified,
                    encrypted: Some(item.encrypted),
                    raw_name: Some(Arc::from(
                        item.raw_name.as_deref().unwrap_or(item.name.as_bytes()),
                    )),
                    stored_name,
                    offset: files.len() as u64,
                    ..Member::file(item.size)
                }
            };
            if !item.is_dir {
                files.push(PassFile {
                    size: item.size,
                    crc32: item.crc32,
                    encrypted: item.encrypted,
                });
            }
            builder.add(item.name.as_bytes(), member, compressed)?;
        }
        let solid = listing.entries.iter().any(|item| item.solid);
        builder.set_state(Arc::new(RarState {
            selections: Selections::new(&listing.tool, &listing.entries),
            tool: listing.tool,
            needs_unrar: listing.needs_unrar,
            passes: ToolPasses::new(files).solid(solid),
        }));
        Ok(())
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        let state = context
            .state
            .and_then(|state| state.downcast_ref::<RarState>());
        let (Some(path), Some(state), Some(name)) =
            (input.local_path(), state, member.raw_name.as_deref())
        else {
            return Err(io::Error::other(rar::NO_TOOL_MESSAGE));
        };
        let failed = |error| match error {
            RarError::Cancelled => io::Error::other(crate::i18n::gettext("archive read cancelled")),
            RarError::Encrypted => context.password_error(context.password.is_some()),
            other => io::Error::other(other.to_string()),
        };
        let from_pass = match state.passes.find(context.cancel) {
            Some(pass) => pass.open(member.offset, context.password, || {
                rar::print_all(&state.tool, path, context.cancel, context.password).map_err(failed)
            })?,
            None => None,
        };
        let stream: Box<dyn Read + Send> = match from_pass {
            Some(reader) => Box::new(reader),
            None => rar::open_member(
                &state.tool,
                path,
                (name, member.size),
                state.selections.get(name),
                context.cancel,
                context.password,
            )
            .map_err(failed)?,
        };
        if state.tool.kind == rar::ToolKind::SevenZip {
            return Ok(Box::new(Explained {
                inner: stream,
                cancel: context.cancel.clone(),
                old_volumes: state.needs_unrar,
            }));
        }
        Ok(stream)
    }

    fn gains_from_order(&self) -> bool {
        true
    }

    /// Not with encrypted files: RAR 5 changes their checksums with a key, so
    /// that they do not tell what is in them.
    fn start_pass(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
        files: &[&Member],
        _all: bool,
        cancel: &CancelToken,
    ) -> Option<Arc<dyn Any + Send + Sync>> {
        let state = state?.downcast_ref::<RarState>()?;
        if state.needs_unrar || state.passes.encrypted() {
            return None;
        }
        let places = files.iter().map(|member| member.offset);
        Some(state.passes.start(places, cancel)?)
    }

    /// With the same limits as [`ArchiveFormat::start_pass`].
    fn start_pass_in_any_order(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
        files: &[&Member],
        cancel: &CancelToken,
    ) -> Option<Arc<dyn Any + Send + Sync>> {
        let state = state?.downcast_ref::<RarState>()?;
        if state.needs_unrar || state.passes.encrypted() {
            return None;
        }
        let places = files.iter().map(|member| member.offset);
        Some(state.passes.start_keeping(places, cancel)?)
    }

    fn traits(&self) -> FsTraits {
        let mut traits = archive_traits(PermissionModel::None, Duration::from_secs(1));
        traits.names.forbid_control_chars = true;
        traits
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(&[keys::ENCRYPTED])
    }

    /// Encrypted members need 7-Zip: an archive listed with `unrar` cannot be decrypted.
    fn encrypted_message(
        &self,
        state: Option<&(dyn Any + Send + Sync)>,
    ) -> Option<Cow<'static, str>> {
        let state = state.and_then(|state| state.downcast_ref::<RarState>());
        match state {
            Some(state) if state.tool.kind == rar::ToolKind::SevenZip => None,
            _ => Some(Cow::Borrowed(rar::UNRAR_PASSWORD_MESSAGE)),
        }
    }

    fn nested_message(&self) -> Cow<'static, str> {
        Cow::Borrowed(crate::n_!(
            "a RAR archive inside another archive must be unpacked first"
        ))
    }
}
