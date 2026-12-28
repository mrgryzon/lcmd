# Disk images: scope, decisions and references

What lcmd's virtual disk support covers, why it is built the way it is, and
which specification or reference reader each part follows.

- How the code works: [ARCHITECTURE.md](ARCHITECTURE.md), "Archives and adding
  an archive format" (containers, parent chains, volume layers, file systems,
  encryption, writing).
- What users see: [guide/disk-images.md](guide/disk-images.md).
- What may still come: [ROADMAP.md](ROADMAP.md).

## Scope

lcmd is a file manager: it browses, reads and writes files in images. So:

- **Read:** every variant that Hyper-V, VirtualBox, VMware and QEMU produce
  for raw, VHD, VHDX, VDI, VMDK and QCOW2, snapshots and parent chains
  included; LVM2; FAT, exFAT, ext2/3/4, Btrfs, NTFS, XFS and SquashFS 4.0 with
  their metadata.
- **Write:** FAT and exFAT only, in every container, partition, logical volume
  and encryption layer that can be written safely.
- **Never planned:** formatting, checking or repairing volumes, and creating
  virtual disks (only empty floppy disk images can be made). The formats' own
  tools do that.
- **Refused with the reason, no plans:** Linux MD RAID, Windows dynamic disks,
  Apple Partition Map, BSD disklabels, VMware raw device mappings and
  VMware-encrypted VMDKs (they need a key server), Hyper-V VHD Sets, WIMBoot
  files (they need the external WIM), and writing an image that is itself
  inside an archive.
- **Not planned** (refused or read-only with the reason):
  - creating, reverting to and deleting QCOW2 snapshots (they are listed and
    read in the image's `Snapshots` folder), and the VM state some hold:
    QEMU's tools do that;
  - writing QCOW2 images with an external data file, and QCOW2 images that
    were not closed cleanly and have more than 4 Mi clusters;
  - LVM2 cache, writecache, VDO and integrity volumes, and RAID volumes during
    a reshape;
  - writing to ext, Btrfs, NTFS and XFS, to ESXi snapshots (seSparse, vmfsSparse),
    to VMDK descriptors with read-only, zero or compressed extents, to
    BitLocker volumes that are suspended or partly encrypted, to LUKS2 volumes
    with integrity protection and to QCOW2 images with the legacy AES
    encryption; creating encrypted images; creating, resizing or deleting
    partitions. A mistake there can destroy a whole image, and starting the
    virtual machine is safer.

## Decisions

| Decision | Why |
|---|---|
| Own ext, Btrfs, NTFS, XFS and SquashFS readers, no crates | The `ext4-view` crate lacked `inline_data`, `meta_bg`, `casefold`, `bigalloc`, encryption, xattrs and special files, and lcmd could not ship changes to it. Own readers also share one set of bounds for hostile input. |
| Only the top image of a chain is written; an image that another one names as its parent is refused | A changed parent silently corrupts every child. |
| No size check for a QCOW2 backing file | The specification says an overlay reads zeros past the end of a shorter backing file. |
| QCOW2 images with an external data file are read-only | Nothing in the image confirms that the file it names belongs to it. |
| Dirty QCOW2 images get their refcounts rebuilt before the first write, up to 4 Mi clusters | The counts are kept in memory (32 bits per cluster); larger images stay read-only with the reason. |
| Legacy AES QCOW2 images are never written | QEMU no longer writes them. |
| A VDI is written only when a `.vbox` lists it as unencrypted or its blocks show a partition table or a known volume | An encrypted VDI does not say so itself: without its `.vbox`, plain text could land in it. |
| Suspended BitLocker volumes (clear key) and unfinished conversions are read-only | What is written would stay unencrypted when BitLocker resumes. |
| Special files are listed, never created; only `user.*` attributes are restored | An image is untrusted: no devices, no `security.*`, `system.*` or `trusted.*`. |
| The log of an XFS volume is not replayed; the volume opens as its blocks are, with a note | Replaying it needs every log item type of every kernel version, and a wrong replay shows wrong data. Entries that do not fit together are left out only there: a snapshot of a running virtual machine should still open. |
| The backup superblocks of XFS are not used | As with the other file systems: a damaged primary one is damage, and `xfs_repair` restores it. |
| Btrfs extent tree v2 and the RAID stripe tree are refused | Neither format is final (below). |

**Btrfs experimental formats.** Checked on 2026-12-12 with btrfs-progs 6.14 and
Linux 7.3: `mkfs.btrfs -O list-all` lists neither feature, the stripe tree is
built only with the experimental options (and changed its format in 6.9.1), and
`/sys/fs/btrfs/features` has neither. The reader refuses incompatible bits 13
and 14 by name (test `experimental_formats_are_refused_by_name`). Reopen this
when a default build of btrfs-progs lists a feature in `mkfs.btrfs -O list-all`
and the kernel exposes it without `CONFIG_BTRFS_EXPERIMENTAL`.

## Read limits

Limits that the other documents do not give:

- QCOW2: at most 4 MiB of L2 tables are kept in memory (at least one table).
- QCOW2 snapshot table: at most 4096 snapshots, 64 MiB of table and 1 KiB of
  extra data per entry.
- VHDX log: replayed in memory when the image was not closed cleanly. An entry
  counts only if its signatures, the sequence number in every descriptor and
  data sector and the CRC-32C over the whole entry match; a torn entry ends the
  sequence before it.

## Specifications and reference readers

Where there is no public specification, the behaviour of the named open-source
reader is the reference. Read it to learn the format, never copy its code.

| Part | Reference |
|---|---|
| QCOW2: backing and data files, snapshots, refcounts | QEMU `docs/interop/qcow2.txt` |
| VHD, differencing included | Microsoft, "Virtual Hard Disk Image Format Specification" 1.0 |
| VHDX, parent locator, log | [MS-VHDX]: 2.2.4 (block states), 2.3 (log), 2.6.2.6 (parent locator) |
| VDI | VirtualBox `VDICore.h`; the machine's `.vbox` for parents and key stores |
| VMDK, delta links | VMware, "Virtual Disk Format 5.0" |
| VMDK of ESXi (seSparse, vmfsSparse) | no specification: QEMU `block/vmdk.c` |
| LVM2 label, metadata, segments | `lvm2` sources (`lib/format_text/`, `lib/raid/`, `lib/thin/`, `lib/snapshot/`), `lvm.conf(5)` |
| RAID, thin and snapshot volumes | kernel `Documentation/admin-guide/device-mapper/`; `thin-provisioning-tools` |
| ext2/3/4 and its journal | kernel `Documentation/filesystems/ext4/`, `fs/jbd2/` |
| ext encrypted folders | kernel `Documentation/filesystems/fscrypt.rst`; the `fscrypt` tool's metadata |
| XFS | "XFS Algorithms & Data Structures", 3rd edition (kernel.org) |
| NTFS LZNT1 and XPRESS | [MS-XCA] (LZNT1: 2.5) |
| NTFS LZX (WOF) | the LZX format as used by WIM: wimlib's documentation |
| NTFS `$LogFile` | no specification: ntfs-3g `ntfsrecover` |
| NTFS deduplication | no specification: worked out from a Windows Server 2025 volume, documented in `vdisk/ntfs/dedup/mod.rs` |
| NTFS EFS | ntfs-3g `ntfsdecrypt` |

## Rules for changes

They add to the general rules in [CONTRIBUTING.md](../CONTRIBUTING.md).

- **Hostile input:** checked arithmetic on every offset, length and count; no
  allocation by a declared size without a bound; the cancel token in long
  loops; an error or a `Refusal`, never a panic. Every parser has corruption
  property tests.
- **Refusals** go through `vdisk/diagnosis.rs`, naming the variant and the raw
  values, so the details page and "Copy details" explain them.
- **Writes** keep the order of `vdisk/append.rs`: new data is durable before a
  table refers to it. A new writable variant has a test that interrupts the
  write at every step and is checked by the format's own tool.
- A variant that no tool in the container can make is built by
  `tests/support/vdisk_builder.rs` from the specification, cross-checked with a
  tool that reads it, and reported as unverified against the real product.

## Tools for fixtures

The dev container has `qemu-img` and `qemu-io`, `mkfs.*` and `fsck.*` for ext,
FAT, exFAT and Btrfs, `debugfs`, ntfs-3g (`ntfscat`, `ntfsrecover`,
`ntfsdecrypt`), `cryptsetup`, `dislocker-file`, python3-cryptography, `lvm2`
(`pvck`), `thin-provisioning-tools`, `squashfs-tools` (`mksquashfs`,
`unsquashfs`), `xfsprogs` (`mkfs.xfs`, which fills a volume from a protofile,
`xfs_db`, `xfs_repair`, `xfs_logprint`) and `attr`. It cannot mount or use the
device mapper, so real LVM volumes and images made by Hyper-V, VirtualBox,
ESXi or Windows come from VMs. The fixtures and how each is made are in
`crates/lcmd-formats/tests/fixtures/vdisk/README.md`.
