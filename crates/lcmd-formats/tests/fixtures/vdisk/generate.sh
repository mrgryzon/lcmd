#!/bin/sh
# Regenerates the disk image fixtures of this folder with real tools (all in
# the dev container): qemu-img, parted, mkfs.fat + mtools, and later
# mkfs.ext4 -d, mkntfs + libntfs-3g (ntfs_tree.py), mkfs.exfat, mkfs.btrfs --rootdir,
# cryptsetup (cryptsetup-bin: reencrypt --encrypt works on a file without root),
# dislocker-file (checks the BitLocker volumes of bitlocker_make.py),
# python3 with the cryptography module (vdi_crypt.py: VirtualBox encryption),
# pvck from lvm2 (checks the LVM2 physical volumes of lvm_make.py),
# thin_restore, thin_check and thin_dump (thin pool metadata of lvm_make.py),
# qemu-img (reads back the ESXi snapshot extents of vmdk_esx_make.py),
# mksquashfs and unsquashfs from squashfs-tools (SquashFS),
# mkfs.xfs, xfs_db, xfs_repair and xfs_logprint from xfsprogs 6.13 (XFS).
#
# Usage: generate.sh [FIXTURE...]   (default: all of them)
#
# Each fixture is a function `fixture_<name>` that builds `<name>` in $work
# and stores it compressed: `<name>.zst` (zstd -19). Keep fixtures tiny (a few
# KB compressed: small volumes, mostly empty space) and describe each in
# README.md. Images are not byte-for-byte reproducible (tools write times and
# UUIDs); tests must not depend on such fields.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export TZ=UTC MTOOLS_SKIP_CHECK=1 LC_ALL=C
# File times of the contents (2024-01-02 03:04:06 UTC; FAT keeps even seconds).
stamp=202401020304.06

need() {
    for tool; do
        command -v "$tool" >/dev/null 2>&1 || {
            echo "generate.sh: $tool is missing (use the dev container)" >&2
            exit 1
        }
    done
}

# Writes $work/$1 with the text $2 and the fixture time.
text_file() {
    printf '%s\n' "$2" >"$work/$1"
    touch -t "$stamp" "$work/$1"
}

store() {
    zstd -19 -q -f -o "$here/$1.zst" "$work/$1"
    echo "wrote $1.zst ($(wc -c <"$here/$1.zst") bytes)"
}

# A 4 MiB disk with an MBR and one FAT12 partition (1 MiB to the end), as a
# dynamic VHD made by qemu-img: README.TXT, Docs/Long file name.txt.
fixture_mbr_fat_vhd() {
    need truncate parted mkfs.fat mmd mcopy qemu-img zstd
    raw=$work/mbr-fat.raw
    truncate -s 4M "$raw"
    # Partition type 0x0E, FAT16 with LBA (parted knows no FAT12 type); the
    # volume is FAT12.
    parted -s "$raw" mklabel msdos mkpart primary fat16 1MiB 100% 2>/dev/null
    mkfs.fat -F 12 -n LCMD -i 1234ABCD --offset 2048 "$raw" 3072 >/dev/null
    text_file README.TXT "hello from mtools"
    text_file "Long file name.txt" "a long name, made by mcopy"
    mmd -i "$raw@@1M" ::/Docs
    mcopy -m -i "$raw@@1M" "$work/README.TXT" ::/README.TXT
    mcopy -m -i "$raw@@1M" "$work/Long file name.txt" "::/Docs/Long file name.txt"
    qemu-img convert -q -f raw -O vpc -o subformat=dynamic,force_size=on \
        "$raw" "$work/mbr-fat.vhd"
    store mbr-fat.vhd
}

# Writes $work/$1, a 4 MiB disk with a partition table $2 (msdos or gpt) and one
# FAT12 partition from 1 MiB to $3 with a volume of $4 KiB (label LCMD):
# README.TXT and Docs/Numbers.txt (about 70 KB: it spans several clusters of
# every image).
fat_disk() {
    raw=$work/$1
    truncate -s 4M "$raw"
    parted -s "$raw" mklabel "$2" mkpart primary fat16 1MiB "$3" 2>/dev/null
    mkfs.fat -F 12 -n LCMD -i 1234ABCD --offset 2048 "$raw" "$4" >/dev/null 2>&1
    text_file README.TXT "hello from qemu-img"
    seq -f "%05g ............................................................" \
        1 1100 >"$work/Numbers.txt"
    touch -t "$stamp" "$work/Numbers.txt"
    mmd -i "$raw@@1M" ::/Docs
    mcopy -m -i "$raw@@1M" "$work/README.TXT" ::/README.TXT
    mcopy -m -i "$raw@@1M" "$work/Numbers.txt" ::/Docs/Numbers.txt
}

# QCOW2 images made by qemu-img from one raw MBR disk (stored too, as the
# reference the tests compare with) and one raw GPT disk: versions 2 and 3,
# deflate and zstd compressed clusters, 512-byte clusters, extended L2
# entries, zero clusters (written with qemu-io over data), a differencing
# image and the header cluster of a LUKS-encrypted image.
fixture_qcow2() {
    need truncate parted mkfs.fat mmd mcopy qemu-img qemu-io zstd
    fat_disk qcow2-mbr.img msdos 100% 3072
    fat_disk qcow2-gpt.img gpt 3MiB 2048
    q() { qemu-img convert -q -f raw -O qcow2 "$@"; }
    q -o compat=0.10 "$work/qcow2-mbr.img" "$work/qcow2-v2.qcow2"
    q -o compat=1.1 "$work/qcow2-mbr.img" "$work/qcow2-v3.qcow2"
    q -c -o compression_type=zlib "$work/qcow2-mbr.img" "$work/qcow2-deflate.qcow2"
    q -c -o compression_type=zstd "$work/qcow2-mbr.img" "$work/qcow2-zstd.qcow2"
    q -o cluster_size=512 "$work/qcow2-mbr.img" "$work/qcow2-512.qcow2"
    q -o extended_l2=on,cluster_size=64k "$work/qcow2-mbr.img" \
        "$work/qcow2-subclusters.qcow2"
    q "$work/qcow2-gpt.img" "$work/qcow2-gpt.qcow2"
    # Data written over free space at 3 MiB, then zeroed: allocated clusters
    # with the zero flag (and zero clusters without data) that must read as
    # zeros like the raw disk.
    cp "$work/qcow2-v3.qcow2" "$work/qcow2-zero.qcow2"
    qemu-io -f qcow2 -c "write -q -P 0xAB 3M 256k" -c "write -q -z 3M 128k" \
        -c "write -q -z -u 3200k 128k" "$work/qcow2-zero.qcow2" >/dev/null
    (cd "$work" && qemu-img create -q -f qcow2 -b qcow2-v3.qcow2 -F qcow2 \
        qcow2-backing.qcow2)
    # The key material of a LUKS header is random: keep the header cluster.
    qemu-img create -q -f qcow2 --object secret,id=key,data=lcmd \
        -o encrypt.format=luks,encrypt.key-secret=key,encrypt.iter-time=10 \
        "$work/qcow2-luks.full" 4M
    head -c 65536 "$work/qcow2-luks.full" >"$work/qcow2-luks.qcow2"
    for name in qcow2-mbr.img qcow2-v2.qcow2 qcow2-v3.qcow2 \
        qcow2-deflate.qcow2 qcow2-zstd.qcow2 qcow2-512.qcow2 \
        qcow2-subclusters.qcow2 qcow2-gpt.qcow2 qcow2-zero.qcow2 \
        qcow2-backing.qcow2 qcow2-luks.qcow2; do
        store "$name"
    done
}

# The source disk of the VHDX and VMDK fixtures, in $work/gpt-fat.img (made
# once): 4 MiB, GPT, partition "data" (1 MiB to 3 MiB, basic data) with FAT12
# label `LCMD`: README.TXT, Docs/Long file name.txt and BIG.TXT (the numbers 1
# to 20000, one per line: data in many grains and blocks).
gpt_fat_source() {
    [ -e "$work/gpt-fat.img" ] && return
    need truncate parted mkfs.fat mmd mcopy seq zstd
    raw=$work/gpt-fat.img
    truncate -s 4M "$raw"
    parted -s "$raw" mklabel gpt mkpart data fat16 1MiB 3MiB 2>/dev/null
    mkfs.fat -F 12 -n LCMD -i 1234ABCD --offset 2048 "$raw" 2048 >/dev/null 2>&1
    text_file README.TXT "hello from mtools"
    text_file "Long file name.txt" "a long name, made by mcopy"
    seq 1 20000 >"$work/BIG.TXT"
    touch -t "$stamp" "$work/BIG.TXT"
    mmd -i "$raw@@1M" ::/Docs
    mcopy -m -i "$raw@@1M" "$work/README.TXT" ::/README.TXT
    mcopy -m -i "$raw@@1M" "$work/Long file name.txt" "::/Docs/Long file name.txt"
    mcopy -m -i "$raw@@1M" "$work/BIG.TXT" ::/BIG.TXT
}

# The raw source disk itself: the VHDX and VMDK fixtures must read back as it.
fixture_gpt_fat_img() {
    gpt_fat_source
    store gpt-fat.img
}

# Converts the source disk with `qemu-img convert -O $1 -o $2` to $work/$3.
convert_source() {
    gpt_fat_source
    need qemu-img
    qemu-img convert -q -f raw -O "$1" -o "$2" "$work/gpt-fat.img" "$work/$3"
}

fixture_gpt_fat_dynamic_vhdx() {
    convert_source vhdx subformat=dynamic gpt-fat-dynamic.vhdx
    store gpt-fat-dynamic.vhdx
}

fixture_gpt_fat_fixed_vhdx() {
    convert_source vhdx subformat=fixed gpt-fat-fixed.vhdx
    store gpt-fat-fixed.vhdx
}

fixture_gpt_fat_sparse_vmdk() {
    convert_source vmdk subformat=monolithicSparse gpt-fat-sparse.vmdk
    store gpt-fat-sparse.vmdk
}

fixture_gpt_fat_stream_vmdk() {
    convert_source vmdk subformat=streamOptimized gpt-fat-stream.vmdk
    store gpt-fat-stream.vmdk
}

# Flat VMDKs: only the descriptor is stored; the extent qemu-img writes next to
# it is a byte copy of the source disk (checked here), so the tests write
# gpt-fat.img under the extent's name.
flat_vmdk() {
    convert_source vmdk "subformat=$1" "$2.vmdk"
    cmp "$work/gpt-fat.img" "$work/$2-$3.vmdk"
    store "$2.vmdk"
}

fixture_gpt_fat_flat_vmdk() {
    flat_vmdk monolithicFlat gpt-fat-flat flat
}

fixture_gpt_fat_2gbflat_vmdk() {
    flat_vmdk twoGbMaxExtentFlat gpt-fat-2gbflat f001
}

# twoGbMaxExtentSparse: the descriptor and its one sparse extent.
fixture_gpt_fat_2gbsparse_vmdk() {
    convert_source vmdk subformat=twoGbMaxExtentSparse gpt-fat-2gbsparse.vmdk
    store gpt-fat-2gbsparse.vmdk
    store gpt-fat-2gbsparse-s001.vmdk
}

# A split raw image: the committed gpt-fat.img cut into 1 MiB parts by GNU
# split (gpt-fat-split.img.001 to .004); joined again they are gpt-fat.img.
fixture_gpt_fat_split_img() {
    need split zstd cmp
    zstd -d -q -f -o "$work/split-source.img" "$here/gpt-fat.img.zst"
    (cd "$work" && split -d -a 3 --numeric-suffixes=1 -b 1M split-source.img gpt-fat-split.img.)
    cat "$work"/gpt-fat-split.img.0* | cmp - "$work/split-source.img"
    for part in "$work"/gpt-fat-split.img.0*; do
        store "$(basename "$part")"
    done
}

# A delta (child) VMDK of gpt-fat-sparse.vmdk without grains of its own: it
# reads like its parent. (qemu-img cannot create differencing VHDX images; the
# unit tests build one.)
fixture_child_vmdk() {
    need qemu-img
    [ -e "$work/gpt-fat-sparse.vmdk" ] || fixture_gpt_fat_sparse_vmdk
    (cd "$work" && qemu-img create -q -f vmdk -b gpt-fat-sparse.vmdk -F vmdk child.vmdk)
    store child.vmdk
}

# A two-level chain of delta VMDKs over gpt-fat-sparse.vmdk (the committed one
# unless this run made it: its CID is the parentCID of the first child), with
# relative parent names and qemu-io writes (64 KiB grains): vmdk-chain-1.vmdk
# changes part of grain 0 (the rest is copied from the parent: the GPT) and
# writes grains after the partition; vmdk-chain-2.vmdk (zeroed_grain=on)
# changes grain 0 again, turns a grain of vmdk-chain-1.vmdk into a zero grain
# (it reads as zeros, not through) and changes part of another.
# vmdk-chain.sha256 holds the SHA-256 of `qemu-img convert -O raw` of each
# child: the tests compare with it.
fixture_vmdk_chain() {
    need zstd qemu-img qemu-io sha256sum
    [ -e "$work/gpt-fat-sparse.vmdk" ] ||
        zstd -d -q -f -o "$work/gpt-fat-sparse.vmdk" "$here/gpt-fat-sparse.vmdk.zst"
    (
        cd "$work"
        qemu-img create -q -f vmdk -b gpt-fat-sparse.vmdk -F vmdk vmdk-chain-1.vmdk
        qemu-io -f vmdk -c "write -q -P 0x11 32k 4k" -c "write -q -P 0x22 3M 64k" \
            -c "write -q -P 0x33 3200k 4k" vmdk-chain-1.vmdk >/dev/null
        qemu-img create -q -f vmdk -o zeroed_grain=on -b vmdk-chain-1.vmdk -F vmdk \
            vmdk-chain-2.vmdk
        qemu-io -f vmdk -c "write -q -P 0x44 36k 4k" -c "write -q -z 3M 64k" \
            -c "write -q -P 0x55 3204k 512" vmdk-chain-2.vmdk >/dev/null
        for name in vmdk-chain-1.vmdk vmdk-chain-2.vmdk; do
            qemu-img check -q "$name"
            qemu-img convert -q -O raw "$name" back.raw
            printf '%s  %s\n' "$(sha256sum <back.raw | cut -d' ' -f1)" "$name"
        done >"$here/vmdk-chain.sha256"
    )
    store vmdk-chain-1.vmdk
    store vmdk-chain-2.vmdk
}

# Writes the VMDK descriptor $work/$1: CID $2, parent CID $3, createType $4,
# parentFileNameHint $5 (none if empty) and one extent line $6, as ESXi writes
# them.
esx_descriptor() {
    {
        printf '# Disk DescriptorFile\nversion=1\nencoding="UTF-8"\nCID=%s\n' "$2"
        printf 'parentCID=%s\ncreateType="%s"\n' "$3" "$4"
        [ -z "$5" ] || printf 'parentFileNameHint="%s"\n' "$5"
        printf '\n# Extent description\n%s\n\n# The Disk Data Base\n#DDB\n\n' "$6"
        printf 'ddb.adapterType = "lsilogic"\nddb.virtualHWVersion = "14"\n'
    } >"$work/$1"
}

# An ESXi snapshot chain over gpt-fat.img (the committed one), written by
# vmdk_esx_make.py (no tool here writes these formats): esx-base.vmdk, a
# "vmfs" descriptor of the flat extent esx-base-flat.vmdk (gpt-fat.img: only
# the descriptor is stored, as for the flat VMDKs); esx-base-000001.vmdk, a
# vmfsSparse snapshot (COWD extent esx-base-000001-delta.vmdk, 512-byte
# grains) that writes grains after the partition and part of a sector of
# the FAT volume; esx-base-000002.vmdk, a seSparse snapshot of that
# (esx-base-000002-sesparse.vmdk, 4 KiB grains) that writes grains out of
# order, part of a grain (the rest copied from its parent), turns grains of
# the first snapshot into zero and unmapped grains (they read as zeros, not
# through) and leaves the rest unallocated. qemu-img reads each snapshot
# through its chain exactly as vmdk_esx_make.py expects (cmp);
# esx-chain.sha256 holds the SHA-256 of `qemu-img convert -O raw` of each.
fixture_vmdk_esx_chain() {
    need zstd qemu-img python3 sha256sum cmp
    zstd -d -q -f -o "$work/esx-base-flat.vmdk" "$here/gpt-fat.img.zst"
    esx_descriptor esx-base.vmdk 5e5b0a11 ffffffff vmfs "" \
        'RW 8192 VMFS "esx-base-flat.vmdk"'
    esx_descriptor esx-base-000001.vmdk 6c636d01 5e5b0a11 vmfsSparse esx-base.vmdk \
        'RW 8192 VMFSSPARSE "esx-base-000001-delta.vmdk"'
    esx_descriptor esx-base-000002.vmdk 6c636d02 6c636d01 seSparse esx-base-000001.vmdk \
        'RW 8192 SESPARSE "esx-base-000002-sesparse.vmdk"'
    (
        cd "$work"
        python3 -I "$here/vmdk_esx_make.py" vmfssparse esx-base-flat.vmdk \
            esx-base-000001-delta.vmdk esx-1.raw \
            write:3M:64K:0x22 write:2970000:100:0x11 write:3200K:4K:0x33
        python3 -I "$here/vmdk_esx_make.py" sesparse esx-1.raw \
            esx-base-000002-sesparse.vmdk esx-2.raw \
            write:3204K:512:0x55 write:36K:4K:0x44 zero:3M:32K unmap:3104K:8K \
            write:2960K:4K:0x66
        for level in 1 2; do
            name=esx-base-00000$level.vmdk
            qemu-img convert -q -O raw "$name" back.raw
            cmp back.raw "esx-$level.raw"
            printf '%s  %s\n' "$(sha256sum <back.raw | cut -d' ' -f1)" "$name"
        done >"$here/esx-chain.sha256"
    )
    for name in esx-base.vmdk esx-base-000001.vmdk esx-base-000001-delta.vmdk \
        esx-base-000002.vmdk esx-base-000002-sesparse.vmdk; do
        store "$name"
    done
}

# Writes the source tree of the ext fixtures to $work/ext-tree (fixed contents,
# modes and times; owned by whoever runs this): nested folders,
# a UTF-8 name, an empty file, a sparse file, a hidden file, a short symbolic
# link (stored in the inode) and a long one (stored in a block).
ext_tree() {
    tree=$work/ext-tree
    rm -rf "$tree"
    long=a-file-with-a-rather-long-name-so-that-links-to-it-need-a-block.txt
    mkdir -p "$tree/nested/deeper/deepest" "$tree/empty folder"
    printf 'hello from mkfs.ext4\n' >"$tree/readme.txt"
    printf 'deep\n' >"$tree/nested/deeper/deepest/file.txt"
    printf 'long\n' >"$tree/nested/deeper/deepest/$long"
    seq -f "%05g ............................................................" \
        1 1100 >"$tree/nested/numbers.txt"
    printf 'grüße\n' >"$tree/Grüße – ünïcödé.txt"
    printf 'hidden\n' >"$tree/.hidden"
    printf '#!/bin/sh\necho hi\n' >"$tree/script.sh"
    printf 'private\n' >"$tree/private.txt"
    : >"$tree/empty"
    # 1 MiB with data at both ends and a hole between.
    printf 'start' >"$tree/sparse.bin"
    truncate -s 1M "$tree/sparse.bin"
    printf 'end!' | dd of="$tree/sparse.bin" bs=1 seek=1048572 conv=notrunc 2>/dev/null
    chmod 0755 "$tree/script.sh"
    chmod 0600 "$tree/private.txt"
    ln -s nested/deeper/deepest/file.txt "$tree/link"
    ln -s "nested/deeper/deepest/$long" "$tree/long-link"
    find "$tree" -exec touch -h -d @1704164646 {} +
}

# Writes $work/$1, an ext volume of $2 KiB made by mkfs.$3 (options $4) from
# the tree $work/ext-tree.
ext_volume() {
    rm -f "$work/$1"
    # shellcheck disable=SC2086 # $4 holds several options
    E2FSPROGS_FAKE_TIME=1704164646 "mkfs.$3" -q -F -b 1024 -I 256 -L "$3 lcmd" \
        -U 12345678-1234-5678-1234-567812345678 -E root_owner=0:0 $4 \
        -d "$work/ext-tree" "$work/$1" "$2" >/dev/null
    # mkfs -d keeps whole seconds: give readme.txt its nanoseconds
    # (.123456789, shifted past the two epoch bits of the extra field).
    debugfs -w -R "sif /readme.txt mtime_extra 493827156" "$work/$1" >/dev/null 2>&1
}

# Copies the volume $work/$2 into the disk $work/$1 at $3 MiB.
put_volume() {
    dd if="$work/$2" of="$work/$1" bs=1M seek="$3" conv=notrunc status=none
}

# ext2, ext3 and ext4 volumes made by mkfs.ext* -d from one source tree
# (ext_tree): a 10 MiB raw disk with an MBR and ext2 (2 MiB), ext3 (3 MiB),
# ext4 (3 MiB) and ext4 with inline data (1 MiB, refused: the reader does not
# support it); a 4 MiB GPT disk as QCOW2 with an ext4 volume without a journal
# (1–3 MiB); a QCOW2 image of a bare ext4 volume (no partition table); and a
# 2 MiB raw disk whose ext2 volume holds a link out of the volume.
fixture_ext() {
    need truncate parted mkfs.ext2 mkfs.ext3 mkfs.ext4 debugfs qemu-img zstd
    ext_tree
    ext_volume ext2.vol 2048 ext2 ""
    ext_volume ext3.vol 3072 ext3 ""
    ext_volume ext4.vol 3072 ext4 ""
    ext_volume inline.vol 1024 ext4 "-O inline_data,^has_journal"
    raw=$work/ext-mbr.img
    truncate -s 10M "$raw"
    parted -s "$raw" mklabel msdos mkpart primary ext2 1MiB 3MiB \
        mkpart primary ext2 3MiB 6MiB mkpart primary ext2 6MiB 9MiB \
        mkpart primary ext2 9MiB 100% 2>/dev/null
    put_volume ext-mbr.img ext2.vol 1
    put_volume ext-mbr.img ext3.vol 3
    put_volume ext-mbr.img ext4.vol 6
    put_volume ext-mbr.img inline.vol 9
    ext_volume plain.vol 2048 ext4 "-O ^has_journal"
    gpt=$work/ext4-gpt.raw
    truncate -s 4M "$gpt"
    parted -s "$gpt" mklabel gpt mkpart linux ext4 1MiB 3MiB 2>/dev/null
    put_volume ext4-gpt.raw plain.vol 1
    qemu-img convert -q -f raw -O qcow2 "$gpt" "$work/ext4-gpt.qcow2"
    qemu-img convert -q -f raw -O qcow2 "$work/plain.vol" "$work/ext4-bare.qcow2"
    # A link that leaves the volume (and the folder it is unpacked to).
    rm -rf "$work/ext-tree"
    mkdir -p "$work/ext-tree"
    printf 'ok\n' >"$work/ext-tree/ok.txt"
    ln -s ../../outside "$work/ext-tree/escape"
    ext_volume escape.vol 1024 ext2 ""
    escape=$work/ext-escape.img
    truncate -s 2M "$escape"
    parted -s "$escape" mklabel msdos mkpart primary ext2 1MiB 100% 2>/dev/null
    put_volume ext-escape.img escape.vol 1
    for name in ext-mbr.img ext4-gpt.qcow2 ext4-bare.qcow2 ext-escape.img; do
        store "$name"
        ext_listing_of "$name"
    done
}

# A bare ext4 volume as QCOW2 laid out like a system root, with the names and
# links a real root has that archives may not hold: systemd unit names with a
# backslash (`\x2d`), a name with a colon (at the root, where it would be a
# drive prefix on Windows), an absolute link (/etc/localtime) and a link out of
# the volume; and a relative link that stays inside.
fixture_ext_root() {
    need mkfs.ext4 debugfs qemu-img zstd
    tree=$work/ext-tree
    rm -rf "$tree"
    units="$tree/etc/systemd/system"
    mkdir -p "$units/sys-subsystem-net-devices-wg\\x2d0.device.wants" \
        "$tree/usr/share/zoneinfo" "$tree/home/user"
    printf 'lcmd\n' >"$tree/etc/hostname"
    printf 'TZif2 (not real)\n' >"$tree/usr/share/zoneinfo/UTC"
    printf '[Swap]\nWhat=/dev/disk/by-uuid/1234\n' >"$units/dev-disk-by\\x2duuid-1234.swap"
    printf '[Unit]\n' >"$units/sys-subsystem-net-devices-wg\\x2d0.device.wants/a.service"
    printf 'colon\n' >"$tree/a:b.txt"
    ln -s /usr/share/zoneinfo/UTC "$tree/etc/localtime"
    ln -s ../../../outside "$tree/home/user/escape"
    ln -s ../../etc/hostname "$tree/home/user/hostname"
    find "$tree" -exec touch -h -d @1704164646 {} +
    ext_volume root.vol 1024 ext4 "-O ^has_journal"
    qemu-img convert -q -f raw -O qcow2 "$work/root.vol" "$work/ext-root.qcow2"
    store ext-root.qcow2
    ext_listing_of ext-root.qcow2
}

# A bare 1 MiB ext4 volume as QCOW2 with special files besides a file and a
# folder: a FIFO and a socket (made in the source tree), a character device
# (1:3) and a block device (8:1) (made by debugfs: mknod needs root). Every
# entry has the modification time 2024-01-02 03:04:06 UTC and the access time
# 2024-01-03 03:04:06 UTC.
fixture_ext_special() {
    need mkfs.ext4 debugfs mkfifo python3 qemu-img zstd
    tree=$work/ext-tree
    rm -rf "$tree"
    mkdir -p "$tree/folder"
    printf 'hello from mkfs.ext4\n' >"$tree/readme.txt"
    printf 'inside\n' >"$tree/folder/inner.txt"
    mkfifo "$tree/pipe"
    python3 -I -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' \
        "$tree/socket"
    find "$tree" -exec touch -h -m -d @1704164646 {} +
    find "$tree" -exec touch -h -a -d @1704251046 {} +
    ext_volume special.vol 1024 ext4 "-O ^has_journal"
    debugfs -w -f - "$work/special.vol" >/dev/null 2>&1 <<'EOF'
cd /
mknod null c 1 3
mknod disk b 8 1
sif /null mode 020666
sif /disk mode 060660
sif /null mtime @1704164646
sif /disk mtime @1704164646
sif /null atime @1704251046
sif /disk atime @1704251046
sif /null crtime @1704164646
sif /disk crtime @1704164646
EOF
    qemu-img convert -q -f raw -O qcow2 "$work/special.vol" "$work/ext-special.qcow2"
    store ext-special.qcow2
    ext_listing_of ext-special.qcow2
}

# An ext4 volume with folders encrypted as fscrypt encrypts them (the dev
# container cannot mount, so fscrypt_make.py encrypts them in place after
# mkfs.ext4 -d, with the fscrypt tool's metadata in /.fscrypt), in a 4 MiB
# GPT disk (partition 1, 1-3 MiB): v1 (custom passphrase protector), v2,
# lblk64 (IV_INO_LBLK_64, login protector), lblk32 (IV_INO_LBLK_32),
# adiantum (refused: Adiantum) and nokey (no metadata: no-key names). Each
# holds readme.txt, a long name, nested/deep.txt and a link to readme.txt;
# the first four also a 16-byte name and big.bin (2100 bytes: three
# blocks, the last partly used). e2fsck checks the result.
fixture_ext_fscrypt() {
    need mkfs.ext4 e2fsck parted python3 truncate zstd
    tree=$work/ext-tree
    rm -rf "$tree"
    mkdir -p "$tree"
    printf 'not encrypted\n' >"$tree/plain.txt"
    for folder in v1 v2 lblk64 lblk32 adiantum nokey; do
        mkdir -p "$tree/$folder/nested"
        printf 'secret %s\n' "$folder" >"$tree/$folder/readme.txt"
        printf 'long\n' >"$tree/$folder/a-long-name-that-takes-several-aes-blocks-when-encrypted.txt"
        printf 'deep\n' >"$tree/$folder/nested/deep.txt"
        ln -s readme.txt "$tree/$folder/link"
    done
    for folder in v1 v2 lblk64 lblk32; do
        printf 'sixteen\n' >"$tree/$folder/exactly-16-bytes"
        python3 -I -c 'import sys; sys.stdout.buffer.write(bytes(i * 7 % 251 for i in range(2100)))' \
            >"$tree/$folder/big.bin"
    done
    python3 -I "$here/fscrypt_make.py" metadata "$tree"
    find "$tree" -exec touch -h -d @1704164646 {} +
    rm -f "$work/fscrypt.vol"
    E2FSPROGS_FAKE_TIME=1704164646 mkfs.ext4 -q -F -b 1024 -I 256 -L fscrypt \
        -U 12345678-1234-5678-1234-567812345678 -E root_owner=0:0 \
        -O encrypt,stable_inodes,^metadata_csum,^has_journal \
        -d "$tree" "$work/fscrypt.vol" 2048 >/dev/null
    python3 -I "$here/fscrypt_make.py" encrypt "$work/fscrypt.vol"
    e2fsck -fn "$work/fscrypt.vol" >/dev/null || {
        echo "generate.sh: e2fsck finds errors in the encrypted volume" >&2
        exit 1
    }
    disk=$work/ext-fscrypt.img
    truncate -s 4M "$disk"
    parted -s "$disk" mklabel gpt mkpart linux ext4 1MiB 3MiB 2>/dev/null
    put_volume ext-fscrypt.img fscrypt.vol 1
    store ext-fscrypt.img
}

# Writes $here/$1.listing.zst: every ext volume of the stored fixture $1 as
# e2fsprogs lists it (ext_listing.py: debugfs ls -p, stat, rdump, ea_get),
# after replaying each journal with e2fsck when $2 is --replay. The tests
# compare lcmd's reader with it, so they need none of these tools.
ext_listing_of() {
    zstd -d -q -f -o "$work/listing.in" "$here/$1.zst"
    case $1 in
    *.qcow2) qemu-img convert -q -f qcow2 -O raw "$work/listing.in" "$work/listing.raw" ;;
    *) mv "$work/listing.in" "$work/listing.raw" ;;
    esac
    # shellcheck disable=SC2086 # $2 is an optional flag
    python3 -I "$here/ext_listing.py" ${2:-} "$work/listing.raw" >"$work/$1.listing"
    rm -f "${work:?}/listing.in" "${work:?}/listing.raw"
    echo "listed $1: $(wc -l <"$work/$1.listing") lines"
    store "$1.listing"
}

# A bare ext2 volume whose names meet on a file system that ignores case: two
# files, two folders, and a file against a folder.
fixture_ext_case() {
    need mkfs.ext2 debugfs zstd
    rm -rf "$work/ext-tree"
    mkdir -p "$work/ext-tree/Dir" "$work/ext-tree/dir" "$work/ext-tree/B"
    printf 'lower' >"$work/ext-tree/a.txt"
    printf 'UPPER!' >"$work/ext-tree/A.txt"
    printf 'x' >"$work/ext-tree/Dir/x"
    printf 'y' >"$work/ext-tree/dir/y"
    printf 'file b' >"$work/ext-tree/b"
    printf 'z' >"$work/ext-tree/B/z"
    ext_volume ext-case.img 256 ext2 ""
    store ext-case.img
}

# The listings of the stored ext fixtures, without making them again.
fixture_ext_listings() {
    need zstd qemu-img python3 debugfs e2fsck
    for name in ext-mbr.img ext4-gpt.qcow2 ext4-bare.qcow2 ext-escape.img ext-root.qcow2 \
        ext-special.qcow2 ext-features.img; do
        ext_listing_of "$name"
    done
    ext_listing_of ext-journal.img --replay
}

# Writes the raw GPT disk $work/$1 holding the volumes named by the other
# arguments, each `VOLUME:NAME` (the file $work/VOLUME.vol, a whole number of
# MiB, as the partition NAME), from 1 MiB on, one after the other.
gpt_disk() {
    disk=${work:?}/$1
    shift
    total=1
    for spec; do
        size=$(wc -c <"$work/${spec%%:*}.vol")
        total=$((total + size / 1048576))
    done
    rm -f "$disk"
    truncate -s "$((total + 1))M" "$disk"
    parted -s "$disk" mklabel gpt
    start=1
    for spec; do
        volume=${spec%%:*}
        size=$(($(wc -c <"$work/$volume.vol") / 1048576))
        parted -s "$disk" mkpart "${spec#*:}" "${start}MiB" "$((start + size))MiB"
        dd if="$work/$volume.vol" of="$disk" bs=1M seek="$start" conv=notrunc status=none
        start=$((start + size))
    done
}

# Writes $work/$1.vol, an ext4 volume labelled $1 of $2 KiB made by mkfs.ext4
# (options $3) from $work/ext-tree (its files modified 2024-01-02 03:04:06).
feature_volume() {
    find "$work/ext-tree" -exec touch -h -d @1704164646 {} +
    # shellcheck disable=SC2086 # $3 holds several options
    E2FSPROGS_FAKE_TIME=1704164646 mkfs.ext4 -q -F -L "$1" \
        -U 12345678-1234-5678-1234-567812345678 -E root_owner=0:0 $3 \
        -d "$work/ext-tree" "$work/$1.vol" "$2" >/dev/null
}

# A small source tree in $work/ext-tree: readme.txt, folder/inner.txt and
# folder/numbers.txt (1100 lines, several blocks).
small_tree() {
    tree=${work:?}/ext-tree
    rm -rf "$tree"
    mkdir -p "$tree/folder"
    printf 'hello from mkfs.ext4\n' >"$tree/readme.txt"
    printf 'inside\n' >"$tree/folder/inner.txt"
    seq -f "%05g ............................................................" \
        1 1100 >"$tree/folder/numbers.txt"
}

# ext volumes with the features mkfs.ext4 enables only by option, each a
# partition of one raw GPT disk named by what it shows (see README.md):
# meta_bg (32 groups of 256 blocks, two meta groups), bigalloc (16 KiB
# clusters), casefold (a folder with the casefold flag, names in mixed case),
# ea_inode with xattrs and POSIX ACLs (setfattr/setfacl on the source tree;
# a 3000-byte value in its own inode), block maps (no extents: a 4 MiB hole
# over whole indirect blocks, a file through the double indirect block, one
# past 64 MiB through the triple indirect block), large_dir (an htree folder
# of 600 hard links with long names, indexed by e2fsck -D: root, inner nodes
# and leaves), mmp + verity + sparse_super2 (a file with the verity flag,
# read as stored), 4 KiB blocks (an attribute block, a symbolic link of 233
# bytes in a block), inline data (an inline file and link in system.data, a
# folder whose entries go on in system.data: crafted with debugfs, as
# e2fsprogs moves growing inline folders to a block), and revision 0 (no
# features at all, no file types in folders).
fixture_ext_features() {
    need truncate parted mkfs.ext2 mkfs.ext4 debugfs e2fsck setfattr setfacl python3 zstd
    tree=${work:?}/ext-tree
    small_tree
    feature_volume meta_bg 8192 "-b 1024 -g 256 -N 512 -O meta_bg,^resize_inode,^has_journal"
    feature_volume bigalloc 4096 "-b 1024 -C 16384 -O bigalloc,^has_journal"
    feature_volume casefold 1024 "-b 1024 -O casefold,^has_journal"
    printf 'folded\n' >"$work/folded.txt"
    debugfs -w -f - "$work/casefold.vol" >/dev/null 2>&1 <<EOF
mkdir Folded
sif /Folded flags 0x40080000
cd /Folded
write $work/folded.txt "Mixed Case.TXT"
write $work/folded.txt "ÄÖÜ Lower.txt"
EOF
    small_tree
    printf 'with attributes\n' >"$tree/attrs.txt"
    setfattr -n user.comment -v "hello from setfattr" "$tree/attrs.txt"
    setfattr -n user.big -v "$(python3 -c "print('x' * 3000, end='')")" "$tree/attrs.txt"
    setfacl -m u:1234:r,g:2345:rw "$tree/readme.txt"
    feature_volume ea_inode 2048 "-b 1024 -O ea_inode,^has_journal"
    # mke2fs 1.47 leaves i_blocks of a file with a value in an EA inode short
    # (the value's blocks are charged to it): e2fsck corrects it.
    e2fsck -fy "$work/ea_inode.vol" >/dev/null 2>&1 || true
    rm -rf "$tree"
    mkdir -p "$tree"
    printf 'start' >"$tree/holes.bin"
    truncate -s 4M "$tree/holes.bin"
    printf 'after the hole\n' >>"$tree/holes.bin"
    seq -f "%07g ..........................................................." \
        1 5000 >"$tree/double.txt"
    truncate -s 65M "$tree/far.bin"
    printf 'past 64 MiB\n' >>"$tree/far.bin"
    feature_volume blockmap 2048 "-b 1024 -O ^extent,^64bit,^flex_bg,^has_journal"
    rm -rf "$tree"
    mkdir -p "$tree/many"
    printf 'one inode, many names\n' >"$tree/target.txt"
    for number in $(seq -w 1 600); do
        ln "$tree/target.txt" "$tree/many/$(printf 'entry-%s-%0200d' "$number" 0)"
    done
    feature_volume large_dir 1024 "-b 1024 -O large_dir,^has_journal"
    e2fsck -fyD "$work/large_dir.vol" >/dev/null 2>&1 || true
    small_tree
    feature_volume misc 4096 "-b 1024 -O mmp,verity,sparse_super2,^has_journal -E num_backup_sb=1"
    debugfs -w -R "sif /readme.txt flags 0x180000" "$work/misc.vol" >/dev/null 2>&1
    small_tree
    printf 'in an attribute block\n' >"$tree/block-attrs.txt"
    setfattr -n user.long -v "$(python3 -c "print('v' * 600, end='')")" "$tree/block-attrs.txt"
    ln -s "$(python3 -c "print('folder/' * 32 + 'inner.txt', end='')")" "$tree/slow-link"
    feature_volume 4k 4096 "-b 4096 -O ^has_journal"
    rm -rf "$tree"
    mkdir -p "$tree/folder" "$tree/small"
    for number in 1 2 3; do
        printf '%s\n' "$number" >"$tree/folder/f$number.txt"
    done
    printf 'tiny\n' >"$tree/small/tiny.txt"
    python3 -c "print('y' * 150)" >"$tree/longer.txt"
    ln -s "$(python3 -c "print('t' * 100, end='')")" "$tree/inline-link"
    feature_volume inline 1024 "-b 1024 -I 512 -O inline_data,^has_journal"
    # An inline folder whose entries go on in system.data: f4.txt, a second
    # name of f1.txt.
    inode=$(debugfs -R "ls -p /folder" "$work/inline.vol" 2>/dev/null |
        awk -F/ '$6 == "f1.txt" { print $2 }')
    python3 -I -c 'import struct, sys
name = b"f4.txt"
sys.stdout.buffer.write(struct.pack("<IHBB", int(sys.argv[1]), 16, len(name), 1) + name + bytes(2))' \
        "$inode" >"$work/system.data"
    debugfs -w -f - "$work/inline.vol" >/dev/null 2>&1 <<EOF
ea_set -f $work/system.data /folder system.data
sif /folder size 76
sif <$inode> links_count 2
EOF
    small_tree
    E2FSPROGS_FAKE_TIME=1704164646 mkfs.ext2 -q -F -b 1024 -E revision=0 \
        -d "$tree" "$work/rev0.vol" 1024 >/dev/null
    for volume in meta_bg bigalloc casefold ea_inode blockmap large_dir misc 4k inline rev0; do
        e2fsck -fn "$work/$volume.vol" >/dev/null 2>&1 || {
            echo "generate.sh: e2fsck finds errors in $volume" >&2
            exit 1
        }
    done
    gpt_disk ext-features.img meta_bg:meta_bg bigalloc:bigalloc casefold:casefold \
        ea_inode:ea_inode blockmap:block_map large_dir:large_dir misc:mmp_verity \
        4k:4k_blocks inline:inline_data rev0:revision_0
    store ext-features.img
    ext_listing_of ext-features.img
}

# Volumes that were not cleanly unmounted, each a partition of a raw GPT
# disk: ext4 with a 64-bit journal and checksums v3 (csum_v3), ext4 without
# 64bit and checksums v2 (csum_v2), and ext3 (plain: no checksums, 32-bit
# tags). debugfs writes three transactions into each journal (jo/jw/jc):
# the first, committed, holds the blocks e2fsprogs changes to add `new.txt`
# and the folder `made` (copied from a changed copy of the volume), new
# contents for a.txt and b.txt, and a block whose first bytes are the
# journal's magic (d.txt, escaped); the second, committed, revokes b.txt's
# block; the third (c.txt) is never committed. Expected after replay:
# new.txt and made, a.txt and d.txt changed, b.txt and c.txt as before. The
# listing comes from copies whose journal e2fsck replayed.
fixture_ext_journal() {
    need truncate parted mkfs.ext3 mkfs.ext4 debugfs e2fsck python3 zstd
    tree=${work:?}/ext-tree
    for variant in csum_v3 csum_v2 plain; do
        rm -rf "$tree"
        mkdir -p "$tree"
        printf 'before A\n' >"$tree/a.txt"
        printf 'before B\n' >"$tree/b.txt"
        printf 'before C\n' >"$tree/c.txt"
        printf 'before D, plain\n' >"$tree/d.txt"
        volume=$work/$variant.vol
        case $variant in
        csum_v3) make=mkfs.ext4 options="" open="jo -c" ;;
        csum_v2) make=mkfs.ext4 options="-O ^64bit" open="jo -c -v 2" ;;
        *) make=mkfs.ext3 options="" open="jo" ;;
        esac
        # shellcheck disable=SC2086 # $options holds several options
        E2FSPROGS_FAKE_TIME=1704164646 $make -q -F -b 1024 -L "$variant" \
            -U 12345678-1234-5678-1234-567812345678 -E root_owner=0:0 $options \
            -d "$tree" "$volume" 4096 >/dev/null
        a=$(debugfs -R "bmap /a.txt 0" "$volume" 2>/dev/null)
        b=$(debugfs -R "bmap /b.txt 0" "$volume" 2>/dev/null)
        c=$(debugfs -R "bmap /c.txt 0" "$volume" 2>/dev/null)
        d=$(debugfs -R "bmap /d.txt 0" "$volume" 2>/dev/null)
        cp "$volume" "$work/after.vol"
        printf 'made by a transaction\n' >"$work/new.txt"
        debugfs -w -f - "$work/after.vol" >/dev/null 2>&1 <<EOF
write $work/new.txt new.txt
mkdir made
EOF
        python3 -I - "$volume" "$work/after.vol" "$work" <<'EOF'
import sys
before, after, out = sys.argv[1:]
size = 1024
old = open(before, "rb").read()
new = open(after, "rb").read()
changed = [i for i in range(len(old) // size) if old[i * size:(i + 1) * size] != new[i * size:(i + 1) * size]]
open(out + "/changed", "w").write(",".join(map(str, changed)))
data = b"".join(new[i * size:(i + 1) * size] for i in changed)
for text in (b"after  A\n", b"after  B\n", b"\xc0\x3b\x39\x98escaped D!!\n"):
    data += text.ljust(size, b"\0")
open(out + "/first", "wb").write(data)
open(out + "/third", "wb").write(b"never C!\n".ljust(size, b"\0"))
EOF
        debugfs -w -f - "$volume" >/dev/null 2>&1 <<EOF
$open
jw -b $(cat "$work/changed"),$a,$b,$d $work/first
jw -r $b /dev/null
jw -b $c -c $work/third
jc
EOF
    done
    gpt_disk ext-journal.img csum_v3:csum_v3 csum_v2:csum_v2 plain:plain
    store ext-journal.img
    ext_listing_of ext-journal.img --replay
}

# exFAT volumes made by mkfs.exfat (no tool puts files on exFAT without
# mounting it: the unit tests build volumes with content). exfat-bare.img is a
# bare 2 MiB volume (an SD card dump: no partition table) labelled `SD card`;
# exfat-gpt.img a 4 MiB GPT disk whose partition `photos` (1 MiB to 3 MiB)
# holds an empty exFAT volume labelled `Photos`.
fixture_exfat() {
    need truncate parted mkfs.exfat dd zstd
    truncate -s 2M "$work/exfat-bare.img"
    mkfs.exfat -q -b 64K -c 4K -L "SD card" "$work/exfat-bare.img" >/dev/null
    truncate -s 2M "$work/exfat-part.img"
    mkfs.exfat -q -b 64K -c 4K -L Photos "$work/exfat-part.img" >/dev/null
    truncate -s 4M "$work/exfat-gpt.img"
    parted -s "$work/exfat-gpt.img" mklabel gpt mkpart photos 1MiB 3MiB 2>/dev/null
    dd if="$work/exfat-part.img" of="$work/exfat-gpt.img" bs=1M seek=1 conv=notrunc \
        status=none
    store exfat-bare.img
    store exfat-gpt.img
}

# The source tree of the Btrfs fixtures, in $work/btrfs-tree (made once):
# readme.txt, a hard link to it, a symlink to it, a UTF-8 name, an empty file,
# a small file (inline), nested/numbers.txt (the numbers 1 to 3000 padded to
# 67 bytes a line: about 200 KB, several compressed extents), sparse.bin (1 MiB
# of zeros between "start" and "end!"), a script (0755), a private file
# (0600), a FIFO (listed as a special file), and `sub`, made a subvolume by
# mkfs.btrfs --subvol, with sub/inner/x.txt. Extended attributes (copied by
# mkfs.btrfs --rootdir): readme.txt (and so hardlink.txt) has a POSIX ACL
# with a named user and group and `user.comment`; script.sh has a binary
# `user.binary` and a 3000-byte `user.big`. No device nodes: mknod needs root,
# and mkfs.btrfs --rootdir stores no device numbers (the unit tests build
# devices and sockets); security.* and trusted.* attributes need privileges
# too.
btrfs_tree() {
    tree=$work/btrfs-tree
    [ -e "$tree" ] && return
    need mkfifo seq truncate setfattr setfacl python3
    mkdir -p "$tree/nested/deeper" "$tree/sub/inner"
    printf 'hello from mkfs.btrfs\n' >"$tree/readme.txt"
    ln "$tree/readme.txt" "$tree/hardlink.txt"
    ln -s readme.txt "$tree/link"
    printf 'grüße\n' >"$tree/Grüße – ünïcödé.txt"
    : >"$tree/empty"
    seq -f "line %04g of a small file that is stored in its inode." 1 25 >"$tree/inline.txt"
    seq -f "%05g ............................................................" \
        1 3000 >"$tree/nested/numbers.txt"
    printf 'deep\n' >"$tree/nested/deeper/file.txt"
    truncate -s 1M "$tree/sparse.bin"
    printf start | dd of="$tree/sparse.bin" conv=notrunc 2>/dev/null
    printf 'end!' | dd of="$tree/sparse.bin" bs=1 seek=1048572 conv=notrunc 2>/dev/null
    printf '#!/bin/sh\necho hi\n' >"$tree/script.sh"
    chmod 755 "$tree/script.sh"
    printf 'secret\n' >"$tree/private.txt"
    chmod 600 "$tree/private.txt"
    mkfifo "$tree/pipe"
    printf 'inside the subvolume\n' >"$tree/sub/inner/x.txt"
    setfacl -m u:1234:r,g:2345:rw "$tree/readme.txt"
    setfattr -n user.comment -v "hello from setfattr" "$tree/readme.txt"
    setfattr -n user.binary -v 0x00ff01 "$tree/script.sh"
    setfattr -n user.big -v "$(python3 -c "print('x' * 3000, end='')")" "$tree/script.sh"
    find "$tree" -depth -exec touch -h -t "$stamp" {} +
}

# Writes $work/$1, a Btrfs volume of $2 made by mkfs.btrfs from the source
# tree with the options $3... (`sub` a subvolume, label LCMD).
btrfs_volume() {
    need mkfs.btrfs
    btrfs_tree
    name=$1 size=$2
    shift 2
    rm -f "$work/$name"
    truncate -s "$size" "$work/$name"
    mkfs.btrfs -q -L LCMD --rootdir "$work/btrfs-tree" --subvol rw:sub "$@" "$work/$name"
}

# A 130 MiB GPT disk with the partition `linux` (1 MiB to 129 MiB, Linux
# file system) holding an uncompressed Btrfs volume (CRC-32C, DUP metadata),
# as QCOW2.
fixture_btrfs_gpt_qcow2() {
    need truncate parted dd qemu-img zstd
    btrfs_volume btrfs-gpt.vol 128M
    raw=$work/btrfs-gpt.img
    rm -f "$raw"
    truncate -s 130M "$raw"
    parted -s "$raw" mklabel gpt mkpart linux btrfs 1MiB 129MiB 2>/dev/null
    dd if="$work/btrfs-gpt.vol" of="$raw" bs=1M seek=1 conv=notrunc,sparse 2>/dev/null
    qemu-img convert -q -f raw -O qcow2 "$raw" "$work/btrfs-gpt.qcow2"
    store btrfs-gpt.qcow2
}

# Bare Btrfs volumes (no partition table) of 120 MiB as QCOW2, compressed with
# $1 and checksummed with $2.
btrfs_bare() {
    need qemu-img zstd
    btrfs_volume "btrfs-$1.vol" 120M --compress "$1" --csum "$2"
    qemu-img convert -q -f raw -O qcow2 "$work/btrfs-$1.vol" "$work/btrfs-$1.qcow2"
    store "btrfs-$1.qcow2"
}

fixture_btrfs_zlib_qcow2() {
    btrfs_bare zlib xxhash
}

fixture_btrfs_lzo_qcow2() {
    btrfs_bare lzo sha256
}

fixture_btrfs_zstd_qcow2() {
    btrfs_bare zstd blake2
}

# A 40 MiB raw MBR disk with partition 1 (type 0x83, 1 MiB to the end) holding
# a Btrfs volume with mixed block groups (data and metadata together, 4 KiB
# nodes).
fixture_btrfs_mbr_img() {
    need truncate parted dd zstd
    btrfs_volume btrfs-mbr.vol 39M --mixed
    raw=$work/btrfs-mbr.img
    rm -f "$raw"
    truncate -s 40M "$raw"
    parted -s "$raw" mklabel msdos mkpart primary btrfs 1MiB 100% 2>/dev/null
    dd if="$work/btrfs-mbr.vol" of="$raw" bs=1M seek=1 conv=notrunc,sparse 2>/dev/null
    store btrfs-mbr.img
}

# A bare 16 MiB Btrfs volume image (no partition table, mixed block groups),
# raw: recognised by the superblock at 64 KiB.
fixture_btrfs_bare_img() {
    need zstd
    btrfs_volume btrfs-bare.img 16M --mixed
    store btrfs-bare.img
}

# A bare 16 MiB Btrfs volume image like btrfs-bare.img, with BLAKE2b
# checksums, whose data of nested/numbers.txt is damaged after mkfs.btrfs
# wrote it and its checksums: the line "01500 ..." starts with "X1500".
fixture_btrfs_damaged_img() {
    need grep dd zstd
    btrfs_volume btrfs-damaged.img 16M --mixed --csum blake2
    for at in $(grep -obUa '01500 \.\.\.\.' "$work/btrfs-damaged.img" | cut -d: -f1); do
        printf X | dd of="$work/btrfs-damaged.img" bs=1 seek="$at" conv=notrunc status=none
    done
    store btrfs-damaged.img
}

# The source tree of the Btrfs RAID fixtures, in $work/btrfs-raid-tree (made
# once): readme.txt, inline.txt (stored in its inode), nested/stripes.txt
# (6000 numbered lines, 426000 bytes: several 64 KiB stripe units), and
# btrfs-raid.sha256 with the SHA-256 of each file, which the tests compare
# with what they read.
btrfs_raid_tree() {
    tree=$work/btrfs-raid-tree
    [ -e "$tree" ] && return
    need seq sha256sum
    mkdir -p "$tree/nested"
    printf 'hello from a Btrfs RAID\n' >"$tree/readme.txt"
    seq -f "line %04g of a small file that is stored in its inode." 1 20 >"$tree/inline.txt"
    seq -f "%06g ....................................................... stripes" \
        1 6000 >"$tree/nested/stripes.txt"
    find "$tree" -depth -exec touch -h -t "$stamp" {} +
    (cd "$tree" && sha256sum readme.txt inline.txt nested/stripes.txt) \
        >"$here/btrfs-raid.sha256"
}

# Writes the device images $work/$1-1.img, $1-2.img, ... ($4 of them, 16 MiB
# each): a Btrfs file system of the RAID source tree (label RAID, a new UUID
# each time) with data profile $2 and metadata profile $3, made by
# mkfs.btrfs --rootdir on one device and spread over the devices by
# btrfs_raid_make.py, then read through by
# `btrfs inspect-internal dump-tree --noscan` (every tree, through the new
# chunks) with all the devices.
btrfs_raid() {
    need mkfs.btrfs btrfs python3 truncate
    btrfs_raid_tree
    name=$1 data=$2 metadata=$3 count=$4
    rm -f "$work/$name.vol"
    truncate -s 24M "$work/$name.vol"
    mkfs.btrfs -q -L RAID -m single -d single --rootdir "$work/btrfs-raid-tree" "$work/$name.vol"
    set --
    for devid in $(seq 1 "$count"); do
        set -- "$@" "$work/$name-$devid.img"
    done
    python3 -I "$here/btrfs_raid_make.py" "$work/$name.vol" "$data" "$metadata" 16 "$@"
    btrfs inspect-internal dump-tree --noscan "$@" >/dev/null 2>"$work/dump.err"
    if [ -s "$work/dump.err" ]; then
        cat "$work/dump.err" >&2
        exit 1
    fi
}

# btrfs_raid, then stores each device image.
btrfs_raid_store() {
    btrfs_raid "$@"
    for devid in $(seq 1 "$4"); do
        store "$1-$devid.img"
    done
}

# Sibling raw images, one device each: RAID1 data and metadata on 2 devices;
# RAID0 data with RAID1 metadata on 2 (without device 2 the folders list and
# only files with data there fail); RAID10 on 4; RAID1C3 on 3; RAID1C4 on 4.
fixture_btrfs_raid1() {
    btrfs_raid_store btrfs-raid1 raid1 raid1 2
}

fixture_btrfs_raid0() {
    btrfs_raid_store btrfs-raid0 raid0 raid1 2
}

fixture_btrfs_raid10() {
    btrfs_raid_store btrfs-raid10 raid10 raid10 4
}

fixture_btrfs_raid1c3() {
    btrfs_raid_store btrfs-raid1c3 raid1c3 raid1c3 3
}

fixture_btrfs_raid1c4() {
    btrfs_raid_store btrfs-raid1c4 raid1c4 raid1c4 4
}

# RAID5 data and metadata on 3 devices and RAID6 on 4 (rows of two data
# units with their parity, rotating). For RAID5, dump-tree also reads every
# tree with each device left out in turn, which btrfs-progs rebuilds from the
# parity the generator wrote, and must print the same trees. (btrfs-progs
# 6.14 rebuilds nothing of RAID6 when reading, so RAID6 parity is checked
# against mkfs.btrfs's own in fixture_btrfs_mkfs_raid56 and by the tests.)
btrfs_raid56() {
    need btrfs cmp grep
    btrfs_raid "$1" "$2" "$2" "$3"
    set56=$1 profile56=$2 count56=$3
    set --
    for devid in $(seq 1 "$count56"); do
        set -- "$@" "$work/$set56-$devid.img"
    done
    btrfs inspect-internal dump-tree --noscan "$@" 2>/dev/null >"$work/full.dump"
    if [ "$profile56" = raid5 ]; then
        for gone in $(seq 1 "$count56"); do
            set --
            for devid in $(seq 1 "$count56"); do
                [ "$devid" = "$gone" ] || set -- "$@" "$work/$set56-$devid.img"
            done
            btrfs inspect-internal dump-tree --noscan "$@" 2>/dev/null |
                grep -v '^warning, device .* is missing' >"$work/degraded.dump" || true
            cmp -s "$work/full.dump" "$work/degraded.dump" || {
                echo "generate.sh: $set56 without device $gone reads other trees" >&2
                exit 1
            }
        done
    fi
    for devid in $(seq 1 "$count56"); do
        store "$set56-$devid.img"
    done
}

fixture_btrfs_raid5() {
    btrfs_raid56 btrfs-raid5 raid5 3
}

fixture_btrfs_raid6() {
    btrfs_raid56 btrfs-raid6 raid6 4
}

# A 34 MiB raw GPT disk with two 16 MiB partitions `second` (1 MiB) and
# `first` (17 MiB) holding devices 2 and 1 of a RAID1 Btrfs file system: it is
# listed under partition 2 (the lowest devid).
fixture_btrfs_raid1_gpt_img() {
    need truncate parted dd zstd
    btrfs_raid btrfs-raid1-gpt raid1 raid1 2
    raw=$work/btrfs-raid1-gpt.img
    rm -f "$raw"
    truncate -s 34M "$raw"
    parted -s "$raw" mklabel gpt mkpart second btrfs 1MiB 17MiB \
        mkpart first btrfs 17MiB 33MiB 2>/dev/null
    dd if="$work/btrfs-raid1-gpt-2.img" of="$raw" bs=1M seek=1 conv=notrunc,sparse status=none
    dd if="$work/btrfs-raid1-gpt-1.img" of="$raw" bs=1M seek=17 conv=notrunc,sparse status=none
    store btrfs-raid1-gpt.img
}

# An empty Btrfs file system made by mkfs.btrfs itself on four 128 MiB device
# images with RAID10 data and metadata (its tree blocks lie in several stripe
# units: a check of the stripe math against btrfs-progs), as QCOW2 siblings.
fixture_btrfs_mkfs_raid10() {
    need truncate mkfs.btrfs qemu-img zstd
    set --
    for devid in 1 2 3 4; do
        rm -f "$work/mkfs-$devid.img"
        truncate -s 128M "$work/mkfs-$devid.img"
        set -- "$@" "$work/mkfs-$devid.img"
    done
    mkfs.btrfs -q -L MKFS -m raid10 -d raid10 "$@"
    for devid in 1 2 3 4; do
        qemu-img convert -q -f raw -O qcow2 "$work/mkfs-$devid.img" \
            "$work/btrfs-mkfs-raid10-$devid.qcow2"
        store "btrfs-mkfs-raid10-$devid.qcow2"
    done
}

# Empty Btrfs file systems made by mkfs.btrfs itself: RAID5 data and
# metadata on four 128 MiB device images and RAID6 on five (rows of three
# data units), as QCOW2 siblings. Their parity is btrfs-progs's own: the tests
# read them with devices left out.
fixture_btrfs_mkfs_raid56() {
    need truncate mkfs.btrfs qemu-img zstd
    for profile in raid5:4 raid6:5; do
        name=${profile%:*} count=${profile#*:}
        set --
        for devid in $(seq 1 "$count"); do
            rm -f "$work/mkfs-$name-$devid.img"
            truncate -s 128M "$work/mkfs-$name-$devid.img"
            set -- "$@" "$work/mkfs-$name-$devid.img"
        done
        mkfs.btrfs -q -L MKFS -m "$name" -d "$name" "$@" 2>/dev/null
        for devid in $(seq 1 "$count"); do
            qemu-img convert -q -f raw -O qcow2 "$work/mkfs-$name-$devid.img" \
                "$work/btrfs-mkfs-$name-$devid.qcow2"
            store "btrfs-mkfs-$name-$devid.qcow2"
        done
    done
}

# Writes $work/$1, a 2 MiB NTFS volume (512-byte sectors and clusters, label
# LCMD) made by mkntfs and filled by ntfs_tree.py through libntfs-3g (ntfs-3g
# itself needs FUSE): its tree $2 ("" or meta), $3 hidden sectors (default
# 2048: the volume of a partition at 1 MiB). Its $UpCase table (128 KiB that
# zstd cannot shrink) is zeroed: the reader never uses it, and the fixtures
# stay a few KB. Before that (ntfs-3g looks names up through $UpCase), the
# tools write what the tests compare with: for the default tree ntfscat
# (which decompresses) writes the SHA-256 of every compressed file to
# ntfs-compressed.sha256; for meta, ntfs_meta_listing.
ntfs_volume() {
    vol=$work/$1
    rm -f "$vol"
    truncate -s 2M "$vol"
    mkntfs -F -Q -q -s 512 -c 512 -p "${3:-2048}" -H 4 -S 32 -L LCMD -T "$vol" 2>/dev/null
    if [ "${2:-}" = wof ]; then
        rm -rf "$work/wof"
        python3 -I "$here/ntfs_tree.py" "$vol" 1704164646 wof "$work/wof"
        ntfs_wof_listing "$vol"
    elif [ "${2:-}" = dedup-win ]; then
        python3 -I "$here/ntfs_tree.py" "$vol" 1704164646 dedup-win "$work/dedup-win"
        ntfs_dedup_win_listing "$vol"
    elif [ "${2:-}" = efs ]; then
        rm -rf "$work/efs" "$work/efs.certs"
        python3 -I "$here/ntfs_tree.py" "$vol" 1704164646 efs "$work/efs"
        ntfs_efs_listing "$vol"
    elif [ "${2:-}" = dedup ]; then
        rm -rf "$work/dedup" "$work/dedup.store"
        python3 -I "$here/ntfs_tree.py" "$vol" 1704164646 dedup "$work/dedup"
        ntfs_dedup_listing "$vol"
    else
        python3 -I "$here/ntfs_tree.py" "$vol" 1704164646 ${2:-}
    fi
    if [ "${2:-}" = meta ]; then
        ntfs_meta_listing "$vol"
    elif [ "${2:-}" != wof ] && [ "${2:-}" != dedup ] && [ "${2:-}" != dedup-win ] &&
        [ "${2:-}" != efs ]; then
        for name in packed.txt text.txt noise.bin holes.bin mixed.bin one.txt two.txt; do
            digest=$(ntfscat "$vol" "/Packed/$name" | sha256sum | cut -d' ' -f1)
            printf '%s  Packed/%s\n' "$digest" "$name"
        done >"$here/ntfs-compressed.sha256"
    fi
    # The run of $UpCase (MFT record 10): "VCN LCN length" in hexadecimal.
    lcn=$(ntfsinfo -v -i 10 "$vol" | awk '/Runlist:/ { getline; print $2; exit }')
    length=$(ntfsinfo -v -i 10 "$vol" | awk '/Runlist:/ { getline; print $3; exit }')
    dd if=/dev/zero of="$vol" bs=512 seek=$((lcn)) count=$((length)) conv=notrunc status=none
}

# What ntfs-3g's tools read of the metadata volume $1: ntfs-meta.sha256, the
# SHA-256 of named streams as ntfscat reads them (`file:stream`), and
# ntfs-meta.times, the creation, modification, MFT change and access times of
# `$STANDARD_INFORMATION` that ntfsinfo shows (seconds since 1970; the change
# time is when the volume was made).
ntfs_meta_listing() {
    for stream in streams.txt:Zone.Identifier streams.txt:big streams.txt:sparse \
        streams.txt:empty "many streams.txt:s000" "many streams.txt:s299" dup.txt:dup1 \
        dup.txt:dup2; do
        digest=$(ntfscat -a 0x80 -n "${stream#*:}" "$1" "/${stream%%:*}" | sha256sum | cut -d' ' -f1)
        printf '%s  %s\n' "$digest" "$stream"
    done >"$here/ntfs-meta.sha256"
    for path in times.txt streams.txt Cloud Escape/up; do
        printf '%s' "$path"
        ntfsinfo -v -F "/$path" "$1" | grep -E '^\s+(File Creation|File Altered|MFT Changed|Last Accessed) Time:' |
            head -4 | sed 's/^[^:]*:[[:space:]]*//' | while read -r when; do
                printf ' %s' "$(date -u -d "${when% UTC}" +%s)"
            done
        printf '\n'
    done >"$here/ntfs-meta.times"
}

# What the WOF volume $1 holds (ntfs_tree.py wof wrote the data of each file
# to $work/wof): `wof_make.py check` first has 7-Zip decode sample streams;
# then for every file, the size of its (sparse) unnamed stream must be the
# size of its data, and 7-Zip must decode its WofCompressedData stream, as
# ntfscat reads it from the volume, to that data. ntfs-wof.sha256 holds the
# SHA-256 of the data.
ntfs_wof_listing() {
    python3 -I "$here/wof_make.py" check
    (
        cd "$work/wof"
        find . -type f | sed 's|^\./||' | LC_ALL=C sort | while read -r path; do
            size=$(ntfscat "$1" "/$path" | wc -c)
            if [ "$size" -ne "$(stat -c %s "$path")" ]; then
                echo "generate.sh: /$path has $size bytes on the volume" >&2
                exit 1
            fi
            ntfscat -a 0x80 -n WofCompressedData "$1" "/$path" >"$work/wof.stream"
            python3 -I "$here/wof_make.py" verify "${path%%/*}" "$path" "$work/wof.stream"
            sha256sum "$path"
        done
    ) >"$here/ntfs-wof.sha256"
}

# What the deduplicated volume $1 holds (ntfs_tree.py dedup wrote the data of
# each file to $work/dedup and the containers of its chunk store to
# $work/dedup.store): every container must read back from the volume, as
# ntfscat reads it, byte for byte, and every deduplicated file must have the
# size of its data (ntfscat reads its sparse unnamed stream: zeros).
# ntfs-dedup.sha256 holds the SHA-256 of the data.
ntfs_dedup_listing() {
    store="System Volume Information/Dedup/ChunkStore/{12345678-9ABC-DEF0-0123-456789ABCDEF}.ddp"
    (
        cd "$work/dedup.store"
        find . -type f | sed 's|^\./||' | LC_ALL=C sort | while read -r path; do
            ntfscat "$1" "/$store/$path" | cmp -s - "$path" || {
                echo "generate.sh: /$store/$path differs on the volume" >&2
                exit 1
            }
        done
    ) || exit 1
    (
        cd "$work/dedup"
        find . -type f | sed 's|^\./||' | LC_ALL=C sort | while read -r path; do
            size=$(ntfscat "$1" "/$path" | wc -c)
            if [ "$size" -ne "$(stat -c %s "$path")" ]; then
                echo "generate.sh: /$path has $size bytes on the volume" >&2
                exit 1
            fi
            sha256sum "$path"
        done
    ) >"$here/ntfs-dedup.sha256"
}

# What the volume $1 of files Windows deduplicated holds (ntfs_tree.py
# dedup-win wrote what dedup_win.py took to $work/dedup-win): every file must
# have the size of its data (ntfscat reads the sparse stream of a
# deduplicated file: zeros); ntfs-dedup-win.sha256 holds the SHA-256 Windows
# gave ($sample/hashes-dedup.txt).
ntfs_dedup_win_listing() {
    printf 'tiny.txt 4\n' >>"$work/dedup-win/sizes"
    while read -r name size; do
        if [ "$(ntfscat "$1" "/$name" | wc -c)" -ne "$size" ]; then
            echo "generate.sh: /$name has another size on the volume" >&2
            exit 1
        fi
        digest=$(tr -d '\r' <"$sample/hashes-dedup.txt" |
            awk -v name="$name" 'tolower($2) == tolower(name) { print tolower($1) }')
        [ -n "$digest" ] || { echo "generate.sh: no hash of $name" >&2; exit 1; }
        printf '%s  %s\n' "$digest" "$name"
    done <"$work/dedup-win/sizes" >"$here/ntfs-dedup-win.sha256"
}

# What the EFS volume $1 holds (ntfs_tree.py efs wrote the data of each file
# to $work/efs and the certificates to $work/efs.certs): ntfs-3g's
# ntfsdecrypt must decrypt every file with the certificate of its user (or of
# the recovery agent, for "recovery only.txt") to that data, byte for byte,
# and must refuse the files the user's certificate does not open
# (stranger.txt, "recovery only.txt") and the damaged one. ntfs-efs.sha256
# holds the SHA-256 of the data (named streams as `file:stream`; ntfsdecrypt
# reads unnamed streams only).
ntfs_efs_listing() {
    certs=$work/efs.certs
    decrypt() {
        python3 -I "$here/efs_make.py" --ntfsdecrypt "$certs/$1" "$2" "$3" "/$4" "$work/efs.out" \
            >/dev/null 2>&1
    }
    for path in aes.txt 3des.bin desx.txt streams.txt empty.txt; do
        decrypt user.pfx "Zażółć user" "$1" "Secret/$path" &&
            cmp -s "$work/efs.out" "$work/efs/Secret/$path" || {
            echo "generate.sh: ntfsdecrypt does not read Secret/$path" >&2
            exit 1
        }
    done
    for path in aes.txt "recovery only.txt"; do
        decrypt recovery.pfx "recovery password" "$1" "Secret/$path" &&
            cmp -s "$work/efs.out" "$work/efs/Secret/$path" || {
            echo "generate.sh: ntfsdecrypt does not read Secret/$path for recovery" >&2
            exit 1
        }
    done
    decrypt stranger.pfx "stranger password" "$1" "Secret/stranger.txt" &&
        cmp -s "$work/efs.out" "$work/efs/Secret/stranger.txt" || {
        echo "generate.sh: ntfsdecrypt does not read Secret/stranger.txt" >&2
        exit 1
    }
    for path in stranger.txt "recovery only.txt" damaged.txt; do
        if decrypt user.pfx "Zażółć user" "$1" "Secret/$path" &&
            cmp -s "$work/efs.out" "$work/efs/Secret/$path"; then
            echo "generate.sh: ntfsdecrypt reads Secret/$path with the user's certificate" >&2
            exit 1
        fi
    done
    (
        cd "$work/efs"
        find . -type f | sed 's|^\./||' | LC_ALL=C sort | while read -r path; do
            sha256sum "$path"
        done
    ) >"$here/ntfs-efs.sha256"
    for name in user recovery stranger; do
        cp "$certs/$name.pfx" "$work/efs-$name.pfx"
        store "efs-$name.pfx"
    done
}

# NTFS volumes (ntfs_volume): a 4 MiB raw disk with an MBR and one NTFS
# partition (type 0x07, 1 MiB to 3 MiB), and a 4 MiB GPT disk as QCOW2 with the
# same volume in a partition `windows` (1–3 MiB).
fixture_ntfs() {
    need truncate parted mkntfs ntfsinfo ntfscat sha256sum python3 qemu-img zstd
    ntfs_volume ntfs.vol
    raw=$work/ntfs-mbr.img
    truncate -s 4M "$raw"
    parted -s "$raw" mklabel msdos mkpart primary ntfs 1MiB 3MiB 2>/dev/null
    put_volume ntfs-mbr.img ntfs.vol 1
    gpt=$work/ntfs-gpt.raw
    truncate -s 4M "$gpt"
    parted -s "$gpt" mklabel gpt mkpart windows ntfs 1MiB 3MiB 2>/dev/null
    put_volume ntfs-gpt.raw ntfs.vol 1
    qemu-img convert -q -f raw -O qcow2 "$gpt" "$work/ntfs-gpt.qcow2"
    store ntfs-mbr.img
    store ntfs-gpt.qcow2
}

# The NTFS metadata volume (ntfs_volume with the meta tree of ntfs_tree.py), a
# bare 2 MiB volume image: times, named streams, reparse points other than
# links, and links that would leave the volume.
fixture_ntfs_meta() {
    need truncate mkntfs ntfsinfo ntfscat sha256sum python3 zstd date
    ntfs_volume ntfs-meta.img meta 0
    store ntfs-meta.img
}

# Zeroes the $UpCase table of the NTFS volume $1 (see ntfs_volume).
ntfs_zero_upcase() {
    # The run of $UpCase (MFT record 10): "VCN LCN length" in hexadecimal.
    lcn=$(ntfsinfo -f -v -i 10 "$1" 2>/dev/null | awk '/Runlist:/ { getline; print $2; exit }')
    length=$(ntfsinfo -f -v -i 10 "$1" 2>/dev/null | awk '/Runlist:/ { getline; print $3; exit }')
    cluster=$(ntfsinfo -f -m "$1" 2>/dev/null | awk '/Cluster Size:/ { print $3; exit }')
    dd if=/dev/zero of="$1" bs="$cluster" seek=$((lcn)) count=$((length)) conv=notrunc status=none
}

# NTFS volumes left dirty with changes in their log (no Linux tool writes an
# NTFS log: ntfs_log_make.py writes one): $1 the name, $2 the cluster size,
# $3 the log version (1.1 or 2.0). A 2 MiB bare volume made by mkntfs, filled
# by `ntfs_tree.py log`; then ntfs-3g's ntfsrecover replays the log of a copy
# (`-k` for 2.0, which it reads only on request), and the copy is stored too
# (NAME-recovered.img): the tests compare lcmd's replayed view with it, byte
# for byte outside the log. NAME.sha256 holds the SHA-256 of every file of
# Logged and Moved as ntfscat reads it from the recovered copy.
ntfs_log_volume() {
    vol=$work/$1.img
    recovered=$work/$1-recovered.img
    rm -f "$vol" "$recovered"
    truncate -s 2M "$vol"
    mkntfs -F -Q -q -s 512 -c "$2" -p 0 -H 4 -S 32 -L LCMD -T "$vol" 2>/dev/null
    python3 -I "$here/ntfs_tree.py" "$vol" 1704164646 log
    python3 -I "$here/ntfs_log_make.py" "$vol" "$3"
    cp "$vol" "$recovered"
    if [ "$3" = 2.0 ]; then
        ntfsrecover -k "$recovered" >/dev/null
    else
        ntfsrecover "$recovered" >/dev/null
    fi
    for folder in Logged Moved; do
        ntfsls -f -p "/$folder" "$recovered" 2>/dev/null | grep -v '^\.$' | while read -r name; do
            digest=$(ntfscat -f "$recovered" "/$folder/$name" 2>/dev/null | sha256sum | cut -d' ' -f1)
            printf '%s  %s/%s\n' "$digest" "$folder" "$name"
        done
    done >"$here/$1.sha256"
    ntfs_zero_upcase "$vol"
    ntfs_zero_upcase "$recovered"
    store "$1.img"
    store "$1-recovered.img"
}

# Dirty NTFS volumes (ntfs_log_volume): ntfs-log.img with a version 1.1 log
# and 512-byte clusters, ntfs-log2.img with a version 2.0 log and 4 KiB
# clusters.
fixture_ntfs_log() {
    need truncate mkntfs ntfsinfo ntfscat ntfsls ntfsrecover sha256sum python3 zstd
    ntfs_log_volume ntfs-log 512 1.1
    ntfs_log_volume ntfs-log2 4096 2.0
}

# The NTFS WOF volume (ntfs_volume with the wof tree of ntfs_tree.py), a bare
# 2 MiB volume image: files compressed as Windows' WOF does, with every
# algorithm (wof_make.py; no Linux tool writes WOF), checked with 7-Zip.
fixture_ntfs_wof() {
    need truncate mkntfs ntfsinfo ntfscat sha256sum python3 7z stat zstd
    ntfs_volume ntfs-wof.img wof 0
    store ntfs-wof.img
}

# The NTFS deduplication volume (ntfs_volume with the dedup tree of
# ntfs_tree.py), a bare 2 MiB volume image: files deduplicated as Windows
# Server stores them, their chunk store built by dedup_make.py (no Linux tool
# writes one; the layout still needs checking against Windows Server).
fixture_ntfs_dedup() {
    need truncate mkntfs ntfsinfo ntfscat sha256sum python3 cmp stat zstd
    ntfs_volume ntfs-dedup.img dedup 0
    store ntfs-dedup.img
}

# Files deduplicated by Windows Server 2025 (ntfs_volume with the dedup-win
# tree of ntfs_tree.py), a bare 2 MiB volume image: the reparse points and
# chunk store containers of three text files, taken byte for byte by
# dedup_win.py out of the volume a Windows Server 2025 VM deduplicated (task
# 267; not in the repository: LCMD_DEDUP_SAMPLE names its folder, with
# dedup.vhdx.zst and hashes-dedup.txt, the SHA-256 Windows gave). Not part
# of the default run; name it: generate.sh ntfs_dedup_win.
fixture_ntfs_dedup_win() {
    need truncate mkntfs ntfsinfo ntfscat sha256sum python3 qemu-img 7z zstd
    sample=${LCMD_DEDUP_SAMPLE:?"set LCMD_DEDUP_SAMPLE to the folder of dedup.vhdx.zst"}
    zstd -d -q -f "$sample/dedup.vhdx.zst" -o "$work/dedup.vhdx"
    qemu-img convert -f vhdx -O raw "$work/dedup.vhdx" "$work/dedup.raw"
    rm -f "$work/dedup.vhdx"
    (cd "$work" && 7z e -y dedup.raw "1.Basic data partition.ntfs" >/dev/null)
    rm -f "$work/dedup.raw"
    rm -rf "$work/dedup-win"
    python3 -I "$here/dedup_win.py" "$work/1.Basic data partition.ntfs" "$work/dedup-win" \
        text1.txt text2-copy.txt text3-extended.txt
    rm -f "$work/1.Basic data partition.ntfs"
    ntfs_volume ntfs-dedup-win.img dedup-win 0
    store ntfs-dedup-win.img
}

# The NTFS EFS volume (ntfs_volume with the efs tree of ntfs_tree.py), a bare
# 2 MiB volume image: files encrypted as Windows' EFS stores them, made by
# efs_make.py (no Linux tool encrypts with EFS) and checked by decrypting them
# with ntfs-3g's ntfsdecrypt, and the certificates (PKCS #12) that open them,
# efs-user.pfx, efs-recovery.pfx and efs-stranger.pfx.
fixture_ntfs_efs() {
    need truncate mkntfs ntfsinfo ntfsdecrypt cmp sha256sum python3 zstd
    ntfs_volume ntfs-efs.img efs 0
    store ntfs-efs.img
}

# Disks whose FAT partitions lcmd writes into (tests/vdisk_write.rs): a fixed
# VHD with a FAT16 partition, a sparse 4 GiB QCOW2 (4 KiB clusters: writes
# need new L2 tables and refcount blocks) with a FAT32 partition, and QCOW2
# variants made from qcow2-mbr.img (fixture_qcow2): an internal snapshot
# (read-only), lazy refcounts, 1- and 64-bit refcounts (the latter with a
# refcount table that a few MiB of writes fill).
fixture_vdisk_write() {
    need truncate parted mkfs.fat mmd mcopy qemu-img zstd
    raw=$work/fat16.raw
    truncate -s 4M "$raw"
    parted -s "$raw" mklabel msdos mkpart primary fat16 1MiB 100% 2>/dev/null
    mkfs.fat -F 16 -s 1 -n LCMD -i 1234ABCD --offset 2048 "$raw" 3072 >/dev/null 2>&1
    text_file README.TXT "hello from a FAT16 partition"
    mmd -i "$raw@@1M" ::/Docs
    mcopy -m -i "$raw@@1M" "$work/README.TXT" ::/README.TXT
    qemu-img convert -q -f raw -O vpc -o subformat=fixed,force_size=on \
        "$raw" "$work/fat16-fixed.vhd"
    raw=$work/fat32-4g.raw
    truncate -s 4G "$raw"
    parted -s "$raw" mklabel gpt mkpart data fat32 1MiB 4095MiB 2>/dev/null
    mkfs.fat -F 32 -s 8 -n LCMD -i 1234ABCD --offset 2048 "$raw" 4192256 >/dev/null 2>&1
    text_file README.TXT "hello from a 4 GiB FAT32 partition"
    mmd -i "$raw@@1M" ::/Docs
    mcopy -m -i "$raw@@1M" "$work/README.TXT" ::/README.TXT
    qemu-img convert -q -f raw -O qcow2 -o cluster_size=4096 "$raw" \
        "$work/fat32-4g.qcow2"
    rm -f "$raw"
    [ -e "$work/qcow2-mbr.img" ] || fat_disk qcow2-mbr.img msdos 100% 3072
    q() { qemu-img convert -q -f raw -O qcow2 "$@"; }
    q -o compat=1.1 "$work/qcow2-mbr.img" "$work/qcow2-snapshot.qcow2"
    qemu-img snapshot -c before "$work/qcow2-snapshot.qcow2"
    q -o compat=1.1,lazy_refcounts=on "$work/qcow2-mbr.img" "$work/qcow2-lazy.qcow2"
    q -o refcount_bits=1,cluster_size=4096 "$work/qcow2-mbr.img" \
        "$work/qcow2-refcount1.qcow2"
    # 512-byte clusters with 64-bit refcounts: a refcount table of one
    # cluster covers only 2 MiB of image, so writing more fills it.
    q -o refcount_bits=64,cluster_size=512 "$work/qcow2-mbr.img" \
        "$work/qcow2-refcount64.qcow2"
    for name in fat16-fixed.vhd fat32-4g.qcow2 qcow2-snapshot.qcow2 \
        qcow2-lazy.qcow2 qcow2-refcount1.qcow2 qcow2-refcount64.qcow2; do
        store "$name"
    done
}

# The exFAT GPT disk of `fixture_exfat` (the committed one, so that it stays
# as it is) as a QCOW2 image made by qemu-img (with a refcount table): its
# exFAT partition can be changed.
fixture_exfat_gpt_qcow2() {
    need zstd qemu-img
    zstd -d -q -f -o "$work/exfat-gpt.img" "$here/exfat-gpt.img.zst"
    qemu-img convert -q -f raw -O qcow2 "$work/exfat-gpt.img" "$work/exfat-gpt.qcow2"
    store exfat-gpt.qcow2
}

# Dynamic VHD and VDI images made by qemu-img from the committed raw disks
# (so that those stay as they are), whose FAT and exFAT partitions can be
# changed: qcow2-mbr.img (FAT12, MBR) as a dynamic VHD (2 MiB blocks), a
# normal VDI (1 MiB blocks) and a fixed VDI; exfat-gpt.img as a dynamic VHD
# and a normal VDI. Blocks of zeros are left out, so writes need new blocks.
fixture_vdisk_dynamic_write() {
    need zstd qemu-img cmp
    zstd -d -q -f -o "$work/qcow2-mbr.img" "$here/qcow2-mbr.img.zst"
    zstd -d -q -f -o "$work/exfat-gpt.img" "$here/exfat-gpt.img.zst"
    for source in qcow2-mbr exfat-gpt; do
        qemu-img convert -q -f raw -O vpc -o subformat=dynamic,force_size=on \
            "$work/$source.img" "$work/$source.vhd"
        qemu-img convert -q -f raw -O vdi "$work/$source.img" "$work/$source.vdi"
    done
    qemu-img convert -q -f raw -O vdi -o static=on "$work/qcow2-mbr.img" \
        "$work/qcow2-mbr-fixed.vdi"
    for name in qcow2-mbr.vhd qcow2-mbr.vdi qcow2-mbr-fixed.vdi exfat-gpt.vhd \
        exfat-gpt.vdi; do
        # Each reads back as its source.
        qemu-img convert -q -O raw "$work/$name" "$work/back.raw"
        case $name in
        qcow2-mbr*) cmp "$work/qcow2-mbr.img" "$work/back.raw" ;;
        *) cmp "$work/exfat-gpt.img" "$work/back.raw" ;;
        esac
        store "$name"
    done
}

# Dynamic VHDX (1 MiB blocks) and monolithicSparse VMDK (64 KiB grains,
# with a redundant grain directory) images made by qemu-img from the
# committed raw disks qcow2-mbr.img (FAT12, MBR) and exfat-gpt.img: blocks and
# grains of zeros are left out, so writes need new ones.
fixture_vdisk_vhdx_vmdk_write() {
    need zstd qemu-img cmp
    zstd -d -q -f -o "$work/qcow2-mbr.img" "$here/qcow2-mbr.img.zst"
    zstd -d -q -f -o "$work/exfat-gpt.img" "$here/exfat-gpt.img.zst"
    for source in qcow2-mbr exfat-gpt; do
        qemu-img convert -q -f raw -O vhdx -o subformat=dynamic,block_size=1M \
            "$work/$source.img" "$work/$source.vhdx"
        qemu-img convert -q -f raw -O vmdk -o subformat=monolithicSparse \
            "$work/$source.img" "$work/$source.vmdk"
        for name in "$source.vhdx" "$source.vmdk"; do
            qemu-img check -q "$work/$name"
            qemu-img convert -q -O raw "$work/$name" "$work/back.raw"
            cmp "$work/$source.img" "$work/back.raw"
            store "$name"
        done
    done
}

# QCOW2 images with internal snapshots whose FAT partition lcmd changes, made
# from the committed qcow2-mbr.img: two snapshots with writes (qemu-io) into
# the unused space before the partition after each, so the active L2 table is
# the image's own and its clusters are shared by three, two or one of the
# states; and extended L2 entries (subclusters) with a snapshot, so the L2
# table and partly allocated clusters are shared.
fixture_qcow2_snapshot_write() {
    need zstd qemu-img qemu-io cmp
    zstd -d -q -f -o "$work/qcow2-mbr.img" "$here/qcow2-mbr.img.zst"
    image=$work/qcow2-snapshots.qcow2
    qemu-img convert -q -f raw -O qcow2 -o compat=1.1 "$work/qcow2-mbr.img" "$image"
    qemu-img snapshot -c one "$image"
    qemu-io -f qcow2 -c "write -q -P 0x5A 512k 64k" "$image" >/dev/null
    qemu-img snapshot -c two "$image"
    qemu-io -f qcow2 -c "write -q -P 0xA5 640k 64k" "$image" >/dev/null
    image=$work/qcow2-subclusters-snapshot.qcow2
    qemu-img convert -q -f raw -O qcow2 -o extended_l2=on,cluster_size=64k \
        "$work/qcow2-mbr.img" "$image"
    qemu-img snapshot -c before "$image"
    for name in qcow2-snapshots.qcow2 qcow2-subclusters-snapshot.qcow2; do
        qemu-img check -q "$work/$name"
        store "$name"
    done
}

# QCOW2 overlays (backing files) and images with an external data file, made
# by qemu-img and qemu-io from the committed qcow2-mbr.img (FAT12, MBR), all
# naming their files by relative names (the tests copy them into one folder):
# a chain of three (chain-top.qcow2 -> chain-mid.qcow2 -> chain-base.qcow2),
# overlays of a raw disk (chain-base.img), of a VHDX image (chain-base.vhdx),
# with extended L2 entries (chain-sub.qcow2) and larger than their base
# (chain-grow.qcow2: 8 MiB over 4 MiB); an image whose data lies in
# chain-data.raw (data_file_raw=on) and an overlay whose data lies in
# chain-ext.img. qemu-io writes patterns and zeros past the FAT volume's data
# (3 MiB on) and, in chain-grow.qcow2, past the end of its base. Each top
# image passes `qemu-img check`; chains.sha256 holds the SHA-256 of each as
# `qemu-img convert -O raw` reads it.
fixture_qcow2_chains() {
    need zstd qemu-img qemu-io sha256sum
    zstd -d -q -f -o "$work/qcow2-mbr.img" "$here/qcow2-mbr.img.zst"
    (
        cd "$work"
        io() { image=$1; shift; for command; do
            qemu-io -c "$command" "$image" >/dev/null; done; }
        over() { qemu-img create -q -f qcow2 -b "$1" -F "$2" "$3" ${4:+-o "$4"}; }
        cp qcow2-mbr.img chain-base.img
        qemu-img convert -q -f raw -O qcow2 chain-base.img chain-base.qcow2
        qemu-img convert -q -f raw -O vhdx -o subformat=dynamic,block_size=1M \
            chain-base.img chain-base.vhdx
        over chain-base.qcow2 qcow2 chain-mid.qcow2
        io chain-mid.qcow2 "write -q -P 0x11 3M 96k" "write -q -P 0x12 3500k 4k"
        over chain-mid.qcow2 qcow2 chain-top.qcow2
        io chain-top.qcow2 "write -q -P 0x22 3104k 64k" "write -q -z 3584k 64k" \
            "write -q -z 3M 64k"
        over chain-base.img raw chain-raw.qcow2
        io chain-raw.qcow2 "write -q -P 0x33 3M 64k" "write -q -z 3136k 64k"
        over chain-base.qcow2 qcow2 chain-sub.qcow2 extended_l2=on,cluster_size=64k
        io chain-sub.qcow2 "write -q -P 0x44 3080k 4k" "write -q -z 3100k 2k" \
            "write -q -P 0x45 3300k 1k"
        over chain-base.vhdx vhdx chain-vhdx.qcow2
        io chain-vhdx.qcow2 "write -q -P 0x66 3M 64k"
        qemu-img create -q -f qcow2 -b chain-base.qcow2 -F qcow2 chain-grow.qcow2 8M
        io chain-grow.qcow2 "write -q -P 0x77 6M 64k" "write -q -P 0x78 4032k 128k"
        qemu-img convert -q -f raw -O qcow2 \
            -o data_file=chain-data.raw,data_file_raw=on chain-base.img chain-data.qcow2
        io chain-data.qcow2 "write -q -P 0x55 3M 64k" "write -q -z 3200k 64k"
        over chain-base.qcow2 qcow2 chain-ext.qcow2 data_file=chain-ext.img
        io chain-ext.qcow2 "write -q -P 0x88 3M 64k" "write -q -z 3136k 64k" \
            "write -q -P 0x89 3300k 4k"
        : >chains.sha256
        for top in chain-top chain-raw chain-sub chain-vhdx chain-grow chain-data \
            chain-ext; do
            qemu-img check -q "$top.qcow2"
            qemu-img convert -q -O raw "$top.qcow2" back.raw
            echo "$(sha256sum <back.raw | cut -d' ' -f1)  $top.qcow2" >>chains.sha256
        done
        cp chains.sha256 "$here/chains.sha256"
    )
    for name in chain-base.img chain-base.qcow2 chain-base.vhdx chain-mid.qcow2 \
        chain-top.qcow2 chain-raw.qcow2 chain-sub.qcow2 chain-vhdx.qcow2 \
        chain-grow.qcow2 chain-data.qcow2 chain-data.raw chain-ext.qcow2 \
        chain-ext.img; do
        store "$name"
    done
}

# Writes the 64 KiB chunks in which the raw disk $2 differs from the raw disk
# $1 into the QCOW2 image $3 with qemu-io, as a guest would write them.
write_changes() {
    size=$(wc -c <"$2")
    off=0
    while [ "$off" -lt "$size" ]; do
        dd if="$1" of="$work/old.chunk" bs=64k skip=$((off / 65536)) count=1 status=none
        dd if="$2" of="$work/new.chunk" bs=64k skip=$((off / 65536)) count=1 status=none
        if ! cmp -s "$work/old.chunk" "$work/new.chunk"; then
            qemu-io -f qcow2 -c "write -q -s $work/new.chunk $off 64k" "$3" >/dev/null
        fi
        off=$((off + 65536))
    done
}

# QCOW2 images with internal snapshots whose FAT12 partitions differ, made
# from three raw states of a 4 MiB MBR disk (fat_disk: README.TXT,
# Docs/Numbers.txt): state 1 as made; state 2 with README.TXT changed and
# Docs/second.txt added; state 3 with README.TXT changed again,
# Docs/second.txt deleted and CURRENT.TXT added. qemu-io writes the changed
# 64 KiB chunks between `qemu-img snapshot -c` calls:
# - qcow2-internal.qcow2: snapshots `first` (state 1), `second: a/b`
#   (state 2: a name with `:` and `/`) and `first` again (state 2: a repeated
#   name); the current state is state 3;
# - qcow2-internal-overlay.qcow2: an overlay of qcow2-internal-base.qcow2
#   (state 1) with the snapshot `overlay` (state 2: its unchanged clusters
#   read through the backing file); the current state is state 3.
# Each image passes `qemu-img check`, reads as state 3, and each snapshot as
# `qemu-img convert -l snapshot.id=N` reads it is compared with its state;
# qcow2-internal.sha256 holds their SHA-256 (by image and snapshot ID).
fixture_qcow2_internal_snapshots() {
    need truncate parted mkfs.fat mmd mcopy mdel qemu-img qemu-io zstd cmp dd sha256sum
    fat_disk internal-1.raw msdos 100% 3072
    cp "$work/internal-1.raw" "$work/internal-2.raw"
    text_file README.TXT "the second state"
    text_file second.txt "written after the first snapshot"
    mcopy -o -m -i "$work/internal-2.raw@@1M" "$work/README.TXT" ::/README.TXT
    mcopy -m -i "$work/internal-2.raw@@1M" "$work/second.txt" ::/Docs/second.txt
    cp "$work/internal-2.raw" "$work/internal-3.raw"
    text_file README.TXT "the current state"
    text_file CURRENT.TXT "only in the current state"
    mcopy -o -m -i "$work/internal-3.raw@@1M" "$work/README.TXT" ::/README.TXT
    mdel -i "$work/internal-3.raw@@1M" ::/Docs/second.txt
    mcopy -m -i "$work/internal-3.raw@@1M" "$work/CURRENT.TXT" ::/CURRENT.TXT
    (
        cd "$work"
        image=qcow2-internal.qcow2
        qemu-img convert -q -f raw -O qcow2 -o compat=1.1 internal-1.raw "$image"
        qemu-img snapshot -c first "$image"
        write_changes internal-1.raw internal-2.raw "$image"
        qemu-img snapshot -c 'second: a/b' "$image"
        qemu-img snapshot -c first "$image"
        write_changes internal-2.raw internal-3.raw "$image"
        overlay=qcow2-internal-overlay.qcow2
        qemu-img convert -q -f raw -O qcow2 internal-1.raw qcow2-internal-base.qcow2
        qemu-img create -q -f qcow2 -b qcow2-internal-base.qcow2 -F qcow2 "$overlay"
        write_changes internal-1.raw internal-2.raw "$overlay"
        qemu-img snapshot -c overlay "$overlay"
        write_changes internal-2.raw internal-3.raw "$overlay"
        : >qcow2-internal.sha256
        for check in "$image 1 1" "$image 2 2" "$image 3 2" "$overlay 1 2"; do
            set -- $check
            qemu-img check -q "$1"
            qemu-img convert -q -O raw "$1" back.raw
            cmp back.raw internal-3.raw
            qemu-img convert -q -l "snapshot.id=$2" -O raw "$1" back.raw
            cmp back.raw "internal-$3.raw"
            echo "$(sha256sum <back.raw | cut -d' ' -f1)  $1 $2" >>qcow2-internal.sha256
        done
        cp qcow2-internal.sha256 "$here/qcow2-internal.sha256"
    )
    for name in qcow2-internal.qcow2 qcow2-internal-base.qcow2 \
        qcow2-internal-overlay.qcow2; do
        store "$name"
    done
}

# LUKS volumes (luks_volume NAME HEADER_SPACE CRYPTSETUP_OPTION...): a 64 KiB
# FAT12 volume (label LUKSVOL: README.TXT, Docs/notes.txt; sectors of
# $fat_sector bytes, default 512; $fat_size bytes, default 64 KiB) encrypted in place
# by `cryptsetup reencrypt --encrypt` (offline, on a file: no device mapper,
# no root) with the password `secret`, then cut down by luks_trim.py (unused
# keyslot areas zeroed, the image ends after the volume). The payload is
# encrypted by cryptsetup, not by lcmd: the tests check lcmd against it.
luks_volume() {
    name=$1
    space=$2
    shift 2
    vol=$work/$name
    rm -f "$vol"
    truncate -s "${fat_size:-65536}" "$vol"
    mkfs.fat -F 12 -S "${fat_sector:-512}" -n LUKSVOL -i 4C554B53 "$vol" >/dev/null
    text_file README.TXT "hello from LUKS"
    text_file notes.txt "an encrypted note"
    mmd -i "$vol" ::/Docs
    mcopy -m -i "$vol" "$work/README.TXT" ::/README.TXT
    mcopy -m -i "$vol" "$work/notes.txt" ::/Docs/notes.txt
    truncate -s $((${fat_size:-65536} + space)) "$vol"
    printf secret | cryptsetup reencrypt --encrypt --batch-mode --disable-locks \
        --reduce-device-size "$space" --key-file - "$@" "$vol" >/dev/null 2>&1
}

luks_finish() {
    python3 "$here/luks_trim.py" "$work/$1" "${fat_size:-65536}"
    printf secret | cryptsetup open --test-passphrase --disable-locks --key-file - "$work/$1"
    store "$1"
}

# LUKS1: AES-CBC-ESSIV:SHA256 with a 128-bit key, PBKDF2-SHA1 (1000
# iterations), made as LUKS2 and converted (cryptsetup encrypts LUKS1 in place
# only through the device mapper); a second keyslot opens with `other`.
fixture_luks1_img() {
    need truncate mkfs.fat mmd mcopy cryptsetup python3 zstd
    luks_volume luks1.img 2097152 --type luks2 --cipher aes-cbc-essiv:sha256 --key-size 128 \
        --hash sha1 --pbkdf pbkdf2 --pbkdf-force-iterations 1000
    cryptsetup convert --type luks1 --batch-mode --disable-locks "$work/luks1.img"
    printf 'secret\nother' >"$work/keys"
    head -c 6 "$work/keys" >"$work/old"
    tail -c 5 "$work/keys" >"$work/new"
    cryptsetup luksAddKey --batch-mode --disable-locks --pbkdf-force-iterations 1000 \
        --key-file "$work/old" "$work/luks1.img" "$work/new"
    luks_finish luks1.img
}

# LUKS2: AES-XTS-plain64 with a 256-bit key (2 x 128), 512-byte sectors,
# PBKDF2-SHA512 (1000 iterations).
fixture_luks2_pbkdf2_img() {
    need truncate mkfs.fat mmd mcopy cryptsetup python3 zstd
    luks_volume luks2-pbkdf2.img 1048576 --type luks2 --cipher aes-xts-plain64 --key-size 256 \
        --hash sha512 --pbkdf pbkdf2 --pbkdf-force-iterations 1000 \
        --luks2-metadata-size 16k --luks2-keyslots-size 256k
    luks_finish luks2-pbkdf2.img
}

# LUKS2: AES-CBC-plain64 with a 128-bit key, 4096-byte sectors, Argon2id
# (32 KiB, 4 passes, 1 thread); the FAT volume has 4096-byte sectors too
# (cryptsetup refuses larger encryption sectors than the file system's), and
# 128 KiB to hold them.
fixture_luks2_argon2id_img() {
    need truncate mkfs.fat mmd mcopy cryptsetup python3 zstd
    fat_sector=4096
    fat_size=131072
    luks_volume luks2-argon2id.img 1048576 --type luks2 --cipher aes-cbc-plain64 --key-size 128 \
        --sector-size 4096 --pbkdf argon2id --pbkdf-memory 32 --pbkdf-force-iterations 4 \
        --pbkdf-parallel 1 --luks2-metadata-size 16k --luks2-keyslots-size 256k
    luks_finish luks2-argon2id.img
    unset fat_sector fat_size
}

# LUKS2 reencrypted to a cipher with a shorter key: made with cryptsetup's
# default AES-XTS-plain64 (512 bits), then `cryptsetup reencrypt --cipher
# aes-cbc-essiv:sha256 --key-size 256` (offline, on the file). The new
# keyslot keeps encrypting its area with AES-XTS-plain64 and a 512-bit key
# while the volume key it holds has 256 bits (keyslot key_size 32, area
# key_size 64), as cryptsetup writes it on a real volume.
fixture_luks2_reencrypted_img() {
    need truncate mkfs.fat mmd mcopy cryptsetup python3 zstd
    luks_volume luks2-reencrypted.img 2097152 --type luks2 --cipher aes-xts-plain64 --key-size 512 \
        --hash sha256 --pbkdf pbkdf2 --pbkdf-force-iterations 1000 \
        --luks2-metadata-size 16k --luks2-keyslots-size 1m
    printf secret | cryptsetup reencrypt --batch-mode --disable-locks --force-offline-reencrypt \
        --cipher aes-cbc-essiv:sha256 --key-size 256 --pbkdf pbkdf2 \
        --pbkdf-force-iterations 1000 --key-file - "$work/luks2-reencrypted.img" >/dev/null 2>&1
    cryptsetup luksDump --disable-locks --dump-json-metadata "$work/luks2-reencrypted.img" |
        python3 -I -c '
import json, sys
meta = json.load(sys.stdin)
segments = meta["segments"]
assert len(segments) == 1 and segments["0"]["encryption"] == "aes-cbc-essiv:sha256", segments
(slot,) = meta["keyslots"].values()
assert slot["key_size"] == 32 and slot["area"]["key_size"] == 64, slot
assert slot["area"]["encryption"] == "aes-xts-plain64", slot
assert not meta["config"].get("requirements"), meta["config"]
'
    luks_finish luks2-reencrypted.img
}

# Encrypted QCOW2 images made by qemu-img (never by lcmd) from one raw GPT
# disk (2 MiB, partition `secret` from 1 MiB to the backup GPT, FAT12 label
# `CRYPT`: README.TXT, Docs/notes.txt) with the password `secret`: LUKS
# (AES-128-XTS-plain64, PBKDF2 with QEMU's least iteration time; the key
# material is random, 128 KB) and the legacy AES (AES-128-CBC); 4 KiB
# clusters, so only the written sectors are stored (encrypted: random).
# Each is read back by qemu-img and compared with the raw disk.
fixture_qcow2_crypt() {
    need truncate parted mkfs.fat mmd mcopy qemu-img cmp zstd
    raw=$work/qcow2-crypt.raw
    truncate -s 2M "$raw"
    # The backup GPT takes the last 33 sectors.
    parted -s "$raw" mklabel gpt mkpart secret fat16 2048s 4062s 2>/dev/null
    mkfs.fat -F 12 -n CRYPT -i 1234ABCD --offset 2048 "$raw" 1000 >/dev/null 2>&1
    text_file README.TXT "hello from an encrypted QCOW2"
    text_file notes.txt "an encrypted note"
    mmd -i "$raw@@1M" ::/Docs
    mcopy -m -i "$raw@@1M" "$work/README.TXT" ::/README.TXT
    mcopy -m -i "$raw@@1M" "$work/notes.txt" ::/Docs/notes.txt
    secret="--object secret,id=key,data=secret"
    # shellcheck disable=SC2086
    qemu-img convert -q -f raw -O qcow2 $secret \
        -o encrypt.format=luks,encrypt.key-secret=key,encrypt.iter-time=1,encrypt.cipher-alg=aes-128,cluster_size=4096 \
        "$raw" "$work/qcow2-luks-gpt.qcow2"
    # shellcheck disable=SC2086
    qemu-img convert -q -f raw -O qcow2 $secret \
        -o encrypt.format=aes,encrypt.key-secret=key,cluster_size=4096 \
        "$raw" "$work/qcow2-aes-gpt.qcow2"
    for name in luks aes; do
        # shellcheck disable=SC2086
        qemu-img convert -q $secret --image-opts \
            "driver=qcow2,encrypt.format=$name,encrypt.key-secret=key,file.filename=$work/qcow2-$name-gpt.qcow2" \
            -O raw "$work/back.raw"
        cmp "$raw" "$work/back.raw"
        store "qcow2-$name-gpt.qcow2"
    done
}

# BitLocker volumes (Windows 7+ layout; no Linux tool writes them, so
# bitlocker_make.py does, from the format descriptions of libbde, cryptsetup
# and dislocker): a 40 KiB FAT12 volume (label BITLOCKER: README.TXT,
# Docs/notes.txt, BIG.TXT reaching past the 16 relocated sectors) encrypted
# with one method each, password `secret` unless said otherwise. Every one is
# checked with `cryptsetup bitlkDump`, `cryptsetup open --test-passphrase`
# (password protectors) and `dislocker-file` (decrypts to a file, no root):
# the decrypted volume must be the FAT volume followed by zeros (the
# relocated header and the metadata areas), for its encrypted part.
bitlocker_recovery=111111-222222-333333-444444-555555-666666-077770-088880
bitlocker_volume() {
    name=$1
    shift
    python3 "$here/bitlocker_make.py" "$work/bitlocker.fat" "$work/$name" "$@"
    cryptsetup bitlkDump "$work/$name" >/dev/null
}

# Checks the volume $1 with dislocker-file option $2: the first $3 bytes
# (default: the whole FAT volume) must be the FAT volume, the rest zeros.
# $4 is `-s` for a volume whose conversion is not complete (dislocker
# refuses those otherwise).
bitlocker_check() {
    rm -f "$work/decrypted"
    dislocker-file ${4:-} -V "$work/$1" "$2" "$work/decrypted" >/dev/null
    size=$(wc -c <"$work/bitlocker.fat")
    check=${3:-$size}
    head -c "$check" "$work/decrypted" | cmp -s -n "$check" - "$work/bitlocker.fat" || {
        echo "generate.sh: dislocker-file $2 does not decrypt $1 to its FAT volume" >&2
        exit 1
    }
    [ "$(tail -c +$((size + 1)) "$work/decrypted" | tr -d '\0' | wc -c)" = 0 ] || {
        echo "generate.sh: $1 has data after its FAT volume" >&2
        exit 1
    }
}

bitlocker_password() {
    printf %s "$2" | cryptsetup open --type bitlk --test-passphrase --disable-locks \
        --key-file - "$work/$1"
}

# cryptsetup activates only volumes whose conversion is complete (FVE state
# 4): it must refuse the volume $1 (encrypting, decrypting or paused), which
# also checks where the state fields lie.
bitlocker_incomplete() {
    if bitlocker_password "$1" "$2" 2>/dev/null; then
        echo "generate.sh: cryptsetup activates $1, whose conversion is not complete" >&2
        exit 1
    fi
}

fixture_bitlocker() {
    need truncate mkfs.fat mmd mcopy seq cryptsetup dislocker-file python3 zstd
    fat=$work/bitlocker.fat
    rm -f "$fat"
    truncate -s 40K "$fat"
    mkfs.fat -F 12 -S 512 -s 1 -r 16 -n BITLOCKER -i 42444531 "$fat" >/dev/null
    text_file README.TXT "hello from BitLocker"
    text_file notes.txt "an encrypted note"
    seq 1 2000 >"$work/BIG.TXT"
    touch -t "$stamp" "$work/BIG.TXT"
    mmd -i "$fat" ::/Docs
    mcopy -m -i "$fat" "$work/README.TXT" ::/README.TXT
    mcopy -m -i "$fat" "$work/notes.txt" ::/Docs/notes.txt
    mcopy -m -i "$fat" "$work/BIG.TXT" ::/BIG.TXT
    # AES-XTS-128, a password and a recovery password protector.
    bitlocker_volume bitlocker-xts128.img --method xts128 --password secret \
        --recovery "$bitlocker_recovery"
    bitlocker_password bitlocker-xts128.img secret
    bitlocker_password bitlocker-xts128.img "$bitlocker_recovery"
    bitlocker_check bitlocker-xts128.img -usecret
    bitlocker_check bitlocker-xts128.img "-p$bitlocker_recovery"
    # AES-CBC-256 with the Elephant diffuser (Windows 7).
    bitlocker_volume bitlocker-elephant256.img --method elephant256 --password secret
    bitlocker_password bitlocker-elephant256.img secret
    bitlocker_check bitlocker-elephant256.img -usecret
    # Partly encrypted (only below 20 KiB; the relocated header lies above,
    # in plain), being encrypted: AES-XTS-256.
    bitlocker_volume bitlocker-xts256-partial.img --method xts256 --password secret \
        --encrypted 20480 --state encrypting
    bitlocker_incomplete bitlocker-xts256-partial.img secret
    bitlocker_check bitlocker-xts256-partial.img -usecret 20480 -s
    # Encrypted below 16 KiB only (the rest plain, to keep them small):
    # AES-CBC-128 with Elephant (its encryption paused), AES-CBC-256 (being
    # decrypted).
    for pair in elephant128:paused cbc256:decrypting; do
        method=${pair%:*}
        bitlocker_volume "bitlocker-$method-partial.img" --method "$method" \
            --password secret --encrypted 16384 --state "${pair#*:}"
        bitlocker_incomplete "bitlocker-$method-partial.img" secret
        bitlocker_check "bitlocker-$method-partial.img" -usecret 16384 -s
    done
    # BitLocker To Go layout, AES-CBC-128, suspended: a clear key protector.
    bitlocker_volume bitlocker-cbc128-clear.img --method cbc128 --clear-key --to-go
    bitlocker_check bitlocker-cbc128-clear.img -c
    # BitLocker To Go layout, AES-CBC-128, fully encrypted, a password.
    bitlocker_volume bitlocker-cbc128-togo.img --method cbc128 --password secret --to-go
    bitlocker_password bitlocker-cbc128-togo.img secret
    bitlocker_check bitlocker-cbc128-togo.img -usecret
    for name in bitlocker-xts128.img bitlocker-elephant256.img bitlocker-xts256-partial.img \
        bitlocker-elephant128-partial.img bitlocker-cbc256-partial.img \
        bitlocker-cbc128-clear.img bitlocker-cbc128-togo.img; do
        store "$name"
    done
}

# VDI images encrypted as VirtualBox encrypts them (VirtualBox is not in the
# dev container): vdi_crypt.py writes a normal VDI of a raw GPT disk (2 MiB,
# partition `secret` from 1 MiB to the backup GPT, FAT12 label `CRYPT`:
# README.TXT, Docs/notes.txt), encrypts it with AES-XTS under a random key
# and writes the machine file `vdi-crypt.vbox` with the key stores (password
# `secret`), following the VirtualBox sources (see the script); then it
# decrypts both by a second code path and compares them with the raw disk.
# Its VDI writer is checked by qemu-img first. Blocks of 512 and 4096 bytes:
# only the written sectors are stored (encrypted: random).
fixture_vdi_crypt() {
    need truncate parted mkfs.fat mmd mcopy qemu-img cmp zstd python3
    raw=$work/vdi-crypt.raw
    truncate -s 2M "$raw"
    parted -s "$raw" mklabel gpt mkpart secret fat16 2048s 4062s 2>/dev/null
    mkfs.fat -F 12 -n CRYPT -i 4321DCBA --offset 2048 "$raw" 1000 >/dev/null 2>&1
    text_file README.TXT "hello from an encrypted VDI"
    text_file notes.txt "an encrypted note"
    mmd -i "$raw@@1M" ::/Docs
    mcopy -m -i "$raw@@1M" "$work/README.TXT" ::/README.TXT
    mcopy -m -i "$raw@@1M" "$work/notes.txt" ::/Docs/notes.txt
    python3 -I "$here/vdi_crypt.py" --plain "$raw" "$work/plain.vdi"
    qemu-img convert -q -f vdi -O raw "$work/plain.vdi" "$work/back.raw"
    cmp "$raw" "$work/back.raw"
    (cd "$work" && python3 -I "$here/vdi_crypt.py" vdi-crypt.raw vdi-crypt.vbox secret \
        vdi-xts256.vdi:AES-XTS256-PLAIN64:512:crlf vdi-xts128.vdi:AES-XTS128-PLAIN64:4096)
    store vdi-xts256.vdi
    store vdi-xts128.vdi
    store vdi-crypt.vbox
}

# LVM2 physical volumes written by lvm_make.py (pvcreate and lvcreate need
# root and the device mapper; see the script), each PV checked with
# `pvck --dump headers` and `pvck --dump metadata` (no CHECK line, the VG
# found) and its metadata text with lvm2's parser (lvmconfig). Extents of 64 KiB (16 KiB in the LUKS image), metadata areas at
# 4 KiB, extents from 64 KiB (16 KiB).
lvm_check() {
    # $1: image, $2: PV offset in bytes, $3: PV size in bytes, $4: VG name
    dd if="$work/$1" of="$work/pv.check" bs=512 skip=$(($2 / 512)) count=$(($3 / 512)) \
        status=none
    out=$(pvck --dump headers "$work/pv.check" 2>&1; pvck --dump metadata "$work/pv.check" 2>&1)
    if echo "$out" | grep -q CHECK || ! echo "$out" | grep -q "vgname $4 seqno 2"; then
        echo "$out" >&2
        echo "generate.sh: pvck refuses the PV of $1 at $2" >&2
        exit 1
    fi
    # The metadata text parses with lvm2's own config parser (lvmconfig reads
    # it as lvm.conf).
    rm -rf "$work/lvm.conf.d"
    mkdir "$work/lvm.conf.d"
    pvck --dump metadata -f "$work/lvm.conf.d/lvm.conf" "$work/pv.check" >/dev/null 2>&1
    LVM_SYSTEM_DIR=$work/lvm.conf.d lvmconfig "$4/logical_volumes" >/dev/null 2>&1 || {
        echo "generate.sh: lvm2 cannot parse the metadata of $1 at $2" >&2
        exit 1
    }
}

# lvm-gpt.img: a 4 MiB GPT disk: partition 1 (FAT12 `BOOT`, 512 KiB) and
# partition 2 (2 MiB, type Linux LVM) holding the PV of VG `vg0`, whose newest
# metadata copy wraps around the end of the metadata area: LV `root` (ext4,
# 1 MiB, linear: README.TXT, Docs/notes.txt), LV `data` (FAT12 `LVMDATA`,
# 512 KiB in two segments: DATA.TXT), LV `pool` (type thin-pool, refused) with
# its hidden `pool_tmeta` and `pool_tdata`.
fixture_lvm_gpt_img() {
    need truncate parted mkfs.fat mcopy mkfs.ext4 python3 pvck lvmconfig zstd
    disk=$work/lvm-gpt.img
    rm -f "$disk"
    truncate -s 4M "$disk"
    parted -s "$disk" mklabel gpt mkpart '""' 2048s 3071s mkpart '""' 3072s 7167s \
        set 2 lvm on 2>/dev/null
    mkfs.fat -F 12 -n BOOT -i 0B007000 --offset 2048 "$disk" 512 >/dev/null 2>&1
    rm -rf "$work/root.tree"
    mkdir -p "$work/root.tree/Docs"
    printf 'hello from LVM\n' >"$work/root.tree/README.TXT"
    printf 'a note on a logical volume\n' >"$work/root.tree/Docs/notes.txt"
    touch -t "$stamp" "$work/root.tree/README.TXT" "$work/root.tree/Docs/notes.txt" \
        "$work/root.tree/Docs" "$work/root.tree"
    rm -f "$work/root.ext4" "$work/data.fat"
    truncate -s 1M "$work/root.ext4"
    mkfs.ext4 -q -b 1024 -O ^has_journal -N 32 -L root -U 6c636d64-6c76-6d00-0000-000000000001 \
        -E root_owner=0:0 -d "$work/root.tree" "$work/root.ext4"
    truncate -s 512K "$work/data.fat"
    mkfs.fat -F 12 -n LVMDATA -i 4C564D31 "$work/data.fat" >/dev/null
    text_file DATA.TXT "data on a logical volume in two segments"
    mcopy -m -i "$work/data.fat" "$work/DATA.TXT" ::/DATA.TXT
    cat >"$work/lvm-gpt.json" <<JSON
{"image": "$disk", "vg": "vg0", "seed": "lcmd-vg0", "extent_size": 128,
 "mda_size": 61440, "pe_start": 128, "wrap": true,
 "pvs": [{"name": "pv0", "offset": 1572864, "size": 2097152}],
 "lvs": [
  {"name": "root", "data": "$work/root.ext4",
   "segments": [{"start": 0, "count": 16, "stripes": [["pv0", 0]]}]},
  {"name": "data", "data": "$work/data.fat",
   "segments": [{"start": 0, "count": 4, "stripes": [["pv0", 17]]},
                {"start": 4, "count": 4, "stripes": [["pv0", 22]]}]},
  {"name": "pool", "segments": [{"start": 0, "count": 1, "type": "thin-pool",
   "extra": {"metadata": "\"pool_tmeta\"", "pool": "\"pool_tdata\"",
             "transaction_id": "0", "chunk_size": "128", "zero_new_blocks": "1"}}]},
  {"name": "pool_tmeta", "visible": false,
   "segments": [{"start": 0, "count": 1, "stripes": [["pv0", 26]]}]},
  {"name": "pool_tdata", "visible": false,
   "segments": [{"start": 0, "count": 1, "stripes": [["pv0", 27]]}]}
 ]}
JSON
    python3 -I "$here/lvm_make.py" "$work/lvm-gpt.json"
    lvm_check lvm-gpt.img 1572864 2097152 vg0
    store lvm-gpt.img
}

# lvm-striped.img: a 4 MiB GPT disk with two partitions of 1088 KiB, each the
# PV of VG `vg1`: LV `stripes` (FAT12 `STRIPES`, 1 MiB striped over both PVs
# in chunks of 16 KiB: README.TXT, NUMBERS.TXT of 108894 bytes crossing many
# chunks) and LV `spanned` (FAT12 `SPANNED`, 512 KiB, one segment on each
# PV: SPANNED.TXT).
fixture_lvm_striped_img() {
    need truncate parted mkfs.fat mcopy python3 pvck lvmconfig zstd
    disk=$work/lvm-striped.img
    rm -f "$disk" "$work/stripes.fat" "$work/spanned.fat"
    truncate -s 4M "$disk"
    parted -s "$disk" mklabel gpt mkpart '""' 2048s 4223s mkpart '""' 4224s 6399s \
        set 1 lvm on set 2 lvm on 2>/dev/null
    truncate -s 1M "$work/stripes.fat"
    mkfs.fat -F 12 -n STRIPES -i 53545250 "$work/stripes.fat" >/dev/null
    text_file README.TXT "hello from a striped LV"
    seq 1 20000 >"$work/NUMBERS.TXT"
    touch -t "$stamp" "$work/NUMBERS.TXT"
    mcopy -m -i "$work/stripes.fat" "$work/README.TXT" "$work/NUMBERS.TXT" ::/
    truncate -s 512K "$work/spanned.fat"
    mkfs.fat -F 12 -n SPANNED -i 5350414E "$work/spanned.fat" >/dev/null
    text_file SPANNED.TXT "one segment on each physical volume"
    mcopy -m -i "$work/spanned.fat" "$work/SPANNED.TXT" ::/
    cat >"$work/lvm-striped.json" <<JSON
{"image": "$disk", "vg": "vg1", "seed": "lcmd-vg1", "extent_size": 128,
 "mda_size": 61440, "pe_start": 128,
 "pvs": [{"name": "pv0", "offset": 1048576, "size": 1114112},
         {"name": "pv1", "offset": 2162688, "size": 1114112}],
 "lvs": [
  {"name": "stripes", "data": "$work/stripes.fat",
   "segments": [{"start": 0, "count": 16, "stripe_size": 32,
                 "stripes": [["pv0", 0], ["pv1", 0]]}]},
  {"name": "spanned", "data": "$work/spanned.fat",
   "segments": [{"start": 0, "count": 4, "stripes": [["pv0", 8]]},
                {"start": 4, "count": 4, "stripes": [["pv1", 8]]}]}
 ]}
JSON
    python3 -I "$here/lvm_make.py" "$work/lvm-striped.json"
    lvm_check lvm-striped.img 1048576 1114112 vg1
    lvm_check lvm-striped.img 2162688 1114112 vg1
    store lvm-striped.img
}

# lvm-exfat.img: lvm-striped.img's layout with VG `vg2` and one LV `exfat`
# (an empty exFAT volume labelled `LVEXFAT`, 1 MiB striped over both PVs in
# chunks of 16 KiB): writes into exFAT on a logical volume.
fixture_lvm_exfat_img() {
    need truncate parted mkfs.exfat fsck.exfat python3 pvck lvmconfig zstd
    disk=$work/lvm-exfat.img
    rm -f "$disk" "$work/lv.exfat"
    truncate -s 4M "$disk"
    parted -s "$disk" mklabel gpt mkpart '""' 2048s 4223s mkpart '""' 4224s 6399s \
        set 1 lvm on set 2 lvm on 2>/dev/null
    truncate -s 1M "$work/lv.exfat"
    mkfs.exfat -q -b 64K -c 4K -L LVEXFAT "$work/lv.exfat" >/dev/null
    fsck.exfat -n "$work/lv.exfat" >/dev/null
    cat >"$work/lvm-exfat.json" <<JSON
{"image": "$disk", "vg": "vg2", "seed": "lcmd-vg2", "extent_size": 128,
 "mda_size": 61440, "pe_start": 128,
 "pvs": [{"name": "pv0", "offset": 1048576, "size": 1114112},
         {"name": "pv1", "offset": 2162688, "size": 1114112}],
 "lvs": [
  {"name": "exfat", "data": "$work/lv.exfat",
   "segments": [{"start": 0, "count": 16, "stripe_size": 32,
                 "stripes": [["pv0", 0], ["pv1", 0]]}]}
 ]}
JSON
    python3 -I "$here/lvm_make.py" "$work/lvm-exfat.json"
    lvm_check lvm-exfat.img 1048576 1114112 vg2
    lvm_check lvm-exfat.img 2162688 1114112 vg2
    store lvm-exfat.img
}

# lvm-luks.img: the layout of Ubuntu's "encrypted LVM" install, small: a
# 3 MiB GPT disk whose partition 1 is a LUKS2 volume (AES-XTS-plain64,
# 256-bit key, PBKDF2-SHA256 1000 iterations, password `secret`; encrypted by
# `cryptsetup reencrypt --encrypt` on a file, cut down by luks_trim.py)
# holding the PV of VG `ubuntu-vg` with LV `ubuntu-lv` (ext4, 64 KiB:
# README.TXT, Docs/notes.txt). The plain PV is checked by pvck before it is
# encrypted.
fixture_lvm_luks_img() {
    need truncate parted mkfs.ext4 python3 pvck lvmconfig cryptsetup zstd
    plain=$work/lvm-luks.pv
    rm -f "$plain" "$work/ubuntu.ext4"
    truncate -s 81920 "$plain"
    rm -rf "$work/root.tree"
    mkdir -p "$work/root.tree/Docs"
    printf 'hello from LUKS and LVM\n' >"$work/root.tree/README.TXT"
    printf 'one password opens both\n' >"$work/root.tree/Docs/notes.txt"
    touch -t "$stamp" "$work/root.tree/README.TXT" "$work/root.tree/Docs/notes.txt" \
        "$work/root.tree/Docs" "$work/root.tree"
    truncate -s 64K "$work/ubuntu.ext4"
    mkfs.ext4 -q -b 1024 -O ^has_journal -N 16 -L ubuntu -U 6c636d64-6c76-6d00-0000-000000000002 \
        -E root_owner=0:0 -d "$work/root.tree" "$work/ubuntu.ext4"
    cat >"$work/lvm-luks.json" <<JSON
{"image": "$plain", "vg": "ubuntu-vg", "seed": "lcmd-ubuntu-vg", "extent_size": 32,
 "mda_size": 12288, "pe_start": 32,
 "pvs": [{"name": "pv0", "offset": 0, "size": 81920}],
 "lvs": [{"name": "ubuntu-lv", "data": "$work/ubuntu.ext4",
          "segments": [{"start": 0, "count": 4, "stripes": [["pv0", 0]]}]}]}
JSON
    python3 -I "$here/lvm_make.py" "$work/lvm-luks.json"
    lvm_check lvm-luks.pv 0 81920 ubuntu-vg
    truncate -s $((81920 + 1048576)) "$plain"
    printf secret | cryptsetup reencrypt --encrypt --batch-mode --disable-locks \
        --reduce-device-size 1048576 --key-file - --type luks2 --cipher aes-xts-plain64 \
        --key-size 256 --hash sha256 --pbkdf pbkdf2 --pbkdf-force-iterations 1000 \
        --luks2-metadata-size 16k --luks2-keyslots-size 256k "$plain" >/dev/null 2>&1
    python3 "$here/luks_trim.py" "$plain" 81920
    printf secret | cryptsetup open --test-passphrase --disable-locks --key-file - "$plain"
    disk=$work/lvm-luks.img
    rm -f "$disk"
    truncate -s 3M "$disk"
    end=$((2048 + $(wc -c <"$plain") / 512 - 1))
    parted -s "$disk" mklabel gpt mkpart '""' 2048s "${end}s" 2>/dev/null
    dd if="$plain" of="$disk" bs=512 seek=2048 conv=notrunc status=none
    store lvm-luks.img
}

# lvm-raid.img: an 8 MiB GPT disk with four partitions of 1568 KiB, each a PV
# of VG `vg3` (16 KiB extents, 256 KiB metadata areas): every RAID and mirror
# segment type of lvm2 with leg N on PV N, written by lvm_make.py the way
# dm-raid and dm-mirror lay them out (chunks of 4 KiB, dm-raid superblocks in
# sync, mirror logs all in sync). `pat_<type>` volumes hold lvm_make.py's
# pattern (4 KiB units: "<name> <unit>" and a fill byte per unit); `fat_raid1`
# (128 KiB, 2 legs), `fat_raid5` (raid5_ls, 144 KiB, 4 legs), `fat_raid6`
# (raid6_zr, 128 KiB, 4 legs) and `fat_mirror` (128 KiB, 2 legs and a log)
# are FAT12 volumes labelled like their names holding NUMBERS.TXT (1 to
# 2000); `linear3` is a linear pattern volume on PV 3.
fixture_lvm_raid_img() {
    need truncate parted mkfs.fat mcopy python3 pvck lvmconfig zstd
    disk=$work/lvm-raid.img
    rm -f "$disk"
    truncate -s 8M "$disk"
    parted -s "$disk" mklabel gpt mkpart '""' 2048s 5183s mkpart '""' 5184s 8319s \
        mkpart '""' 8320s 11455s mkpart '""' 11456s 14591s \
        set 1 lvm on set 2 lvm on set 3 lvm on set 4 lvm on 2>/dev/null
    seq 1 2000 >"$work/NUMBERS.TXT"
    touch -t "$stamp" "$work/NUMBERS.TXT"
    for spec in fat_raid1:128 fat_raid5:144 fat_raid6:128 fat_mirror:128; do
        name=${spec%%:*}
        rm -f "$work/$name.fat"
        truncate -s "${spec#*:}K" "$work/$name.fat"
        label=$(echo "$name" | tr a-z A-Z | cut -c1-11)
        mkfs.fat -F 12 -n "$label" -i 4C564D52 "$work/$name.fat" >/dev/null
        mcopy -m -i "$work/$name.fat" "$work/NUMBERS.TXT" ::/
    done
    python3 -I - "$work" "$disk" >"$work/lvm-raid.json" <<'PY'
import json, sys
work, disk = sys.argv[1], sys.argv[2]
pvs = [{"name": f"pv{n}", "offset": (1 << 20) + n * 1568 * 1024, "size": 1568 * 1024}
       for n in range(4)]
free = [0, 0, 0, 0]
lvs = []

def linear(name, pv, count, **extra):
    lvs.append({"name": name, "visible": extra.pop("visible", False),
                "segments": [{"start": 0, "count": count, "stripes": [[f"pv{pv}", free[pv]]]}],
                **extra})
    free[pv] += count

def raid(name, kind, legs, count, leg, meta=True, **extra):
    raids = []
    for n in range(legs):
        if meta:
            linear(f"{name}_rmeta_{n}", n, 1)
        linear(f"{name}_rimage_{n}", n, leg)
        raids.append([f"{name}_rmeta_{n}", f"{name}_rimage_{n}"] if meta else f"{name}_rimage_{n}")
    segment = {"start": 0, "count": count, "type": kind, "raids": raids}
    if kind != "raid1":
        segment["stripe_size"] = 8
    if kind == "raid10":
        segment["data_copies"] = 2
    lvs.append({"name": name, "segments": [segment], **extra})

def mirror(name, count, log_pv, **extra):
    for n in (2, 3):
        linear(f"{name}_mimage_{n - 2}", n, count)
    linear(f"{name}_mlog", log_pv, 1)
    lvs.append({"name": name, "segments": [{
        "start": 0, "count": count, "type": "mirror", "region_size": 16,
        "mirror_log": f"{name}_mlog",
        "mirrors": [[f"{name}_mimage_0", 0], [f"{name}_mimage_1", 0]]}], **extra})

raid("pat_raid0", "raid0", 4, 8, 2, meta=False, pattern=True)
raid("pat_raid0_meta", "raid0_meta", 4, 8, 2, pattern=True)
raid("pat_raid1", "raid1", 2, 2, 2, pattern=True)
raid("pat_raid10", "raid10", 4, 4, 2, pattern=True)
for kind in ["raid4", "raid5_n", "raid5_ls", "raid5_rs", "raid5_la", "raid5_ra"]:
    raid(f"pat_{kind}", kind, 4, 6, 2, pattern=True)
for kind in ["raid6_zr", "raid6_nr", "raid6_nc", "raid6_n_6", "raid6_ls_6", "raid6_rs_6",
             "raid6_la_6", "raid6_ra_6"]:
    raid(f"pat_{kind}", kind, 4, 4, 2, pattern=True)
mirror("pat_mirror", 4, 0, pattern=True)
raid("fat_raid1", "raid1", 2, 8, 8, data=f"{work}/fat_raid1.fat")
raid("fat_raid5", "raid5_ls", 4, 9, 3, data=f"{work}/fat_raid5.fat")
raid("fat_raid6", "raid6_zr", 4, 8, 4, data=f"{work}/fat_raid6.fat")
mirror("fat_mirror", 8, 1, data=f"{work}/fat_mirror.fat")
linear("linear3", 3, 2, visible=True, pattern=True)
assert max(free) <= 80, free
json.dump({"image": disk, "vg": "vg3", "seed": "lcmd-vg3", "extent_size": 32,
           "mda_size": 262144, "pe_start": 576, "pvs": pvs, "lvs": lvs}, sys.stdout)
PY
    python3 -I "$here/lvm_make.py" "$work/lvm-raid.json"
    for n in 0 1 2 3; do
        lvm_check lvm-raid.img $((1048576 + n * 1605632)) 1605632 vg3
    done
    store lvm-raid.img
}

# lvm-thin.img: a 5 MiB GPT disk whose partition 1 (3 MiB) is the PV of VG
# `vg4` (64 KiB extents): the thin pool `pool` (64 KiB blocks; `pool_tmeta`
# 64 KiB written by thin_restore and checked by thin_check and thin_dump,
# `pool_tdata` 512 KiB) with `thin1` (FAT12 `THIN1`, 1 MiB of which only the
# blocks that are not all zeros are mapped: README.TXT, BLOCKS.TXT of
# 200000 bytes) and `thin2` (a later copy of thin1 with NEW.TXT: the
# unchanged blocks shared), and an old-style snapshot: the origin `base`
# (FAT12 `BASE`, 256 KiB, linear: README.TXT changed and NOW.TXT added after
# the snapshot) and `snap` (64 KiB in chunks of 4 KiB) that shows `base` as
# it was (README.TXT, THEN.TXT): as lvcreate -s leaves it, `snap` is the
# hidden COW store and the visible `snapshot0` the snapshot segment over it;
# `zeros` is of type zero.
fixture_lvm_thin_img() {
    need truncate parted mkfs.fat mcopy mdel python3 pvck lvmconfig thin_restore thin_check \
        thin_dump zstd
    disk=$work/lvm-thin.img
    rm -f "$disk" "$work/thin1.fat" "$work/thin2.fat" "$work/base.fat" "$work/then.fat"
    truncate -s 5M "$disk"
    parted -s "$disk" mklabel gpt mkpart '""' 2048s 8191s set 1 lvm on 2>/dev/null
    truncate -s 1M "$work/thin1.fat"
    mkfs.fat -F 12 -n THIN1 -i 5448494E "$work/thin1.fat" >/dev/null
    text_file README.TXT "hello from a thin volume"
    yes "a block of a thin volume" | head -c 200000 >"$work/BLOCKS.TXT"
    touch -t "$stamp" "$work/BLOCKS.TXT"
    mcopy -m -i "$work/thin1.fat" "$work/README.TXT" "$work/BLOCKS.TXT" ::/
    cp "$work/thin1.fat" "$work/thin2.fat"
    text_file NEW.TXT "written to the thin snapshot"
    mcopy -m -i "$work/thin2.fat" "$work/NEW.TXT" ::/
    truncate -s 256K "$work/then.fat"
    mkfs.fat -F 12 -n BASE -i 42415345 "$work/then.fat" >/dev/null
    text_file README.TXT "the origin as the snapshot keeps it"
    text_file THEN.TXT "only in the snapshot"
    mcopy -m -i "$work/then.fat" "$work/README.TXT" "$work/THEN.TXT" ::/
    cp "$work/then.fat" "$work/base.fat"
    text_file README.TXT "the origin after the snapshot"
    text_file NOW.TXT "written after the snapshot"
    mdel -i "$work/base.fat" ::/THEN.TXT
    mcopy -o -m -i "$work/base.fat" "$work/README.TXT" "$work/NOW.TXT" ::/
    cat >"$work/lvm-thin.json" <<JSON
{"image": "$disk", "vg": "vg4", "seed": "lcmd-vg4", "extent_size": 128,
 "mda_size": 61440, "pe_start": 128,
 "pvs": [{"name": "pv0", "offset": 1048576, "size": 3145728}],
 "lvs": [
  {"name": "pool", "segments": [{"start": 0, "count": 8, "type": "thin-pool",
   "metadata": "pool_tmeta", "pool": "pool_tdata", "transaction_id": 2, "chunk_size": 128}]},
  {"name": "pool_tmeta", "visible": false,
   "segments": [{"start": 0, "count": 1, "stripes": [["pv0", 0]]}]},
  {"name": "pool_tdata", "visible": false,
   "segments": [{"start": 0, "count": 8, "stripes": [["pv0", 1]]}]},
  {"name": "thin1", "data": "$work/thin1.fat",
   "segments": [{"start": 0, "count": 16, "type": "thin", "thin_pool": "pool", "device_id": 1}]},
  {"name": "thin2", "data": "$work/thin2.fat",
   "segments": [{"start": 0, "count": 16, "type": "thin", "thin_pool": "pool", "device_id": 2,
                 "transaction_id": 1}]},
  {"name": "base", "data": "$work/base.fat",
   "segments": [{"start": 0, "count": 4, "stripes": [["pv0", 9]]}]},
  {"name": "snap", "visible": false,
   "segments": [{"start": 0, "count": 1, "stripes": [["pv0", 13]]}]},
  {"name": "snapshot0", "snapshot_data": "$work/then.fat",
   "segments": [{"start": 0, "count": 4, "type": "snapshot", "origin": "base",
                 "cow_store": "snap", "chunk_size": 8}]},
  {"name": "zeros", "segments": [{"start": 0, "count": 1, "type": "zero"}]}
 ]}
JSON
    python3 -I "$here/lvm_make.py" "$work/lvm-thin.json"
    lvm_check lvm-thin.img 1048576 3145728 vg4
    # The pool metadata (extent 0 of the PV) with the thin tools.
    dd if="$disk" of="$work/pool.meta" bs=65536 skip=17 count=1 status=none
    thin_check "$work/pool.meta" >/dev/null 2>&1 || {
        thin_check "$work/pool.meta" >&2
        echo "generate.sh: thin_check refuses the pool metadata of lvm-thin.img" >&2
        exit 1
    }
    thin_dump "$work/pool.meta" | grep -q 'dev_id="2"' || {
        echo "generate.sh: thin_dump does not list the thin volumes of lvm-thin.img" >&2
        exit 1
    }
    store lvm-thin.img
}

# QCOW2 images with lazy refcounts that were not closed cleanly (the dirty
# bit, stale refcounts), made from the committed qcow2-mbr.img: qemu-io
# writes into the unused space before the FAT partition and then aborts
# (`abort`: the process dies before it closes the image), so the new
# clusters are in the L2 tables but not counted. qcow2-dirty-snapshots.qcow2
# has two internal snapshots taken between writes, and the aborted writes
# copy clusters and the L2 table shared with them: stale counts both too low
# and too high. `qemu-img check` reports errors for both (that is the point);
# `qemu-img check -r all` repairs them without changing the disk.
fixture_qcow2_dirty() {
    need zstd qemu-img qemu-io cmp
    zstd -d -q -f -o "$work/qcow2-mbr.img" "$here/qcow2-mbr.img.zst"
    lazy() {
        qemu-img convert -q -f raw -O qcow2 -o compat=1.1,lazy_refcounts=on \
            "$work/qcow2-mbr.img" "$1"
    }
    crash() {
        image=$1
        shift
        # qemu-io aborts (SIGABRT): its exit status is not 0.
        qemu-io -f qcow2 "$@" -c abort "$image" >/dev/null 2>&1 || true
    }
    image=$work/qcow2-dirty.qcow2
    lazy "$image"
    crash "$image" -c "write -q -P 0x5A 512k 64k" -c "write -q -P 0x33 704k 32k"
    image=$work/qcow2-dirty-snapshots.qcow2
    lazy "$image"
    qemu-io -f qcow2 -c "write -q -P 0x5A 512k 64k" "$image" >/dev/null
    qemu-img snapshot -c one "$image"
    qemu-io -f qcow2 -c "write -q -P 0x6B 576k 64k" "$image" >/dev/null
    qemu-img snapshot -c two "$image"
    crash "$image" -c "write -q -P 0xA5 512k 32k" -c "write -q -P 0x77 704k 64k"
    for name in qcow2-dirty.qcow2 qcow2-dirty-snapshots.qcow2; do
        image=$work/$name
        # The dirty bit is set, and the refcounts are wrong.
        [ "$(od -An -tx1 -j79 -N1 "$image" | tr -d ' ')" = 01 ] || {
            echo "generate.sh: $name is not dirty" >&2
            exit 1
        }
        if qemu-img check -q "$image" >/dev/null 2>&1; then
            echo "generate.sh: $name has exact refcounts" >&2
            exit 1
        fi
        cp "$image" "$work/repaired.qcow2"
        qemu-img check -q -r all "$work/repaired.qcow2" >/dev/null 2>&1
        qemu-img convert -f qcow2 -O raw "$image" "$work/dirty.raw"
        qemu-img convert -f qcow2 -O raw "$work/repaired.qcow2" "$work/repaired.raw"
        cmp -s "$work/dirty.raw" "$work/repaired.raw"
        store "$name"
    done
}

# The tree of the SquashFS fixtures in $work/squash-tree (made once): text in
# several blocks (Numbers.txt) and in fragments (README.TXT, Docs/...), data
# that does not compress (random.bin), x86 calls that the BCJ filter of xz
# helps (calls.bin), a file with holes (sparse.bin), an empty file and folder, a program,
# a hard link, links that stay inside and that leave the image, and a folder
# of 600 files (Many: its listing needs a directory index).
squash_tree() {
    [ -e "$work/squash-tree" ] && return
    need mksquashfs unsquashfs python3 seq truncate sha256sum zstd
    tree=$work/squash-tree
    mkdir -p "$tree/Docs/Deep/Deeper" "$tree/Empty folder" "$tree/Many" "$tree/bin"
    echo "hello from mksquashfs" >"$tree/README.TXT"
    echo "a long name, stored in a fragment" >"$tree/Docs/Long file name.txt"
    echo "down here" >"$tree/Docs/Deep/Deeper/leaf.txt"
    seq 1 25000 >"$tree/Numbers.txt"
    : >"$tree/empty.txt"
    printf '#!/bin/sh\necho hello\n' >"$tree/bin/hello"
    chmod 755 "$tree/bin/hello"
    chmod 600 "$tree/README.TXT"
    python3 -I - "$tree" <<'EOF'
import random, struct, sys
tree = sys.argv[1]
source = random.Random(531)
with open(f"{tree}/random.bin", "wb") as file:
    file.write(source.randbytes(9000))
with open(f"{tree}/calls.bin", "wb") as file:
    code = bytearray()
    while len(code) < 40000:
        code += bytes([0x55, 0x48, 0x89, 0xE5][: source.randrange(1, 5)])
        code += b"\xe8" + struct.pack("<i", 0x3000 - (len(code) + 5))
    file.write(code)
for number in range(1, 601):
    with open(f"{tree}/Many/file number {number:04}.txt", "w") as file:
        file.write("one of many\n")
EOF
    truncate -s 1M "$tree/sparse.bin"
    printf 'middle' | dd of="$tree/sparse.bin" bs=1 seek=524288 conv=notrunc status=none
    truncate -s 1200000 "$tree/sparse.bin"
    ln "$tree/Numbers.txt" "$tree/Docs/hard link.txt"
    ln -s README.TXT "$tree/link"
    ln -s "../README.TXT" "$tree/Docs/up"
    ln -s /etc/passwd "$tree/absolute"
    ln -s ../../outside "$tree/Docs/escape"
}

# Packs the tree as $work/$1 with the mksquashfs options after it: all
# owned by 1000:100 but the device nodes, which are pseudo files (no root
# needed), all times $stamp.
squash() {
    out=$work/$1
    shift
    seconds=$(date -d "2024-01-02 03:04:06" +%s)
    mksquashfs "$work/squash-tree" "$out" -noappend -quiet -no-progress -processors 1 \
        -mkfs-time "$seconds" -all-time "$seconds" -force-uid 1000 -force-gid 100 \
        -p "dev d 755 0 0" -p "dev/null c 666 0 0 1 3" -p "dev/disk b 660 0 6 8 300" \
        -p "dev/pipe i 644 0 0 f" -p "dev/socket i 644 0 0 s" \
        -p "README.TXT x user.comment=a comment" "$@" >/dev/null
}

# Whole SquashFS images, one per compressor, with different block sizes; what
# unsquashfs lists and the checksums of what it unpacks (squashfs.list and
# squashfs.sha256: the same for every image). unsquashfs must agree on all.
fixture_squashfs() {
    squash_tree
    squash squashfs-gzip.squashfs -comp gzip -b 16K
    squash squashfs-xz.squashfs -comp xz -b 32K -Xbcj x86
    squash squashfs-lzma.squashfs -comp lzma -b 64K
    squash squashfs-zstd.squashfs -comp zstd -b 128K
    squash squashfs-lzo.squashfs -comp lzo -b 4K
    squash squashfs-lz4.squashfs -comp lz4 -b 1M
    # Nothing compressed, no fragments, a table for NFS exports.
    squash squashfs-plain.squashfs -comp gzip -b 128K -noI -noD -noF -noX \
        -no-fragments -no-duplicates -exports
    for name in gzip xz lzma zstd lzo lz4 plain; do
        image=squashfs-$name.squashfs
        rm -rf "$work/unpacked"
        unsquashfs -q -n -ignore-errors -no-exit-code -d "$work/unpacked" "$work/$image" \
            >/dev/null 2>&1 || true
        (cd "$work/unpacked" && find . -type f | LC_ALL=C sort | tr '\n' '\0' |
            xargs -0 sha256sum) >"$work/$name.sha256"
        unsquashfs -lln "$work/$image" >"$work/$name.list"
        cmp "$work/gzip.sha256" "$work/$name.sha256"
        cmp "$work/gzip.list" "$work/$name.list"
        store "$image"
    done
    cp "$work/gzip.sha256" "$work/squashfs.sha256"
    cp "$work/gzip.list" "$work/squashfs.list"
    store squashfs.sha256
    store squashfs.list
}

# An AppImage of type 2: a tiny x86-64 program (it exits at once) with a
# section table and the AppImage magic, and a SquashFS image right after it.
fixture_squashfs_appimage() {
    squash_tree
    squash payload.squashfs -comp zstd -b 128K
    python3 -I - "$work/payload.squashfs" "$work/squashfs-tool.AppImage" <<'EOF'
import struct, sys
code = bytes.fromhex("31ffb83c0000000f05")  # exit(0)
at = 64 + 56
strings = b"\0.text\0.shstrtab\0"
table = (at + len(code) + len(strings) + 7) & ~7
header = b"\x7fELF\x02\x01\x01\0AI\x02" + bytes(5) + struct.pack(
    "<HHIQQQIHHHHHH", 2, 62, 1, 0x400000 + at, 64, table, 0, 64, 56, 1, 64, 3, 2)
program = struct.pack("<IIQQQQQQ", 1, 5, 0, 0x400000, 0x400000, at + len(code), at + len(code), 4096)
section = lambda *fields: struct.pack("<IIQQQQIIQQ", *fields)
elf = (header + program + code + strings).ljust(table, b"\0")
elf += section(*[0] * 10)
elf += section(1, 1, 6, 0x400000 + at, at, len(code), 0, 0, 1, 0)
elf += section(7, 3, 0, 0, at + len(code), len(strings), 0, 0, 1, 0)
open(sys.argv[2], "wb").write(elf + open(sys.argv[1], "rb").read())
EOF
    chmod 755 "$work/squashfs-tool.AppImage"
    "$work/squashfs-tool.AppImage"
    unsquashfs -q -l -offset "$(($(wc -c <"$work/squashfs-tool.AppImage") - $(wc -c <"$work/payload.squashfs")))" \
        "$work/squashfs-tool.AppImage" >/dev/null
    store squashfs-tool.AppImage
}

# Disks with a SquashFS image in a partition, as routers and live systems have
# them: an MBR disk (raw) and a GPT disk in a QCOW2 image.
fixture_squashfs_disks() {
    need parted qemu-img dd
    squash_tree
    squash payload.squashfs -comp xz -b 128K
    for table in msdos gpt; do
        raw=$work/squashfs-$table.img
        truncate -s 4M "$raw"
        parted -s "$raw" mklabel "$table" mkpart primary ext2 1MiB 3MiB 2>/dev/null
        dd if="$work/payload.squashfs" of="$raw" bs=1M seek=1 conv=notrunc status=none
    done
    mv "$work/squashfs-msdos.img" "$work/squashfs-mbr.img"
    qemu-img convert -q -f raw -O qcow2 "$work/squashfs-gpt.img" "$work/squashfs-gpt.qcow2"
    store squashfs-mbr.img
    store squashfs-gpt.qcow2
}

# The source tree $1 (small or forms) of the XFS fixtures, once, in
# $work/xfs-$1 (xfs_make.py).
xfs_tree() {
    [ -d "$work/xfs-$1" ] || python3 -I "$here/xfs_make.py" tree "$work/xfs-$1" "$1"
}

# Writes $work/$1, an XFS volume of $2 MiB with the tree $3 and the mkfs.xfs
# options after them. mkfs.xfs makes volumes below 300 MB only with
# --unsupported (one allocation group is at least 16 MiB). A second name for
# README.TXT and the extended attributes come from xfs_db, the times from
# xfs_make.py. xfs_repair must find nothing.
xfs_volume() {
    need mkfs.xfs xfs_db xfs_repair python3 zstd
    xfs_tree "$3"
    volume=$work/$1
    rm -f "$volume"
    truncate -s "$2M" "$volume"
    tree=$3
    shift 3
    mkfs.xfs --unsupported -q -L LCMD "$@" \
        -p "slashes_are_spaces=1,$work/xfs-$tree/proto" "$volume" >"$work/mkfs.log" 2>&1 || { cat "$work/mkfs.log" >&2; exit 1; }
    xfs_db -x -c "path /Docs" -c "link -p /README.TXT hard" \
        -c "path /README.TXT" -c "attr_set comment hello" \
        -c "attr_set -s selinux unlabeled" -c "attr_set -r mark yes" "$volume" >/dev/null
    if [ "$tree" = forms ]; then
        xfs_db -x -c "path /Docs" -c "path /attributes.txt" \
            -c "attr_set -v 5000 large" -c "attr_set -v 200 middle" "$volume" >/dev/null
        # About 100 KB: more than lcmd reads, so some are left out.
        {
            echo "path /many-attributes.txt"
            for index in $(seq 100 199); do
                echo "attr_set -v 1000 number$index"
            done
        } | xfs_db -x "$volume" >/dev/null
    fi
    if [ "$tree" = forms ] && xfs_db -r -c "sb 0" -c version "$volume" | grep -q REFLINK; then
        # The blocks of shared.bin a hundred times in the file, in a tree
        # (each lookup in it finds the same blocks), and an extent of
        # unwritten.bin that was allocated but never written; xfs_repair then
        # counts the owners again.
        xfs_db -x -c "path /shared.bin" -c "bmapinflate -n 100" \
            -c "path /shared.bin" -c "write core.size 307200" \
            -c "path /unwritten.bin" -c "write u3.bmx[0].extentflag 1" "$volume" >/dev/null
        xfs_repair -o force_geometry "$volume" >"$work/repair.log" 2>&1
    fi
    # shellcheck disable=SC2046 # one argument for each inode
    python3 -I "$here/xfs_make.py" times "$volume" $(xfs_inodes "$volume")
    xfs_check "$volume"
}

# The inode numbers of the volume $1: the root and all that have a name.
xfs_inodes() {
    xfs_db -r -c "sb 0" -c "print rootino" "$1" | sed 's/.*= //'
    xfs_db -r -c "blockget -n" -c ncheck "$1" | awk '{ print $1 }' | sort -un
}

xfs_check() {
    xfs_repair -n -o force_geometry "$1" >"$work/repair.log" 2>&1 || {
        cat "$work/repair.log" >&2
        echo "generate.sh: xfs_repair finds damage in $1" >&2
        exit 1
    }
}

# The mkfs.xfs options that make the default volumes of RHEL 8, 9 and 10
# (xfsprogs 5.0, 5.14 to 6.4, 6.11). Debian 13 has the defaults of xfsprogs 6.13.
rhel8="-m finobt=1,reflink=1,rmapbt=0,inobtcount=0,bigtime=0 -i sparse=1,nrext64=0"
rhel9="-m finobt=1,reflink=1,rmapbt=0,inobtcount=1,bigtime=1 -i sparse=1,nrext64=0"
rhel10="-m finobt=1,reflink=1,rmapbt=1,inobtcount=1,bigtime=1 -i sparse=1,nrext64=1"

# Disks: an MBR disk with a volume of version 4 (RHEL 7) and the one of
# RHEL 8; a GPT disk as QCOW2 with those of RHEL 9, RHEL 10 and Debian 13.
fixture_xfs_disks() {
    need parted qemu-img dd
    # shellcheck disable=SC2086 # several options
    {
        xfs_volume v4.vol 16 small -m crc=0
        xfs_volume rhel8.vol 16 small $rhel8
        xfs_volume rhel9.vol 16 small $rhel9
        xfs_volume rhel10.vol 16 small $rhel10
        xfs_volume debian13.vol 16 small
    }
    truncate -s 34M "$work/xfs-mbr.img"
    parted -s "$work/xfs-mbr.img" mklabel msdos mkpart primary xfs 1MiB 17MiB \
        mkpart primary xfs 17MiB 33MiB 2>/dev/null
    put_volume xfs-mbr.img v4.vol 1
    put_volume xfs-mbr.img rhel8.vol 17
    store xfs-mbr.img
    gpt_disk xfs-gpt.raw rhel9:rhel9 rhel10:rhel10 debian13:debian13
    qemu-img convert -q -f raw -O qcow2 "$work/xfs-gpt.raw" "$work/xfs-gpt.qcow2"
    store xfs-gpt.qcow2
    cp "$work/xfs-small/sha256" "$work/xfs-small.sha256"
    store xfs-small.sha256
}

# xfs-lvm.img: the layout of a RHEL install, small: a 19 MiB GPT disk whose
# partition is the PV of VG `rhel` with LV `root`, the XFS volume of RHEL 9 in
# two segments.
fixture_xfs_lvm() {
    need truncate parted python3 pvck lvmconfig
    # shellcheck disable=SC2086 # several options
    xfs_volume lv.xfs 16 small $rhel9
    disk=$work/xfs-lvm.img
    rm -f "$disk"
    truncate -s 19M "$disk"
    parted -s "$disk" mklabel gpt mkpart '""' 2048s 36863s set 1 lvm on 2>/dev/null
    cat >"$work/xfs-lvm.json" <<JSON
{"image": "$disk", "vg": "rhel", "seed": "lcmd-rhel", "extent_size": 128,
 "mda_size": 61440, "pe_start": 128,
 "pvs": [{"name": "pv0", "offset": 1048576, "size": 17825792}],
 "lvs": [
  {"name": "root", "data": "$work/lv.xfs",
   "segments": [{"start": 0, "count": 100, "stripes": [["pv0", 160]]},
                {"start": 100, "count": 156, "stripes": [["pv0", 0]]}]}
 ]}
JSON
    python3 -I "$here/lvm_make.py" "$work/xfs-lvm.json"
    lvm_check xfs-lvm.img 1048576 17825792 rhel
    store xfs-lvm.img
}

# Bare volumes with every form of folders, extent maps and attributes:
# version 5 with blocks of 1 KiB and all features mkfs.xfs of Debian 13 can
# turn on; version 5 with sectors of 4 KiB, inodes of 2 KiB and folder blocks of
# 64 KiB; version 4 with blocks of 512 bytes, inodes of 256 and names that
# match without case.
fixture_xfs_forms() {
    # shellcheck disable=SC2086 # several options
    xfs_volume xfs-forms.img 44 forms -d agcount=2 -b size=1024 $rhel10,exchange=1 -n parent=1
    xfs_volume xfs-large.img 48 forms -d agcount=2 -s size=4096 -i size=2048 -n size=65536
    xfs_volume xfs-v4.img 40 forms -d agcount=2 -m crc=0 -b size=512 -i size=256 -n version=ci,ftype=0
    store xfs-forms.img
    store xfs-large.img
    store xfs-v4.img
    cp "$work/xfs-forms/sha256" "$work/xfs-forms.sha256"
    store xfs-forms.sha256
}

# A volume that was not unmounted: xfs_make.py appends a transaction to its
# log, which xfs_logprint and xfs_repair must find.
fixture_xfs_dirty() {
    need xfs_logprint
    # shellcheck disable=SC2086 # several options
    xfs_volume xfs-dirty.img 16 small $rhel10
    at=$(xfs_db -r -c "path /long-link" -c "dblock 0" -c daddr "$work/xfs-dirty.img" |
        sed 's/.* //')
    python3 -I "$here/xfs_make.py" dirty "$work/xfs-dirty.img" "$at"
    xfs_logprint -t "$work/xfs-dirty.img" 2>&1 | grep -q "state: <DIRTY>"
    xfs_repair -n -o force_geometry "$work/xfs-dirty.img" 2>&1 | grep -q "valuable metadata"
    store xfs-dirty.img
}

all="mbr_fat_vhd qcow2 gpt_fat_img gpt_fat_dynamic_vhdx gpt_fat_fixed_vhdx gpt_fat_sparse_vmdk
    gpt_fat_stream_vmdk gpt_fat_flat_vmdk gpt_fat_2gbflat_vmdk gpt_fat_2gbsparse_vmdk gpt_fat_split_img child_vmdk vmdk_chain vmdk_esx_chain ext ext_root ext_case ext_special
    ext_features ext_journal ext_fscrypt exfat
    btrfs_gpt_qcow2 btrfs_zlib_qcow2 btrfs_lzo_qcow2 btrfs_zstd_qcow2 btrfs_mbr_img btrfs_bare_img btrfs_damaged_img
    btrfs_raid1 btrfs_raid0 btrfs_raid10 btrfs_raid1c3 btrfs_raid1c4 btrfs_raid5 btrfs_raid6
    btrfs_raid1_gpt_img btrfs_mkfs_raid10 btrfs_mkfs_raid56 ntfs ntfs_meta ntfs_wof ntfs_dedup
    ntfs_efs ntfs_log
    vdisk_write exfat_gpt_qcow2 vdisk_dynamic_write vdisk_vhdx_vmdk_write qcow2_snapshot_write
    qcow2_chains qcow2_internal_snapshots qcow2_dirty
    luks1_img luks2_pbkdf2_img luks2_argon2id_img luks2_reencrypted_img qcow2_crypt
    bitlocker vdi_crypt lvm_gpt_img lvm_striped_img lvm_exfat_img lvm_luks_img
    lvm_raid_img lvm_thin_img
    squashfs squashfs_appimage squashfs_disks
    xfs_disks xfs_lvm xfs_forms xfs_dirty"
for name in ${*:-$all}; do
    "fixture_$(echo "$name" | tr '.-' '__')"
done
