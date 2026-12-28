//! UDF disc images through the external 7-Zip tool (see [`super::tool`]): images
//! without an ISO 9660 volume, and UDF bridges whose ISO 9660 tree is only a stub
//! (Windows installation images; see [`super::iso::bridge`]). Other images with
//! both (a "UDF bridge", as on most DVDs) are read as ISO 9660 by
//! [`super::IsoFormat`].
use std::borrow::Cow;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::VfsError;
use crate::n_;
use crate::property::{PropertyDescriptor, keys as standard_keys};
use crate::vfs::info::{FsKind, FsTraits, PermissionModel};

use super::iso::{DiscKind, UDF_NEEDS_TOOL_MESSAGE};
use super::seven_zip_format::SEVEN_ZIP_TOOLS;
use super::tool::{self, ArchiveTool, Listed, MemberStream, ToolError, ToolStream, ToolText};
use super::{
    ArchiveAccess, ArchiveFormat, ArchiveInput, IndexBuilder, Member, OpenContext, Probe, Suffixes,
    archive_traits, keys, property_descriptors,
};

const TEXT: ToolText = ToolText { name: "7-Zip" };

/// UDF disc images (`archive/udf`): recognised by the UDF volume recognition
/// sequence at sector 16 (`BEA01`, `NSR02`/`NSR03`) when there is no ISO 9660
/// volume or the ISO 9660 tree is only a stub ([`super::iso::disc_kind`]), listed and read by 7-Zip (`7zz`, `7z` or `7za`) with `-tudf`, exactly as
/// 7z archives are (see [`super::SevenZipFormat`] for how the tool is run and what
/// is refused). Without 7-Zip, opening one fails with
/// [`UDF_NEEDS_TOOL_MESSAGE`]. Only local files can be opened.
#[derive(Clone, Debug, Default)]
pub struct UdfFormat {
    /// Where to look for the tools instead of `PATH`.
    search_path: Option<OsString>,
}

impl UdfFormat {
    /// Looks for the tools in `path` instead of `PATH` (tests simulate a missing tool).
    pub fn with_search_path(path: impl Into<OsString>) -> Self {
        Self {
            search_path: Some(path.into()),
        }
    }

    /// The installed 7-Zip programs this format would use, best first.
    pub fn tools(&self) -> Vec<ArchiveTool> {
        tool::detect_tools(SEVEN_ZIP_TOOLS, self.search_path.as_deref())
    }
}

fn tool_error(error: ToolError) -> String {
    match error {
        ToolError::Cancelled => crate::i18n::gettext("archive read cancelled"),
        ToolError::NoTool => crate::i18n::gettext(UDF_NEEDS_TOOL_MESSAGE),
        ToolError::Encrypted => {
            crate::i18n::gettext("encrypted disc image content is not supported")
        }
        ToolError::Message(message) => message,
    }
}

fn list(
    tool: &ArchiveTool,
    archive: &Path,
    builder: &IndexBuilder<'_>,
) -> Result<Vec<Listed>, ToolError> {
    let command = tool::utc_times(tool::seven_zip_list_command(
        &tool.path,
        archive,
        &["-ba", "-tudf"],
    ));
    let limit = (builder.config().max_entries as u64)
        .saturating_add(1)
        .saturating_mul(8192)
        .min(tool::MAX_LISTING_BYTES);
    let text = tool::read_listing(command, builder.cancel(), &[0, 1], TEXT, limit)?;
    tool::parse_slt_listing(&text, false)
}

impl ArchiveFormat for UdfFormat {
    fn kind(&self) -> FsKind {
        FsKind::from_static("archive/udf")
    }

    fn label(&self) -> Cow<'static, str> {
        Cow::Borrowed(n_!("UDF disc image"))
    }

    fn suffixes(&self) -> Suffixes<'_> {
        // `.iso` belongs to `IsoFormat`; UDF images are recognised by content.
        Suffixes::Static(&[])
    }

    fn detect(&self, probe: &Probe<'_>) -> bool {
        probe.disc == Some(DiscKind::Udf)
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
        let tools = self.tools();
        if tools.is_empty() {
            return Err(builder.invalid(UDF_NEEDS_TOOL_MESSAGE));
        }
        let (tool, entries) = tool::list_with_fallback(&tools, |tool| list(tool, path, builder))
            .map_err(|error| match error {
                ToolError::Cancelled => VfsError::Cancelled,
                other => builder.invalid(&tool_error(other)),
            })?;
        if entries.len() > builder.config().max_entries {
            return Err(builder.invalid(crate::n_!("archive entry limit exceeded")));
        }
        builder.refuse_same_raw_names();
        for item in &entries {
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
            let member = if item.is_dir {
                Member {
                    modified: item.modified,
                    mode: item.mode,
                    ..Member::directory()
                }
            } else {
                Member {
                    modified: item.modified,
                    crc32: item.crc32,
                    mode: item.mode,
                    raw_name: Some(Arc::from(item.name.as_bytes())),
                    ..Member::file(item.size)
                }
            };
            // UDF stores files uncompressed: as for ISO 9660, the limits are
            // those of stored members (the image size times the ratio limit,
            // and the optional caps of the user).
            builder.add_stored(item.name.as_bytes(), member)?;
        }
        builder.set_state(Arc::new(tool));
        Ok(())
    }

    fn open_member(
        &self,
        input: ArchiveInput<'_>,
        member: &Member,
        context: &OpenContext<'_>,
    ) -> io::Result<Box<dyn Read + Send>> {
        let tool = context
            .state
            .and_then(|state| state.downcast_ref::<ArchiveTool>());
        let (Some(path), Some(tool), Some(name)) = (
            input.local_path(),
            tool,
            member.raw_name.as_deref().and_then(tool::member_name_arg),
        ) else {
            return Err(io::Error::other(crate::i18n::gettext(
                UDF_NEEDS_TOOL_MESSAGE,
            )));
        };
        let command = tool::utc_times(tool::seven_zip_member_command(
            &tool.path,
            path,
            &name,
            &["-tudf"],
        ));
        let stream = ToolStream::spawn(command, context.cancel, &[0], TEXT)
            .map_err(|error| io::Error::other(tool_error(error)))?;
        Ok(Box::new(MemberStream::new(stream, member.size)))
    }

    fn traits(&self) -> FsTraits {
        let mut traits = archive_traits(PermissionModel::Posix, Duration::from_secs(1));
        traits.names.forbid_control_chars = true;
        traits
    }

    fn properties(&self) -> Arc<[PropertyDescriptor]> {
        property_descriptors(&[keys::CRC32, standard_keys::UNIX_MODE])
    }

    fn nested_message(&self) -> Cow<'static, str> {
        Cow::Borrowed(crate::n_!(
            "a UDF disc image inside another archive must be unpacked first"
        ))
    }
}
