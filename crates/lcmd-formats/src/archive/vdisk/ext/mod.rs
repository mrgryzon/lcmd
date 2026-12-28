//! ext2, ext3 and ext4 volumes of disk images, read-only, with a reader of our
//! own (after the kernel's `Documentation/filesystems/ext4/` and
//! `fs/jbd2/`; no code of the kernel or e2fsprogs is used).
//!
//! Opening a volume checks the superblock ([`superblock`]: geometry bounded
//! by the volume, its checksum, features the reader lacks refused by name),
//! replays the journal of a volume that was not cleanly unmounted in memory
//! ([`journal`]), and reads the root folder. Group descriptors are found in
//! the classic table or their `meta_bg` group and checked (`gdt_csum`,
//! `metadata_csum`) when an inode of their group is first read
//! ([`inode`]). Scanning walks the folders from the root: linear and htree
//! folders block by block, inline folders from their inode ([`dir`]);
//! every entry's inode gives its kind, size, mode, owners, the four times
//! with nanoseconds and, for devices, the device number. File data is read
//! through extent trees or block maps, or from the inode for inline data
//! ([`map`], [`file`]); extended attributes, ACLs included, only on demand
//! ([`xattr`]).
//!
//! Supported: block groups, `flex_bg`, `meta_bg`, `64bit`, `bigalloc`,
//! `sparse_super`/`sparse_super2`, extents and block maps, `huge_file`,
//! `extra_isize`, `inline_data`, htree folders (`large_dir` included),
//! `casefold` (names as stored), `metadata_csum` and `csum_seed` (verified: a
//! mismatch refuses, naming the block), `ea_inode`, `mmp`, `verity` (data as
//! stored), fast, slow and inline symbolic links, revision 0 and volumes
//! without the `filetype` feature, and encrypted folders (`encrypt`,
//! fscrypt v1 and v2 policies, [`crypt`]). Refused: `compression`,
//! `dirdata` and a journal device itself (`journal_dev`).
//!
//! The top folder of an encrypted tree whose key a passphrase protector of
//! the `fscrypt` tool holds (its records in `/.fscrypt` of the volume) is
//! listed as a locked folder, not entered: unlocking it with a passphrase
//! ([`VolumeFs::folder_lock`]) gives a view of the volume
//! ([`VolumeFs::open_folder`]) that lists the tree with its real names and
//! reads its files decrypted (AES-256-XTS contents, AES-256-CTS names, the
//! `IV_INO_LBLK_64`/`_32` flags). Encrypted trees without a usable key are
//! listed with the kernel's no-key names (their folder hash as `ext4_readdir`
//! gives it, [`dirhash`]), and their files fail with the
//! reason. Other modes (Adiantum, HCTR2, AES-128, SM4) and hardware-wrapped
//! keys are refused, naming them. Nothing is ever written.
//!
//! The volume is hostile input: every block number is checked against the
//! file system, extent trees and block maps are bounded (depth, entries),
//! folders are entered once, the records looked at are bounded by the scan
//! limits, link targets by [`MAX_LINK_TARGET`], attribute values by
//! [`super::filesystem::MAX_XATTR_BYTES`], the journal overlay by
//! [`journal::MAX_OVERLAY`], and the metadata cache by [`SCAN_CACHE`].
use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::sync::Arc;
use std::time::Duration;

use crate::archive::{SpecialFile, archive_traits};
use crate::i18n::{Fill, gettext, ngettext};
use crate::property::keys as standard_keys;
use crate::vfs::info::{FsTraits, NameRules, PermissionModel};
use crate::vfs::{CancelToken, ReadSeek};

use super::crypt::fscrypt::{
    self, Context, FileCipher, FolderKey, LockedFolder, Policy, Use,
    protector::{self, FscryptLock},
};
use super::diagnosis::Fact;
use super::filesystem::{
    Extended, FileRef, FsDriver, ScanLimits, ScanSummary, VolumeEntry, VolumeEntryKind, VolumeFs,
    VolumeProbe,
};
use super::{DiskError, invalid, le16};

mod blocks;
mod checksum;
mod crypt;
mod dir;
mod dirhash;
mod file;
mod inode;
mod journal;
mod map;
mod superblock;
mod xattr;

use blocks::{Blocks, Overlay};
use inode::{
    CASEFOLD_FL, ENCRYPT_FL, INDEX_FL, INLINE_DATA_FL, Inode, S_IFDIR, S_IFLNK, S_IFREG, read_inode,
};
use journal::JournalState;
pub(super) use superblock::check_superblock;
use superblock::{
    COMPAT_DIR_INDEX, INCOMPAT_FILETYPE, SUPERBLOCK_AT, SUPERBLOCK_LEN, Superblock, name,
    superblock_facts,
};
pub use xattr::{acl_text, xattr_text};

/// Metadata blocks a scan keeps in memory (bytes).
const SCAN_CACHE: usize = 8 << 20;
/// Metadata blocks a file reader keeps in memory (bytes).
const FILE_CACHE: usize = 1 << 20;
/// Longest symbolic link target read (`PATH_MAX`).
const MAX_LINK_TARGET: u64 = 4096;
/// The inode of the root folder.
const ROOT: u32 = 2;

/// The ext2/3/4 driver.
pub(super) struct ExtDriver;

/// The traits of ext volumes: POSIX names and permissions, nanosecond times.
pub fn ext_traits() -> FsTraits {
    let mut traits = archive_traits(PermissionModel::Posix, Duration::from_nanos(1));
    traits.names = NameRules::posix();
    traits
}

impl FsDriver for ExtDriver {
    fn id(&self) -> &'static str {
        "ext"
    }

    fn identify(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Option<&'static str>> {
        let head = probe.head();
        let Some(superblock) = head.get(1024..2048) else {
            return Ok(None);
        };
        Ok((le16(superblock, 0x38) == 0xEF53).then(|| name(superblock)))
    }

    fn bare_volume(&self, head: &[u8], len: u64) -> bool {
        // The magic and a superblock whose geometry fits the image (the checks
        // of opening it); a volume refused for its features or a damaged
        // checksum is still one, so that opening it says why.
        head.get(1024..2048).is_some_and(|superblock| {
            matches!(
                check_superblock(superblock, len),
                Ok(()) | Err(DiskError::Refused(_))
            )
        })
    }

    fn check(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<(), DiskError> {
        let mut superblock = [0; SUPERBLOCK_LEN];
        super::read_at(volume, len, SUPERBLOCK_AT, &mut superblock)?;
        check_superblock(&superblock, len)
    }

    fn facts(&self, probe: &mut VolumeProbe<'_>) -> io::Result<Vec<Fact>> {
        Ok(probe
            .head()
            .get(1024..2048)
            .map(superblock_facts)
            .unwrap_or_default())
    }

    fn open(&self, volume: &mut dyn ReadSeek, len: u64) -> Result<Arc<dyn VolumeFs>, DiskError> {
        Ok(Arc::new(ExtFs::open(volume, len)?))
    }

    fn traits(&self) -> FsTraits {
        ext_traits()
    }

    fn notes(&self, volume: &mut dyn ReadSeek, len: u64) -> Vec<String> {
        // Only a volume that was not cleanly unmounted has anything to say.
        let mut superblock = [0; SUPERBLOCK_LEN];
        if super::read_at(volume, len, SUPERBLOCK_AT, &mut superblock).is_err()
            || superblock::Superblock::parse(&superblock, len)
                .is_ok_and(|sb| sb.incompat & superblock::INCOMPAT_RECOVER == 0)
        {
            return Vec::new();
        }
        ExtFs::open(volume, len)
            .map(|fs| fs.notes())
            .unwrap_or_default()
    }

    fn properties(&self) -> &'static [&'static str] {
        &[
            standard_keys::UNIX_MODE,
            standard_keys::UNIX_UID,
            standard_keys::UNIX_GID,
            standard_keys::CREATED,
            standard_keys::ACCESSED,
            standard_keys::UNIX_CTIME,
            crate::archive::keys::SPECIAL,
        ]
    }
}

/// An opened ext volume: its checked superblock and the blocks its journal
/// replay changed.
pub struct ExtFs {
    sb: Arc<Superblock>,
    overlay: Arc<Overlay>,
    journal: JournalState,
    len: u64,
    /// The encrypted folder (inode number) a view of the volume lists, with
    /// its key ([`VolumeFs::open_folder`]); `None` for the whole volume.
    folder: Option<(u32, FolderKey)>,
}

impl std::fmt::Debug for ExtFs {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ExtFs")
            .field("name", &self.sb.name)
            .field("len", &self.len)
            .field("journal", &self.journal)
            .finish_non_exhaustive()
    }
}

impl ExtFs {
    /// Opens the ext file system of `volume` (`len` bytes).
    pub fn open(volume: &mut dyn ReadSeek, len: u64) -> Result<Self, DiskError> {
        let mut bytes = [0; SUPERBLOCK_LEN];
        super::read_at(volume, len, SUPERBLOCK_AT, &mut bytes)?;
        let mut sb = Superblock::parse(&bytes, len)?;
        let mut blocks = Blocks::new(
            &mut *volume,
            len,
            sb.block_size,
            sb.blocks,
            Arc::new(Overlay::new()),
            SCAN_CACHE,
        );
        let (overlay, journal) = journal::replay(&sb, &mut blocks)?;
        let overlay = Arc::new(overlay);
        if !overlay.is_empty() {
            blocks.set_overlay(overlay.clone());
            // The journal may have changed the superblock.
            blocks.read_bytes(SUPERBLOCK_AT, &mut bytes)?;
            sb = Superblock::parse(&bytes, len)?;
        }
        let root = read_inode(&sb, &mut blocks, ROOT)?;
        if !root.is_dir() {
            return Err(invalid(crate::n_!("the ext root folder is missing")));
        }
        Ok(Self {
            sb: Arc::new(sb),
            overlay,
            journal,
            len,
            folder: None,
        })
    }

    /// What a preview says about the volume (translated): whether its journal
    /// was replayed, ignored or is elsewhere.
    pub fn notes(&self) -> Vec<String> {
        match &self.journal {
            JournalState::Clean => Vec::new(),
            JournalState::Replayed {
                skipped,
                fast_commit,
                ..
            } => {
                let mut notes = vec![gettext(
                    "Not cleanly unmounted: the changes in the journal are shown",
                )];
                if *skipped > 0 {
                    notes.push(
                        ngettext(
                            // Translators: {count} is a number of blocks.
                            "{count} block of the journal failed its checksum and was left out",
                            "{count} blocks of the journal failed their checksums and were left out",
                            u64::try_from(*skipped).unwrap_or(u64::MAX),
                        )
                        .fill(&[("count", &skipped.to_string())]),
                    );
                }
                if *fast_commit {
                    notes.push(gettext(
                        "Changes in the fast commit area of the journal are not shown",
                    ));
                }
                notes
            }
            JournalState::External => vec![gettext(
                "Not cleanly unmounted: the journal is on another device, so the state on this volume is shown without its last changes",
            )],
            JournalState::Ignored(reason) => vec![
                // Translators: {reason} says what is wrong with the journal (in
                // English).
                gettext(
                    "Not cleanly unmounted: the journal is damaged and was ignored ({reason}); the state on this volume is shown",
                )
                .fill(&[("reason", reason)]),
            ],
        }
    }

    fn blocks<R: Read + io::Seek>(&self, volume: R, cache: usize) -> Blocks<R> {
        Blocks::new(
            volume,
            self.len,
            self.sb.block_size,
            self.sb.blocks,
            self.overlay.clone(),
            cache,
        )
    }
}

/// Most metadata files of the `fscrypt` tool read for one folder.
const MAX_LOCK_FILES: usize = protector::MAX_PROTECTORS;

/// Refused: an encrypted folder whose key the volume does not hold.
const NO_METADATA: &str = crate::n_!("no fscrypt metadata on this volume holds its key");
/// Refused: a key protected on another volume (a login protector of the
/// system volume, linked from this one).
const LINKED: &str = crate::n_!("its key is protected on another file system");
/// Refused: protectors named but missing.
const MISSING: &str = crate::n_!("the protectors of its key are missing");

/// The most encryption policies of a volume whose `fscrypt` records a scan
/// looks up.
const MAX_POLICIES: usize = 256;

/// Whether `name` (as stored, or decrypted) can be a folder entry's name:
/// not empty, `.` or `..` (a decrypted name may be anything), no `/` or NUL.
fn valid_name(name: &[u8]) -> bool {
    !name.is_empty() && name != b"." && name != b".." && !name.contains(&b'/') && !name.contains(&0)
}

/// A refusal (category Encrypted) of the message id `message`.
fn refused(message: &'static str) -> DiskError {
    fscrypt::refusal(gettext(message), Vec::new())
}

/// Damaged: an inode of an encrypted folder without its policy.
fn mixed_policies() -> DiskError {
    invalid(crate::n_!(
        "an encrypted ext folder holds a file of another encryption policy"
    ))
}

/// How the entries of a folder are named and read.
#[derive(Clone)]
enum Crypt {
    Plain,
    /// In an encrypted folder without its key: no-key names.
    NoKey(Policy),
    /// In an encrypted folder whose key is known.
    Key(FolderKey),
}

impl Crypt {
    fn policy(&self) -> Option<&Policy> {
        match self {
            Self::Plain => None,
            Self::NoKey(policy) => Some(policy),
            Self::Key(key) => Some(key.policy()),
        }
    }
}

/// Where the folder hash at the start of a no-key name comes from, as
/// `ext4_readdir` reads the folder without its key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NameHash {
    /// Read as a linear folder (more than one block without an index, or
    /// a volume without `dir_index`): no hash, zeros.
    Zero,
    /// An encrypted and casefolded folder: the hash stored in each entry.
    Stored,
    /// Read through the htree code (an indexed folder, or one of exactly one
    /// block): the hash of the stored name with this effective version.
    Computed(u8),
}

impl NameHash {
    /// How the kernel hashes the names of the encrypted folder `folder`
    /// whose htree root (if it has one) says `root_version`.
    fn of(sb: &Superblock, folder: &Inode, root_version: Option<u8>) -> Self {
        if folder.has(CASEFOLD_FL) {
            return Self::Stored;
        }
        if sb.compat & COMPAT_DIR_INDEX == 0 {
            return Self::Zero;
        }
        let version = if folder.has(INDEX_FL) {
            match root_version {
                Some(version) => version,
                None => return Self::Zero,
            }
        } else if folder.size / sb.block_size == 1 {
            // `is_dx_dir`: a folder of one block is read as an htree leaf.
            sb.def_hash_version
        } else {
            return Self::Zero;
        };
        Self::Computed(dirhash::effective_version(version, sb.unsigned_hash))
    }

    /// The kernel's no-key name of `entry` (stored encrypted) of a folder
    /// hashed as `self` says, on `sb`.
    fn nokey_name(self, entry: &dir::DirEntry, sb: &Superblock) -> Result<Vec<u8>, DiskError> {
        let (hash, minor) = match self {
            Self::Zero => (0, 0),
            // The kernel refuses an entry without room for its hash.
            Self::Stored => entry
                .stored_hash
                .ok_or_else(|| invalid(crate::n_!("an ext folder entry has an invalid name")))?,
            // A version that needs the key or that no kernel knows (a
            // damaged volume, which Linux refuses to list): no hash.
            Self::Computed(version) => dirhash::dirhash(&entry.name, version, sb.hash_seed)
                .map_or((0, 0), |found| (found.hash, found.minor)),
        };
        Ok(fscrypt::nokey_name(hash, minor, &entry.name).into_bytes())
    }
}

/// A folder waiting to be listed.
struct Folder {
    inode: Inode,
    number: u32,
    path: String,
    depth: usize,
    crypt: Crypt,
    context: Option<Context>,
}

/// One scan of a volume.
struct Scan<'a, R> {
    fs: &'a ExtFs,
    blocks: Blocks<R>,
    limits: ScanLimits,
    cancel: &'a CancelToken,
    /// Folder records and blocks looked at, and the most allowed.
    records: usize,
    max_records: usize,
    /// Whether the folders of a policy can be unlocked (a passphrase
    /// protector of the `fscrypt` tool holds its key), by policy.
    lockable: HashMap<Policy, bool>,
}

impl<R: Read + io::Seek> Scan<'_, R> {
    fn count(&mut self, more: usize) -> Result<(), DiskError> {
        self.records = self.records.saturating_add(more);
        if self.records > self.max_records {
            return Err(invalid(crate::n_!("archive entry limit exceeded")));
        }
        if self.cancel.is_cancelled() {
            return Err(DiskError::Cancelled);
        }
        Ok(())
    }

    /// The entries of the folder `folder` as stored (encrypted names
    /// included).
    fn entries(&mut self, folder: &Inode) -> Result<Vec<dir::DirEntry>, DiskError> {
        Ok(self.entries_and_root(folder)?.0)
    }

    /// The entries of `folder` as stored, and the hash version of its htree
    /// root (`dx_root_info.hash_version`) if it has one.
    fn entries_and_root(
        &mut self,
        folder: &Inode,
    ) -> Result<(Vec<dir::DirEntry>, Option<u8>), DiskError> {
        let sb = self.fs.sb.clone();
        let filetype = sb.has(INCOMPAT_FILETYPE);
        if folder.has(INLINE_DATA_FL) {
            if folder.has(ENCRYPT_FL) {
                return Err(invalid(crate::n_!("an ext inode is damaged")));
            }
            let data = map::inline_data(folder)?;
            let found = dir::parse_inline(&data, filetype)?;
            self.count(found.len() + 1)?;
            return Ok((found, None));
        }
        let block_size = usize::try_from(sb.block_size).unwrap_or(1024);
        let count = folder.size.div_ceil(sb.block_size);
        let indexed = folder.has(INDEX_FL);
        let mut found = Vec::new();
        let mut root_version = None;
        let mut buffer = vec![0; block_size];
        let mut logical = 0;
        while logical < count {
            self.count(1)?;
            let mapping = map::map(&sb, &mut self.blocks, folder, logical)?;
            let len = mapping.len().min(count - logical);
            if let map::Mapping::Data { physical, .. } = mapping {
                for index in 0..len {
                    if index > 0 {
                        self.count(1)?;
                    }
                    let block = physical + index;
                    self.blocks.read(block, &mut buffer)?;
                    let kind = dir::kind(&buffer, logical + index, indexed);
                    if sb.metadata_csum() {
                        dir::verify(&buffer, kind, folder.csum_seed, block)?;
                    }
                    if logical + index == 0 && matches!(kind, dir::BlockKind::Index { .. }) {
                        root_version = dir::root_hash_version(&buffer);
                    }
                    if kind == dir::BlockKind::Leaf {
                        let before = found.len();
                        dir::parse(&buffer, block_size, filetype, &mut found)?;
                        self.count(found.len() - before)?;
                    }
                }
            }
            logical += len;
        }
        Ok((found, root_version))
    }

    /// The entry `name` of the (plain) folder `folder`: its inode number and
    /// inode.
    fn child(&mut self, folder: &Inode, name: &[u8]) -> Result<Option<(u32, Inode)>, DiskError> {
        if !folder.is_dir() || folder.has(ENCRYPT_FL) {
            return Ok(None);
        }
        let Some(entry) = self
            .entries(folder)?
            .into_iter()
            .find(|entry| entry.name == name)
        else {
            return Ok(None);
        };
        let inode = read_inode(&self.fs.sb, &mut self.blocks, entry.inode)?;
        Ok(Some((entry.inode, inode)))
    }

    /// The data of the small plain file `file` (metadata of the `fscrypt`
    /// tool).
    fn small_file(&mut self, file: &Inode) -> Result<Vec<u8>, DiskError> {
        if file.file_type() != S_IFREG
            || file.has(ENCRYPT_FL)
            || file.size > protector::MAX_METADATA as u64
        {
            return Err(invalid(protector::METADATA_DAMAGED));
        }
        // At most MAX_METADATA.
        let mut data = vec![0; usize::try_from(file.size).unwrap_or(0)];
        file::read_all(&self.fs.sb, &mut self.blocks, file, &mut data)?;
        Ok(data)
    }

    /// The lock of the folders of `policy`: the `fscrypt` tool's record of
    /// the policy in `/.fscrypt/policies` and its protectors in
    /// `/.fscrypt/protectors`. Refused (with the reason) when the volume
    /// does not hold them or no passphrase protects the key.
    fn find_lock(&mut self, policy: &Policy) -> Result<FscryptLock, DiskError> {
        let root = read_inode(&self.fs.sb, &mut self.blocks, ROOT)?;
        let Some((_, metadata)) = self.child(&root, b".fscrypt")? else {
            return Err(refused(NO_METADATA));
        };
        let Some((_, policies)) = self.child(&metadata, b"policies")? else {
            return Err(refused(NO_METADATA));
        };
        let Some((_, record)) = self.child(&policies, policy.key.hex().as_bytes())? else {
            return Err(refused(NO_METADATA));
        };
        let record = self.small_file(&record)?;
        let parsed = protector::PolicyData::parse(&record)?;
        let Some((_, protectors)) = self.child(&metadata, b"protectors")? else {
            return Err(refused(MISSING));
        };
        let mut files = Vec::new();
        let mut linked = false;
        for descriptor in parsed.protectors().take(MAX_LOCK_FILES) {
            if !protector::is_descriptor(descriptor) {
                return Err(invalid(protector::METADATA_DAMAGED));
            }
            if let Some((_, file)) = self.child(&protectors, descriptor.as_bytes())? {
                files.push(self.small_file(&file)?);
            } else if self
                .child(&protectors, format!("{descriptor}.link").as_bytes())?
                .is_some()
            {
                linked = true;
            }
        }
        if files.is_empty() {
            return Err(refused(if linked { LINKED } else { MISSING }));
        }
        FscryptLock::new(*policy, &record, &files)
    }

    /// Whether the folders of `policy` (a supported one) ask for a password.
    fn lockable(&mut self, policy: &Policy) -> Result<bool, DiskError> {
        if let Some(found) = self.lockable.get(policy) {
            return Ok(*found);
        }
        // Each policy looks up the metadata: a volume of many policies (a
        // real one has a few) lists the rest with no-key names.
        if self.lockable.len() >= MAX_POLICIES {
            return Ok(false);
        }
        let found = match self.find_lock(policy) {
            Ok(_) => true,
            Err(DiskError::Refused(_)) => false,
            Err(DiskError::Invalid(reason)) if reason == protector::METADATA_DAMAGED => false,
            Err(error) => return Err(error),
        };
        self.lockable.insert(*policy, found);
        Ok(found)
    }

    /// The target of the symbolic link `inode` (number `number`, with the
    /// context `context` if it is encrypted).
    fn link_target(
        &mut self,
        inode: &Inode,
        number: u32,
        context: Option<&Context>,
        key: Option<&FolderKey>,
    ) -> Result<String, DiskError> {
        if inode.size > MAX_LINK_TARGET {
            return Err(invalid(crate::n_!("a symbolic link target is too long")));
        }
        // At most MAX_LINK_TARGET.
        let size = usize::try_from(inode.size).unwrap_or(0);
        let stored = if inode.is_fast_symlink(&self.fs.sb) {
            inode.block[..size].to_vec()
        } else {
            let mut target = vec![0; size];
            file::read_all(&self.fs.sb, &mut self.blocks, inode, &mut target)?;
            target
        };
        let target = match context {
            Some(context) => crypt::link_target(&self.fs.sb, &stored, number, context, key)?,
            None => stored,
        };
        Ok(String::from_utf8_lossy(&target).into_owned())
    }

    /// The name of `entry` of a folder named as `names` says.
    fn name(
        entry: &dir::DirEntry,
        crypt: &Crypt,
        names: Option<&FileCipher>,
        hash: NameHash,
        sb: &Superblock,
    ) -> Result<Vec<u8>, DiskError> {
        let name = match crypt {
            Crypt::Plain => entry.name.clone(),
            Crypt::NoKey(_) | Crypt::Key(_) => {
                if entry.name.len() < fscrypt::MIN_NAME {
                    return Err(invalid(crate::n_!(
                        "an ext folder entry has an invalid name"
                    )));
                }
                match names {
                    Some(cipher) => cipher.decrypt_name(&entry.name)?,
                    None => hash.nokey_name(entry, sb)?,
                }
            }
        };
        if !valid_name(&name) {
            return Err(invalid(crate::n_!(
                "an ext folder entry has an invalid name"
            )));
        }
        Ok(name)
    }

    /// Lists `start` and everything below it.
    fn run(
        &mut self,
        start: Folder,
        visit: &mut dyn FnMut(VolumeEntry) -> Result<(), DiskError>,
    ) -> Result<(), DiskError> {
        let sb = self.fs.sb.clone();
        let mut entered = HashSet::from([start.number]);
        let mut folders = vec![start];
        while let Some(folder) = folders.pop() {
            let names = match (&folder.crypt, &folder.context) {
                (Crypt::Key(key), Some(context)) => {
                    Some(key.cipher(Use::Names, &context.nonce, folder.number, &sb.uuid)?)
                }
                (Crypt::Key(_), None) => return Err(mixed_policies()),
                _ => None,
            };
            let (entries, root_version) = self.entries_and_root(&folder.inode)?;
            let hash = NameHash::of(&sb, &folder.inode, root_version);
            for entry in entries {
                if self.cancel.is_cancelled() {
                    return Err(DiskError::Cancelled);
                }
                if entry.name == b"." || entry.name == b".." {
                    continue;
                }
                let name = Self::name(&entry, &folder.crypt, names.as_ref(), hash, &sb)?;
                // Names that are not UTF-8 are shown with replacement
                // characters (as Rock Ridge names of ISO images).
                let name = String::from_utf8_lossy(&name);
                let child_path = if folder.path.is_empty() {
                    name.into_owned()
                } else {
                    format!("{}/{name}", folder.path)
                };
                let inode = read_inode(&sb, &mut self.blocks, entry.inode)?;
                if inode.links == 0 {
                    return Err(invalid(crate::n_!(
                        "an ext folder entry points to a deleted inode"
                    )));
                }
                let context = crypt::context(&sb, &mut self.blocks, &inode)?;
                let kind = inode.file_type();
                // Every file, folder and link of an encrypted folder shares
                // its policy (special files are not encrypted).
                if let Some(policy) = folder.crypt.policy()
                    && matches!(kind, S_IFDIR | S_IFREG | S_IFLNK)
                    && context.as_ref().map(|context| &context.policy) != Some(policy)
                {
                    return Err(mixed_policies());
                }
                let crypt = match (&folder.crypt, &context) {
                    (Crypt::Plain, Some(context)) => Crypt::NoKey(context.policy),
                    (crypt, _) => crypt.clone(),
                };
                let mut found = VolumeEntry::directory(child_path);
                found.modified = inode.modified;
                found.accessed = inode.accessed;
                found.changed = inode.changed;
                found.created = inode.created;
                found.mode = Some(u32::from(inode.mode));
                found.uid = Some(u64::from(inode.uid));
                found.gid = Some(u64::from(inode.gid));
                match kind {
                    S_IFDIR => {
                        if folder.depth >= self.limits.max_depth {
                            return Err(invalid(crate::n_!("folders are nested too deeply")));
                        }
                        if !entered.insert(entry.inode) {
                            return Err(invalid(crate::n_!(
                                "an ext folder is linked more than once"
                            )));
                        }
                        // The top folder of an encrypted tree whose key a
                        // passphrase unlocks: listed locked.
                        if let (Crypt::Plain, Some(context)) = (&folder.crypt, &context)
                            && context.policy.check().is_ok()
                            && self.lockable(&context.policy)?
                        {
                            found.locked = true;
                            found.file = FileRef {
                                offset: u64::from(entry.inode),
                                aux: 0,
                            };
                            visit(found)?;
                            continue;
                        }
                        visit(found.clone())?;
                        folders.push(Folder {
                            inode,
                            number: entry.inode,
                            path: found.path,
                            depth: folder.depth + 1,
                            crypt,
                            context,
                        });
                        continue;
                    }
                    S_IFREG => {
                        found.kind = VolumeEntryKind::File;
                        found.size = inode.size;
                        found.file = FileRef {
                            offset: u64::from(entry.inode),
                            aux: 0,
                        };
                    }
                    S_IFLNK => {
                        let key = match &crypt {
                            Crypt::Key(key) => Some(key),
                            _ => None,
                        };
                        found.kind = VolumeEntryKind::Symlink(self.link_target(
                            &inode,
                            entry.inode,
                            context.as_ref(),
                            key,
                        )?);
                    }
                    // Devices, FIFOs and sockets: listed, they hold no data.
                    // Other file types (none exist) are left out.
                    kind => {
                        let device = matches!(kind, 0o020_000 | 0o060_000).then(|| inode.device());
                        match SpecialFile::from_mode(u32::from(kind), device) {
                            Some(special) => found.kind = VolumeEntryKind::Special(special),
                            None => continue,
                        }
                    }
                }
                visit(found)?;
            }
        }
        Ok(())
    }
}

impl ExtFs {
    /// A scan of `blocks` (for lookups outside a listing: generous limits).
    fn scanner<'a, R: Read + io::Seek>(
        &'a self,
        blocks: Blocks<R>,
        cancel: &'a CancelToken,
    ) -> Scan<'a, R> {
        let limits = ScanLimits {
            max_entries: 1 << 20,
            max_depth: 64,
        };
        Scan {
            fs: self,
            blocks,
            limits,
            cancel,
            records: 0,
            max_records: limits.max_entries,
            lockable: HashMap::new(),
        }
    }

    /// The folder where a scan starts: the root, or the encrypted folder of
    /// a view with its key.
    fn start<R: Read + io::Seek>(&self, blocks: &mut Blocks<R>) -> Result<Folder, DiskError> {
        let (number, crypt) = match &self.folder {
            Some((number, key)) => (*number, Crypt::Key(key.clone())),
            None => (ROOT, Crypt::Plain),
        };
        let inode = read_inode(&self.sb, blocks, number)?;
        let context = crypt::context(&self.sb, blocks, &inode)?;
        let crypt = match (crypt, &context) {
            (Crypt::Key(key), Some(context)) if context.policy == *key.policy() => Crypt::Key(key),
            (Crypt::Key(_), _) => return Err(refused(fscrypt::KEY_MISMATCH)),
            // An encrypted root: listed with no-key names.
            (_, Some(context)) => Crypt::NoKey(context.policy),
            (crypt, None) => crypt,
        };
        Ok(Folder {
            inode,
            number,
            path: String::new(),
            depth: 0,
            crypt,
            context,
        })
    }

    /// The encrypted folder `folder` (a locked entry of a scan): its inode
    /// number, inode and context.
    fn locked_folder<R: Read + io::Seek>(
        &self,
        blocks: &mut Blocks<R>,
        folder: FileRef,
    ) -> Result<(u32, Context), DiskError> {
        let bad = || invalid(crate::n_!("bad disk image member"));
        let number = u32::try_from(folder.offset).map_err(|_| bad())?;
        if folder.aux != 0 || self.folder.is_some() {
            return Err(bad());
        }
        let inode = read_inode(&self.sb, blocks, number)?;
        if !inode.is_dir() {
            return Err(bad());
        }
        let context = crypt::context(&self.sb, blocks, &inode)?.ok_or_else(bad)?;
        context.policy.check()?;
        Ok((number, context))
    }

    /// Why the encrypted file whose context is `context` cannot be read
    /// without a key.
    fn no_key<R: Read + io::Seek>(&self, blocks: Blocks<R>, context: &Context) -> DiskError {
        if let Err(error) = context.policy.check() {
            return error;
        }
        let cancel = CancelToken::default();
        let reason = match self.scanner(blocks, &cancel).find_lock(&context.policy) {
            Ok(_) => {
                gettext("this file is in an encrypted folder: open the folder to give its password")
            }
            Err(DiskError::Io(error)) => return DiskError::Io(error),
            Err(error) => {
                let reason = match error {
                    DiskError::Refused(refusal) => refusal.message,
                    other => other.to_string(),
                };
                // Translators: {reason} says why the key is missing.
                gettext("this file is in an encrypted folder whose key is not available: {reason}")
                    .fill(&[("reason", &reason)])
            }
        };
        fscrypt::refusal(reason, Vec::new())
    }
}

impl VolumeFs for ExtFs {
    fn scan(
        &self,
        volume: &mut dyn ReadSeek,
        limits: ScanLimits,
        cancel: &CancelToken,
        visit: &mut dyn FnMut(VolumeEntry) -> Result<(), DiskError>,
    ) -> Result<ScanSummary, DiskError> {
        let mut scan = Scan {
            fs: self,
            blocks: self.blocks(volume, SCAN_CACHE),
            limits,
            cancel,
            records: 0,
            max_records: limits.max_entries.saturating_mul(2).saturating_add(16),
            lockable: HashMap::new(),
        };
        let start = self.start(&mut scan.blocks)?;
        scan.run(start, visit)?;
        Ok(ScanSummary {
            label: self.sb.label.clone(),
        })
    }

    fn open_file<'a>(
        &self,
        volume: Box<dyn ReadSeek + Send + 'a>,
        file: FileRef,
        size: u64,
    ) -> io::Result<Box<dyn Read + Send + 'a>> {
        if size == 0 {
            return Ok(Box::new(io::empty()));
        }
        let mut blocks = self.blocks(volume, FILE_CACHE);
        let (number, inode) = self.file_inode(&mut blocks, file).map_err(file::io_error)?;
        let context = crypt::context(&self.sb, &mut blocks, &inode).map_err(file::io_error)?;
        let Some(context) = context else {
            return Ok(Box::new(
                file::FileReader::new(self.sb.clone(), blocks, inode).map_err(file::io_error)?,
            ));
        };
        match &self.folder {
            Some((_, key)) if *key.policy() == context.policy => Ok(Box::new(
                crypt::DecryptingReader::new(self.sb.clone(), blocks, inode, number, &context, key)
                    .map_err(file::io_error)?,
            )),
            // Unpack and Test skip such files and report them.
            _ => Err(match self.no_key(blocks, &context) {
                DiskError::Io(error) => error,
                other => io::Error::new(io::ErrorKind::Unsupported, other.to_string()),
            }),
        }
    }

    fn extended(&self, volume: &mut dyn ReadSeek, file: FileRef) -> Result<Extended, DiskError> {
        let mut blocks = self.blocks(volume, FILE_CACHE);
        let (_, inode) = self.file_inode(&mut blocks, file)?;
        xattr::read(&self.sb, &mut blocks, &inode)
    }

    fn folder_lock(
        &self,
        volume: &mut dyn ReadSeek,
        folder: FileRef,
    ) -> Result<Box<dyn LockedFolder>, DiskError> {
        let mut blocks = self.blocks(volume, FILE_CACHE);
        let (_, context) = self.locked_folder(&mut blocks, folder)?;
        let cancel = CancelToken::default();
        let lock = self.scanner(blocks, &cancel).find_lock(&context.policy)?;
        Ok(Box::new(lock))
    }

    fn open_folder(
        &self,
        volume: &mut dyn ReadSeek,
        folder: FileRef,
        key: &FolderKey,
    ) -> Result<Arc<dyn VolumeFs>, DiskError> {
        let mut blocks = self.blocks(volume, FILE_CACHE);
        let (number, context) = self.locked_folder(&mut blocks, folder)?;
        if context.policy != *key.policy() {
            return Err(refused(fscrypt::KEY_MISMATCH));
        }
        Ok(Arc::new(Self {
            sb: self.sb.clone(),
            overlay: self.overlay.clone(),
            journal: self.journal.clone(),
            len: self.len,
            folder: Some((number, key.clone())),
        }))
    }
}

impl ExtFs {
    /// The regular file `file` (a reference from a scan): its number and
    /// inode.
    fn file_inode<R: Read + io::Seek>(
        &self,
        blocks: &mut Blocks<R>,
        file: FileRef,
    ) -> Result<(u32, Inode), DiskError> {
        let bad = || invalid(crate::n_!("bad disk image member"));
        let number = u32::try_from(file.offset).map_err(|_| bad())?;
        if file.aux != 0 {
            return Err(bad());
        }
        let inode = read_inode(&self.sb, blocks, number)?;
        if inode.file_type() != S_IFREG {
            return Err(bad());
        }
        Ok((number, inode))
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod fscrypt_tests;
