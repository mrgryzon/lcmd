//! Physical volumes of a volume group that lie in other image files next to
//! the image (one image per disk of a virtual machine).
//!
//! When a group misses members, the files of the image's folder are looked
//! at, as the parent images of differencing disks are
//! ([`super::super::parent`]): only plain names in the same folder (never a
//! path from the image), only names of disk images (a suffix of a registered
//! container: `.img`, `.raw`, `.qcow2` …), at most [`MAX_SIBLING_IMAGES`]
//! files among at most `MAX_FOLDER_SCAN` names, each a regular file
//! checked before and after it is opened (`stat`, `O_NONBLOCK` on Linux,
//! the same file again: [`super::super::parent::inspect`]), never inside an
//! archive. Each file is opened as its container (encrypted images and
//! images with a parent are skipped) and its bare volume or its partitions
//! are probed for a member with one of the missing ids whose metadata, if
//! it keeps any, names the same group. The file stays open
//! ([`super::super::parent::PinnedFile`]) for the volumes that read it.
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

use super::super::container::{ContainerKind, MAX_FOLDER_SCAN, Siblings};
use super::super::parent::{PinnedFile, PinnedReader, inspect};
use super::super::volume_manager::{GroupMember, VolumeManager};
use super::super::{
    DEEP_AT, DEEP_BYTES, HEAD_BYTES, TAIL_BYTES, VolumeReader, has_disk_suffix, open_disk_with,
    partition, probe_with,
};
use super::compose::SiblingPv;
use super::label::is_lvm;
use crate::archive::fat::Region;

/// Bytes of the label sectors probed.
const HEAD: usize = 2048;

/// Most image files opened while looking for missing members.
pub const MAX_SIBLING_IMAGES: usize = 64;

/// A member found in another image file.
#[derive(Debug)]
pub struct SiblingMember {
    pub member: GroupMember,
    pub device: Arc<SiblingPv>,
}

/// Fills `buffer` from `reader` at `at` as far as it goes.
fn read_some<R: Read + Seek>(reader: &mut R, at: u64, buffer: &mut [u8]) -> usize {
    if reader.seek(SeekFrom::Start(at)).is_err() {
        return 0;
    }
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(count) => filled += count,
        }
    }
    filled
}

/// The container of the image `reader` of `len` bytes (raw when none
/// probes: a bare physical volume has no partition table).
fn container_of(reader: &mut PinnedReader, len: u64) -> ContainerKind {
    let mut head = [0; HEAD_BYTES];
    let head_len = read_some(reader, 0, &mut head);
    let mut tail = [0; TAIL_BYTES];
    let tail_len = if len >= TAIL_BYTES as u64 {
        read_some(reader, len - TAIL_BYTES as u64, &mut tail)
    } else {
        0
    };
    let mut deep = [0; DEEP_BYTES];
    let deep_len = if len >= DEEP_AT + DEEP_BYTES as u64 {
        read_some(reader, DEEP_AT, &mut deep)
    } else {
        0
    };
    probe_with(&head[..head_len], &tail[..tail_len], &deep[..deep_len], len)
        .unwrap_or(ContainerKind::RAW)
}

/// The names of the disk image files of the folder, sorted, at most
/// [`MAX_SIBLING_IMAGES`].
fn candidates(siblings: &Siblings) -> Vec<String> {
    let Ok(entries) = fs::read_dir(siblings.dir()) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .take(MAX_FOLDER_SCAN)
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| Siblings::is_plain_name(name) && has_disk_suffix(&name.to_lowercase()))
        .collect();
    names.sort();
    names.truncate(MAX_SIBLING_IMAGES);
    names
}

/// The members of the group `group` (its id) with the ids `wanted` that lie
/// in image files of the folder `siblings`, read by `manager`.
pub fn find(
    siblings: &Siblings,
    manager: &'static dyn VolumeManager,
    group: &str,
    wanted: &[&str],
) -> Vec<SiblingMember> {
    let mut found: Vec<SiblingMember> = Vec::new();
    let mut seen = Vec::new();
    for name in candidates(siblings) {
        if found.len() >= wanted.len() {
            break;
        }
        let Ok((file, len, id)) = inspect(&siblings.dir().join(&name)) else {
            continue;
        };
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        let file = PinnedFile::new(file);
        let mut reader = file.reader();
        let kind = container_of(&mut reader, len);
        let Ok(disk) = open_disk_with(&mut reader, len, kind, Some(siblings)) else {
            continue;
        };
        if disk.lock().is_some() || disk.parent_link().is_some() {
            continue;
        }
        let mut reader = disk.reader(file.reader());
        let size = disk.size;
        let mut head = [0; HEAD];
        let regions: Vec<Region> =
            if read_some(&mut reader, 0, &mut head) == head.len() && is_lvm(&head) {
                vec![Region::whole(size)]
            } else {
                match partition::read(&mut reader, size) {
                    Ok(Some(table)) => table
                        .partitions
                        .iter()
                        .filter(|partition| !partition.beyond_end)
                        .map(|partition| Region {
                            offset: partition.start,
                            len: partition.len,
                        })
                        .collect(),
                    _ => Vec::new(),
                }
            };
        for region in regions {
            let mut volume = VolumeReader::new(&mut reader, region);
            let mut head = [0; HEAD];
            if read_some(&mut volume, 0, &mut head) != head.len() || !is_lvm(&head) {
                continue;
            }
            let Ok(member) = manager.open(&mut volume, region.len) else {
                continue;
            };
            let same_group = member
                .layout
                .as_ref()
                .is_none_or(|layout| layout.id == group);
            if !same_group
                || !wanted.contains(&member.id.as_str())
                || found.iter().any(|known| known.member.id == member.id)
            {
                continue;
            }
            let device = Arc::new(SiblingPv::new(
                name.clone(),
                file.clone(),
                disk.clone(),
                region,
            ));
            found.push(SiblingMember { member, device });
        }
    }
    found
}
