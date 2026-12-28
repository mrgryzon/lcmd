#!/bin/bash
# Makes the fscrypt-kernel-*.img.zst fixtures and the no-key names Linux
# lists for them (fscrypt-kernel-*.names.zst): small bare ext4 volumes with a
# folder `enc` encrypted by the `fscrypt` tool (custom passphrase, v2
# policy), locked, its `/.fscrypt` records removed (so lcmd lists it with
# no-key names instead of asking), then mounted again and listed by `find`.
# Needs root, a kernel with fscrypt, the `fscrypt` tool, e2fsprogs and zstd;
# run it in a disposable VM, in an empty folder. Made on Debian with Linux
# 7.3.6, fscrypt 0.3.7, e2fsprogs 1.47.4.
set -euo pipefail
PASS=fixture-passphrase
long=$(printf 'n%.0s' $(seq 1 200))
make() {
  local name=$1 flags=$2; shift 2
  rm -f $name.*; truncate -s 3M $name.img
  mkfs.ext4 -q -F -b 1024 -U 0f0e0d0c-0b0a-0908-0706-050403020100 \
    -E hash_seed=8c2d1e4f-3a5b-4c6d-9e7f-102132435465 -O encrypt,^has_journal "$@" $name.img
  # s_flags: 1 signed, 2 unsigned name hashes.
  debugfs -w -R "ssv flags $flags" $name.img
  if [ -n "${HASH:-}" ]; then debugfs -w -R "ssv def_hash_version $HASH" $name.img; fi
  mkdir -p mnt; mount -o loop $name.img mnt
  fscrypt setup mnt --quiet --all-users >/dev/null 2>&1 || fscrypt setup mnt --quiet
  mkdir mnt/enc
  echo -n "$PASS" | fscrypt encrypt mnt/enc --source=custom_passphrase --name=fixture --quiet
  mkdir mnt/enc/one mnt/enc/many
  echo hi > mnt/enc/readme.txt
  echo a > mnt/enc/one/a.txt
  echo b > mnt/enc/one/exactly-16-bytes
  echo c > "mnt/enc/one/$long"
  ln -s a.txt mnt/enc/one/link
  for i in $(seq -w 1 120); do touch mnt/enc/many/file-number-$i-with-padding.txt; done
  if [ "${CASEFOLD:-}" = 1 ]; then
    mkdir mnt/enc/cf; chattr +F mnt/enc/cf
    echo x > mnt/enc/cf/Mixed.TXT; echo y > "mnt/enc/cf/$long"
    for i in $(seq -w 1 120); do touch mnt/enc/cf/Case-$i-Folded-padding.txt; done
  fi
  fscrypt lock mnt/enc --quiet
  rm -rf mnt/.fscrypt
  sync
  umount mnt
  echo 3 > /proc/sys/vm/drop_caches
  mount -o loop $name.img mnt
  # Path, type (find's %y) and link target, as the kernel lists them.
  (cd mnt && find enc -mindepth 1 -printf '%p\t%y\t%l\n' | LC_ALL=C sort) > $name.ls
  umount mnt
  e2fsck -fn $name.img
  zstd -19 -q -f $name.img -o fscrypt-kernel-$name.img.zst
  zstd -19 -q -f $name.ls -o fscrypt-kernel-$name.names.zst
}
make md4-signed 1
make md4-unsigned 2
HASH=tea make tea-unsigned 2
HASH=legacy make legacy-signed 1
make linear 1 -O ^dir_index
CASEFOLD=1 make casefold 1 -O casefold
