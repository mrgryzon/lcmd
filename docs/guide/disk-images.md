# Disk images

lcmd opens disc images, floppy images and virtual hard disks like folders. You
can view, copy out, unpack and test their files. FAT and exFAT volumes can also
be changed. lcmd reads images itself: no mounting and no outside program is
needed (except 7-Zip for UDF-only discs).

- [ISO images](#iso-images-read-only) and [CUE/BIN CD images](#cuebin-cd-images-read-only)
- [Floppy disk images](#floppy-disk-images)
- [Virtual disk images](#virtual-disk-images):
  [formats](#image-formats), [file systems](#file-systems),
  [encrypted volumes](#encrypted-volumes), [changing an image](#changing-an-image),
  [limits](#limits-and-safety)

General behaviour (opening with Enter, links, limits, names) is described in
[Archives](archives.md).

## ISO images (read-only)

ISO 9660 disc images open like folders. They are recognised by their content,
whatever the name, so hybrid USB images and `.img` files work too (Enter opens
an `.img` only if it is one). An `.iso` without the signature says "not an ISO
9660 disc image". Writing is refused with "Disc images are read-only".

- Names come from Rock Ridge (long Linux names) if present, else Joliet (long
  Unicode names), else plain ISO 9660 names without `;1` and a trailing dot.
  The panel shows the volume label.
- Rock Ridge also gives owners, permissions (shown; Unpack applies them without
  set-ID bits and with your umask, F5 does not), times and symbolic links.
  Device files are left out. Files over 4 GiB in several extents are read as
  one. zisofs-compressed files are listed but cannot be read.
- **UDF** (DVD, Blu-ray): most discs also carry an ISO 9660 tree, which is what
  you see. UDF-only discs need 7-Zip; otherwise the panel says "UDF images need
  7-Zip installed".
- Some discs, such as Windows installation images, have only a placeholder
  (`README.TXT`) in the ISO 9660 tree and the real files in UDF. lcmd opens the
  UDF tree through 7-Zip. This needs a local file: on a network place or inside
  an archive, copy or unpack the image first. The ISO tree counts as a
  placeholder only if it has no folders, at most 4 files, and at most 64 KiB
  (and under 1/16 of the image) in them.

## CUE/BIN CD images (read-only)

Press **Enter** on a `.cue` sheet to open the CD with its track files. **F3** on
it still shows the text of the sheet.

| Disc | What you see |
|---|---|
| One data track (most CD-ROMs) | Its files at the top, like an ISO |
| Several tracks | Data tracks as `Track 01` folders, audio as `Track 02.wav` |

The WAV files (16-bit stereo, 44.1 kHz) are made for you, so you can copy and
play them; a track's pregap is left out. The sheet's `TITLE` is the volume
label; track titles and performers appear as comments.

**Sheets** may use `BINARY`, `MOTOROLA` and `WAVE` files (16-bit stereo,
44.1 kHz), one per track or one for all, in modes `AUDIO`, `CDG`,
`MODE1/2048`, `MODE1/2352`, `MODE2/2048`, `MODE2/2336`, `MODE2/2352` (also
PlayStation discs) and `CDI/…`. Text may be UTF-8, UTF-16 with a byte order
mark, or Windows-1252. Sheets that use MP3, FLAC or other compressed audio are
refused.

**Track files** must lie next to the sheet. A name with a folder is refused
("the cue sheet refers to a file outside its folder"). Letter case does not
matter, and if a sheet's only file is missing, the `.bin` named like the sheet
is used. A missing file says "the track file … of the cue sheet was not found".
A `.cue` inside an archive must be unpacked first.

**A `.bin` without a sheet** opens with Enter if it starts like a CD (Mode 1 or
2, 2352-byte sectors) and holds an ISO 9660 file system. Other `.bin` files are
left alone.

**Limits:** data tracks must be ISO 9660 (for UDF in a BIN file, convert it to
ISO first). Mode 2 Form 2 (Video CD) is not supported. Later sessions of
multi-session discs (CD-Extra) are not found. A sheet may be at most 1 MiB with
99 tracks, and every track must lie inside its file.

## Floppy disk images

### Create one

**Files > New disk image…** (also in the menu of a panel's empty space and the
command palette; no shortcut by default) creates an empty FAT12 image in the
active panel's folder: 360 KB, 720 KB, 1.2 MB, 1.44 MB (default) or 2.88 MB,
not bootable, with an optional label (up to 11 ASCII characters, stored in
upper case). The name is `floppy.img` (then `floppy (2).img`, and so on) unless
you type one; `.img` is added to a name without a floppy ending. An existing
file is never overwritten. **Enter** opens the image, **F5** copies into it. It
works where New file does (local folders, administrator mode, writable network
places), and Undo takes it back likewise. An image on a network place is
read-only inside: copy it to a local folder to fill it.

### Open one

Images of FAT floppies (`.img`, `.ima`, `.flp`, `.vfd`, `.dsk`: 360 KB to
2.88 MB, including 1.68 MB DMF) and of FAT16 or FAT32 volumes without a
partition table open like folders. They are recognised by content, not name.
Old DOS 1.x floppies (160 to 360 KB) are recognised only with a floppy ending.

- Long names are used; a damaged one falls back to the 8.3 name. Deleted
  files are skipped. The panel shows the volume label.
- Read-only, hidden, system and archive attributes show in the properties
  (hidden files are hidden). Times are local, to 2 seconds. Unpack keeps
  read-only files read-only and restores modification and access times (and
  creation times on Windows).

### Change one

Images work like folders: copy in (F5, drag and drop, paste), **F7** new
folder, **Shift+F4** new file, **F2** or **Shift+F6** rename, **F6** move
within the image, **F8** delete (permanently: an image has no trash). The panel
shows the free space.

- Names follow the FAT rules: no `" * / : < > ? \ |`, no trailing dot or space,
  no device names such as `CON`. Files must be smaller than 4 GiB. Copies keep
  the modification time (unless the copy options drop times).
- A cancelled or failed copy leaves the image, and a file it would replace, as
  they were. A file that does not fit is refused before anything is written.
  If lcmd stops in the middle, the volume stays valid; at worst some space is
  lost, which `fsck.fat` reclaims. One operation at a time changes an image.
- An image stays read-only, with the reason in the tooltip of greyed commands,
  if it is a read-only file, sits on a read-only mount or inside an archive, or
  its file system is not safe to change (not cleanly unmounted, differing FAT
  copies, shared or broken cluster chains): "The file system needs checking;
  run fsck.fat on the image".

## Virtual disk images

Press **Enter** on a disk image. Its folders are read only when you enter them,
so large images open at once. Images are recognised by content, not name. A
disk with a partition table shows one folder per partition, such as
"Partition 1 – FAT32 – 512 MiB" or "EFI system partition – FAT32 – 100 MiB"
(the GPT name). Properties show type, file system, start and size. A disk
without a partition table shows its file system at once.

### Image formats

| Format | Read | Change FAT and exFAT volumes |
|---|---|---|
| Raw (`.img`, `.raw`, any name) with a partition table, split raw | yes | yes |
| Bare volume images (SD card or USB dumps, `mkfs.ext4 file.img`) | yes | FAT and exFAT |
| VHD (`.vhd`: fixed, dynamic, differencing) | yes | yes |
| VHDX (`.vhdx`: fixed, dynamic, differencing) | yes | yes |
| VDI (`.vdi`: fixed, dynamic, snapshots, undo) | yes | yes (see [encryption](#encrypted-volumes)) |
| VMDK (`.vmdk`: monolithicSparse, streamOptimized, monolithicFlat, twoGbMaxExtent Sparse/Flat, vmfs, delta images) | yes | yes |
| VMDK snapshots of ESXi (seSparse, vmfsSparse) | yes | no |
| QCOW2 (`.qcow2`, `.qcow`: versions 2 and 3, overlays, internal snapshots) | yes | yes, not with external data file or legacy AES |

Partition tables: MBR (with logical partitions) and GPT (with its backup header
and hybrid MBR).

**Split raw images** are `name.001`, `name.002`, … (or from `name.000`), as
`split -d -a 3` or Total Commander write them. Open the first part; the others
must lie next to it. Parts follow without a gap, all but the last have the same
size, there are at most 1000, and each is a regular file (not a link). A later
part says which is the first one. Inside an archive only the first part is
seen.

### Snapshots and differencing images

A VHDX image that was not closed cleanly is read in the state its log
describes.

A child image is read through its parents. Open the newest one to see the
newest state.

| Image | How the parent is found |
|---|---|
| VHD, VHDX | By the paths the child stores, or its file name next to it or one folder up; its ID must match |
| VDI | Through the machine's `.vbox` file next to it or one folder up, else by ID among the `.vdi` files there |
| VMDK | By the stored file name (next to it or one folder up); its content ID must match |
| QCOW2 | The backing file, relative to the overlay; it must have a disk image name (`.qcow2`, `.img`, `.raw`, …). Chains of up to 64 |

So for VirtualBox keep the whole machine folder (`VM.vbox`, `VM.vdi`,
`Snapshots/{…}.vdi`); a parent changed after the snapshot is noted in the image
details.

A parent inside another archive cannot be used. A missing, changed or looping
parent is refused with the paths tried: "The parent image … of this
differencing image was not found", or "Parent image changed after the
snapshot". For ESXi open the descriptor (`name-000001.vmdk`), not its data file
(`…-sesparse.vmdk`, `…-delta.vmdk`). A seSparse snapshot that ESXi did not
close cleanly is refused.

**QCOW2 internal snapshots** (`qemu-img snapshot -c`) appear in a folder
`Snapshots` at the top of the image (`Snapshots (2)` if that name is taken),
one folder per snapshot, named `name (date time)` in UTC, with `/ \ :` and
control characters replaced by `_` and the name cut to 120 characters. They are
read-only ("Snapshots of a disk image are read-only; change the files of its
current state instead"). A damaged snapshot table, or more than 4096 snapshots,
only stops the `Snapshots` folder from opening.

**Images that span files.** VMDK extents must be plain file names next to the
descriptor, and the image must be in a folder, not in an archive. A QCOW2
external data file must lie in the image's folder. Such QCOW2 images are
read-only.

### File systems

| File system | Read | Change |
|---|---|---|
| FAT12, FAT16, FAT32, exFAT | yes | yes |
| ext2, ext3, ext4 | yes | no |
| NTFS | yes | no |
| Btrfs | yes | no |
| XFS | yes | no |
| SquashFS 4.0 | yes | no |
| LVM2 physical volumes | yes | FAT and exFAT on linear and striped volumes |
| HFS+, swap, F2FS and others | named only | no |

Other systems show their name ("HFS+ partitions are not supported yet"); Unpack
of the whole image skips them.

**ext2/3/4.** Names, times, modes, owners, links, extended attributes and
POSIX ACLs. Metadata checksums are verified. An unclean volume's journal is
replayed in memory (up to 64 MiB of changes); an external journal is ignored,
with a note. Unsupported features (compression, journal devices, dirdata) are
named. Encrypted folders (the `fscrypt` tool, AES-256) ask for the passphrase
when entered (the login passphrase for a login protector on the same volume).
It is remembered until you forget passwords. If the key is not on the volume,
names stay encrypted and files cannot be read; other ciphers (Adiantum) and
hardware-wrapped keys are refused.

**NTFS.** Files, folders, hard links, symbolic links, junctions, WSL and NFS
links and special files, times and Windows attributes. The system files
(`$MFT`, …) and 8.3 names are not listed.

- *Compressed files* (NTFS compression and `compact /exe` / CompactOS) read
  decompressed.
- *Named streams* show in the properties; Unpack writes them on Windows and
  reports them as skipped elsewhere (`file.txt:Zone.Identifier`). At most 256
  per file.
- *Encrypted (EFS) files* need a certificate with its private key (`.pfx` or
  `.p12`, also of a recovery agent); lcmd asks on the first one and keeps it in
  memory only. Copy, Unpack and Test can skip such files.
- *Deduplicated files* (Windows Server) are read from the volume's chunk store;
  the layout is that of Windows Server 2025, others are untested.
- *Cloud files* that are online-only say "data not on this disk". WIMBoot files
  are not supported. Other reparse points are named in the properties.
- A volume not cleanly unmounted (crash, hibernation, fast startup) is shown
  with its log applied in memory; changes only held in a hibernated Windows are
  missing. If the log cannot be used, the preview says the latest changes may
  be missing.

**Btrfs.** The top-level subvolume is shown; subvolumes and snapshots are
folders where they are linked. Extended attributes show in Properties. Compressed files (zlib, LZO, zstd) read
normally. Data and metadata checksums are checked ("The data of … is damaged
(checksum mismatch at …)"). Volumes on several devices (all RAID profiles) are
read from partitions of the image and from files in its folder (local, at most
256). Devices with an older last commit are left out; a device found twice is
refused. Missing devices are read around where RAID allows; otherwise lcmd
says which device is needed. After an unclean unmount the changes in the log
tree are shown (a damaged one is ignored; the quick view says which). Extent
tree v2 and the RAID stripe tree are refused.

**XFS.** Versions 4 and 5. Extended attributes show in Properties. The journal is *not* replayed: after a crash or a
snapshot of a running machine the newest changes may be missing (the preview
says so; mount it in Linux once to see them). Files on a realtime device are
listed, but their data is not in the image. Volumes marked for repair and
unknown features are named.

**exFAT.** Names up to 255 characters. Volumes with two FATs (TexFAT) can be
changed too. A damaged boot region is read from its
backup; an unclean volume is read all the same.

**LVM2.** A volume group shows as "Partition 2 – LVM2 (vg0)" with a folder per
logical volume. Linear, striped, RAID, mirror and thin volumes and old-style
snapshots are read, also when a RAID leg is missing and the data is still
there. Other disks of the group in the same folder are used (read-only). Cache,
writecache, VDO and integrity volumes, and volumes with a missing disk, say why
they cannot open. LVM2 inside LUKS (as in Ubuntu's encrypted installs) opens
after the LUKS password; a LUKS volume inside a logical volume asks for its
own.

**SquashFS** partitions work like [SquashFS
images](archives.md#squashfs-images-snap-packages-and-appimages).

**Unpacking a Linux system.** Every name is listed, also with `\` or `:` (on
Windows these are not listed). Unpack applies permissions (without set-ID bits,
with your umask), times, `user.*` attributes (Linux) and links that stay inside
the destination. Links leading out and names the destination cannot hold are
skipped, and the job ends with "Unpack incomplete: 1 unsafe link left out
(localtime); 1 skipped (a:b)". Test reports the same. Device files, FIFOs and
sockets are never created.

### Encrypted volumes

Entering an encrypted partition or image asks for what it needs. A wrong
password asks again; Cancel leaves the folder. The key stays in memory until you
run **Forget archive passwords** or close lcmd. Files in unlocked volumes have
no thumbnails.

| Type | Type this | Notes |
|---|---|---|
| LUKS1, LUKS2 (partitions, `.img`/`.luks`) | The passphrase | Unlocking takes a second or two |
| BitLocker (Windows 7 and later, To Go) | Password or 48-digit recovery key (dashes optional) | Suspended volumes need nothing |
| Encrypted QCOW2 (LUKS or legacy AES) | The image password | Asked before partitions are listed |
| VDI encrypted by VirtualBox | The disk password | Needs the machine's `.vbox` file next to it or one folder up |

- **LUKS:** every keyslot with PBKDF2, Argon2i or Argon2id; AES-XTS and AES-CBC.
  LUKS2 volumes whose keyslots use another cipher or key size than the data (as
  after `cryptsetup reencrypt`) work like others.
  TPM2 and FIDO2 tokens are ignored (use a password). Detached headers,
  unfinished reencryption, integrity protection, other ciphers and key
  derivations that need too much time or memory are refused.
- **BitLocker:** AES-XTS and AES-CBC, 128 or 256 bits, with or without
  diffuser, also partly encrypted. Volumes that open only with a TPM, startup
  key or smart card, and Windows Vista volumes, say why and list their key
  protectors.
- **QCOW2:** legacy AES has no password check, so a password is taken as wrong
  if no partition table or file system appears. Legacy AES images are
  read-only. Compressed clusters in an encrypted image are refused.
- **VirtualBox:** copy the whole machine folder. Without the `.vbox` file lcmd
  cannot tell that the image is encrypted, and it shows no partitions. One
  password opens a whole snapshot chain.

**Unpack and Test** of a whole image ask for each encrypted volume they reach
(a password entered earlier is used without asking). **Skip this volume**
leaves one out and reports it as skipped; **Cancel** ends the job.

### Changing an image

FAT and exFAT volumes can be changed like a floppy image (same commands, rules
and safety checks), on a partition, a bare volume, a logical volume or in an
unlocked LUKS or BitLocker volume. Encryption is applied again as you write;
headers and metadata are never written. Deleting is permanent. A move between
two partitions copies and deletes. exFAT has no 4 GiB file limit.

**Before you change an image:**

- **Back it up.**
- **Shut down the virtual machine.** Do not change an image that is in use.
- An image that is the parent of another one is refused ("This image is the
  parent of …"): changing it would corrupt the child. Change the newest image of
  a chain; parents are never written.

lcmd writes so that stopping in the middle leaves at worst unused space in the
image (`qemu-img check -r leaks` reclaims it for QCOW2). Dynamic images grow as
needed. VHDX, VMDK and QCOW2 images are marked as changed, as their own tools
do; a VHDX or QCOW2 image that was not closed cleanly is repaired first.
QCOW2 snapshots keep their contents. A QCOW2 image whose refcount table would
exceed 8 MiB cannot grow ("The QCOW2 image cannot grow: its refcount table is
full"). A copy into an encrypted image asks for the password once.

**Read-only cases** (greyed-out commands show the reason):

- The partition list itself: you cannot create, rename or delete partitions.
- Other file systems ("This file system cannot be changed yet").
- Read-only image files and images inside archives.
- VMDK descriptors with read-only, inaccessible, `ZERO` or compressed extents,
  or extent files that are links, special files, the descriptor itself or used
  twice.
- QCOW2 images with a missing or damaged refcount table, with an external data
  file, with legacy AES, or not closed cleanly and larger than 256 GiB (at
  64 KiB clusters; 4 million clusters) or damaged (repair with
  `qemu-img check -r all`).
- BitLocker volumes that Windows is still encrypting, paused or suspended. A
  volume that Windows 8 or later was decrypting when it was removed is refused
  until Windows has finished.
- VDI images that may be encrypted: lcmd changes a VDI only if a `.vbox` file
  lists it as unencrypted, or its disk starts with a partition table or known
  file system (a snapshot follows its base). Else: "This VDI image may be
  encrypted by VirtualBox; to change it, open it in the folder of its virtual
  machine's .vbox file".
- exFAT volumes not cleanly unmounted, with media failures, another version,
  damaged structures or unknown entries ("run fsck.exfat on the image").
- FAT volumes that need checking (see [Change one](#change-one)).

### Limits and safety

An image is treated as untrusted input: every offset and length is checked, and
loops and overlapping partitions fail. A damaged image, or folders nested more
than 64 deep on a disc or floppy, say so. A floppy with an unsafe 8.3 name
(with `/`, `\`, `:` or control characters) does not open; other names are
[made safe](archives.md#names-and-links-in-archives). No file, and not all files
together, may be more than `max_compression_ratio` times the image (see
[Limits](archives.md#limits)).

Further limits:

- A partition that ends past the end of the disk is listed but not read.
- At most 128 partitions in an extended partition; GPT entry arrays up to 1 MiB.
- VMDK descriptors up to 1 MiB and 4096 extents.
- Block tables of at most 16 million entries; QCOW2 L1 table up to 32 MiB.
- VHDX images whose log is over 256 MiB, holds over 64 MiB of changes or is
  damaged cannot open: open them once in Hyper-V or run
  `qemu-img check -r all`.
- QCOW2 images marked corrupt are refused.

**Not supported:** other image formats, Linux MD RAID, Windows dynamic disks,
Apple and BSD partition tables, VMware raw device mappings and VMware-encrypted
VMDKs, Hyper-V VHD Sets.
