//! What the header of a disk image file says about it, for previews: the
//! variant of the container, its block size, how it is compressed and flags
//! such as "not cleanly closed". Only the header fields are read (each
//! container reads the ones it already knows); damaged headers give an
//! empty description, never an error.
use std::io::{Read, Seek};

use super::container::ContainerKind;
use super::{qcow2, vdi, vhd, vhdx, vmdk};

/// The header details of a disk image file. Texts marked with `n_!` are
/// English and meant to be translated by the caller.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContainerInfo {
    /// The format version ("2", "3", "1.1").
    pub version: Option<String>,
    /// The subformat: "Fixed", "Dynamic", "monolithicSparse" …
    pub variant: Option<String>,
    /// The size of a block, cluster or grain in bytes.
    pub block_bytes: Option<u64>,
    /// How compressed blocks are stored.
    pub compression: Option<&'static str>,
    /// Flags the header sets ("Not cleanly closed", "Encrypted" …).
    pub notes: Vec<&'static str>,
    /// The file name of the parent image of a differencing image, if the
    /// header holds one.
    pub parent: Option<String>,
}

/// The header details of the `kind` image `reader` of `len` bytes.
pub fn container_info<R: Read + Seek + ?Sized>(
    kind: ContainerKind,
    reader: &mut R,
    len: u64,
) -> ContainerInfo {
    match kind.kind() {
        "archive/vhd" => vhd::info(reader, len),
        "archive/vdi" => vdi::info(reader, len),
        "archive/qcow2" => qcow2::info(reader, len),
        "archive/vhdx" => vhdx::info(reader, len),
        "archive/vmdk" => vmdk::info(reader, len),
        _ => ContainerInfo::default(),
    }
}
