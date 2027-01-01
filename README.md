# qemu-fs

[![PyPI](https://img.shields.io/pypi/v/qemu-fs)](https://pypi.org/project/qemu-fs/)
[![GitHub release](https://img.shields.io/github/v/release/sneak256/qemu-fs-rs)](https://github.com/sneak256/qemu-fs-rs/releases)
[![CI](https://github.com/sneak256/qemu-fs-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/sneak256/qemu-fs-rs/actions/workflows/ci.yml)
[![Python](https://img.shields.io/pypi/pyversions/qemu-fs)](https://pypi.org/project/qemu-fs/)
[![License: GPL-2.0-or-later](https://img.shields.io/badge/license-GPL--2.0--or--later-blue)](LICENSE)

[English](README.md) | [简体中文](README.zh-CN.md)

**A disk image filesystem tool** — read 13 image formats (raw, qcow2, vmdk, vhdx, Android sparse and more); read and write ext4, FAT, NTFS, EROFS and ISO 9660 and create ext4/FAT/EROFS/ISO 9660 filesystems inside raw or qcow2 images; read exFAT, SquashFS and APFS; scan MBR/GPT partitions, LVM2 logical volumes and Android `super.img` logical partitions. From Python or the CLI — no root, no mount, no FUSE, no `qemu-img`. Writes and formatting target raw/qcow2 images; other container formats are read-only.

![qemu-fs demo](docs/demo.gif)

```python
>>> from qemu_fs import open as qopen
>>> fs = qopen("sdcard.img").filesystem()
>>> fs.read_file("/build.prop")[:40]
b'ro.product.model=Pixel'
```

The `qemu-` in the name means **it knows the image formats of the QEMU ecosystem** — it is not a virtual filesystem for QEMU. Things it is often mistaken for:

| Might be mistaken for | What it actually is |
|---|---|
| virtiofs / 9p shared directory | No mounting, no kernel involvement: pure user-space parsing of image bytes |
| libguestfs bindings | Does not boot an appliance VM, does not depend on libguestfs |
| qemu-nbd + mount | Does not create NBD devices or echo to /dev |
| An official QEMU subproject | A third-party Rust + PyO3 implementation (`sneak256/qemu-fs-rs`), not affiliated with the QEMU project |

The block-layer format parsing of QEMU disk images is implemented in a **Rust library**, with a **Python extension** (PyO3) and a command-line tool. There is no dependency on QEMU or qemu-img: open qcow2 / vmdk / vdi / vpc / vhdx images straight from Python, browse partitions and filesystems, write in place on raw / qcow2, and format volumes from scratch. The xz/lzma and zstd codecs are statically linked C libraries (`lzma-sys`, `zstd-sys`); the wheel has no extra system library dependencies.

The reference implementation is `qemu-src/` (a `git clone --depth 1` of QEMU master); every format was ported against `block/*.c` — see [docs/qemu-mapping.md](docs/qemu-mapping.md). Version history lives in [CHANGELOG.md](CHANGELOG.md).

## Contents

- [Features](#features) · [Installation](#installation) · [Termux / Android](#termux--android) · [Quick start](#quick-start) · [Writing](#writing) · [Formatting](#formatting) · [API](#api) · [Command line](#command-line) · [Format support matrix](#format-support-matrix) · [Tests](#tests) · [Known limitations](#known-limitations) · [License](#license)

## Features

- **13 image formats**: raw, qcow2 (v2/v3 — compressed clusters, extended L2, backing chains, snapshot metadata, cluster allocation + refcounts + COW writes), qcow (v1), vmdk (monolithicSparse / streamOptimized / flat), vdi, vpc (VHD fixed/dynamic), qed, bochs, cloop, dmg (UDIF), parallels, vhdx, android_sparse (read-only)
- **Partition tables**: MBR (including extended partition chains), GPT (type names, partition names, GUIDs)
- **Filesystem read**: FAT12/16/32, exFAT (multi-segment UTF-16 names, upcase table, FAT chains and NoFatChain, ValidDataLength; read-only), ext2/3/4 (extent trees + triple indirect blocks + inline_data), NTFS (MFT + runlists + directory B+ trees + LZNT1 + ADS + reparse points), SquashFS 4.0 (gzip/xz/lz4/zstd, fragments, sparse blocks, symlinks, `user./trusted./security.` xattr tables; read-only), EROFS (flat/inline/chunk, compact/extended inodes, LZ4 full/compact indexes, symlinks), ISO 9660 (Rock Ridge names/modes/timestamps/symlinks and Joliet Unicode names), APFS (unencrypted volumes: directories, symlinks, xattrs, sparse/fragmented extents, multi-volume containers, volume groups with 64-bit system-volume inodes, sealed volumes, decmpfs compression; read-only)
- **Filesystem write**: FAT, ext4, NTFS, EROFS and ISO 9660 create file, mkdir, overwrite, delete, rename, truncate, chmod/set_meta and symlink (where listed in the matrix); ext4 adds sparse truncate/extend and directory rename with `..`/parent link-count updates; NTFS adds sparse truncate/extend, hard links, Windows symlink reparse points, `$STANDARD_INFORMATION`/`$FILE_NAME` mtime updates, alternate data streams (read/write/truncate/delete) and extended attributes (`$EA_INFORMATION`/`$EA`, resident or non-resident); EROFS and ISO 9660 use a whole-image rebuild writer that reads the tree into memory, applies the change, and writes a fresh uncompressed image (64-byte extended inodes for EROFS; Rock Ridge + Joliet descriptors for ISO 9660) — compressed/chunk EROFS and bootable/UDF ISO metadata are not preserved across a rewrite; `fs.open(path, "wb")` streams large files in bounded chunks; `import_tree` / `extract` and both CLIs stream regular files in 1 MiB chunks, preserving mode, mtime and symlinks on ext4, EROFS and ISO 9660 (mtime and symlinks on NTFS) — no root, no FUSE
- **Android sparse & super**: read Android sparse images (RAW/FILL/DONT_CARE/CRC32 chunks, expanded lazily without allocating the whole image) and their raw payloads; parse Android `super.img` LP metadata (v10.0–10.2, primary/backup geometry and metadata slots, `_a`/`_b` slot suffixes, linear and zero extents, groups and block devices) and expose each logical partition as a read-only `BlockDevice` with its inner filesystem detected automatically — no `simg2img` / `lpunpack` needed (`Image.super_partitions()` / `SuperPartition`)
- **LVM2 logical volumes**: scan raw PVs and MBR/GPT partitions for LVM2 labels/MDA metadata (including wrapped metadata), resolve VG/PV ids across disks, read linear and single-stripe segments, and report thin/striped/RAID volumes as unavailable with a reason. Logical volumes are read-only (`Image.logical_volumes()` / `LvmVolume`)
- **Write protection**: writable opens use `flock` to keep out concurrent qemu-fs processes and `fcntl(F_GETLK)` to detect QEMU / qemu-img write locks; `backup=True` creates a sparse, atomic `.bak` on first write; journal replay on a read-only image happens on a temporary copy
- **Native Python API**; **format ext4 / FAT12 / FAT16 / FAT32 / EROFS / ISO 9660 from scratch**. The CLI is a separate distribution, [`qemu-fs-cli`](https://pypi.org/project/qemu-fs-cli/)
- **Rust core, no extra runtime dependencies**: Rust with PyO3 bindings; xz/lzma and zstd use statically linked C codec libraries (`lzma-sys`, `zstd-sys`)

## Installation

```bash
pip install qemu-fs            # library only
pip install qemu-fs-cli        # optional: the qemu-fs command (depends on qemu-fs)

# Build a wheel from source (Rust 1.88+)
git clone https://github.com/sneak256/qemu-fs-rs.git && cd qemu-fs-rs
python3 -m pip install maturin
python3 -m maturin build --release -o dist
python3 -m pip install dist/qemu_fs-*.whl

# Development mode (create a venv first; maturin develop needs one)
python3 -m venv .venv && . .venv/bin/activate
python3 -m pip install maturin
python3 -m maturin develop --release
```

The wheel is currently built for `manylinux_2_34 x86_64` only; Debian 11 / RHEL 8, macOS, Windows and arm64 need a build from source. Installing `qemu-fs` gives you the Python library only — no console script. The command-line tool lives in its own package, `qemu-fs-cli` (`pip install qemu-fs-cli`), which depends on `qemu-fs` and installs the `qemu-fs` command (also `python3 -m qemu_fs_cli`). The Rust binary under `src/bin` mirrors the same commands for cargo builds.

## Termux / Android

There is no prebuilt Android wheel, so `pip install qemu-fs` builds the extension from source on the device — about 70 seconds on a modern phone:

```bash
pkg install rust binutils
pip install qemu-fs-cli      # pulls in qemu-fs and compiles it
qemu-fs --help
```

The CLI module is `qemu_fs_cli` (underscores); `python -m qemu-fs-cli` is not a valid module name.

## Quick start

```python
import qemu_fs

img = qemu_fs.open("disk.qcow2")
print(img.format, img.size)          # qcow2 42949672960
print(img.info()["details"])         # cluster_size / backing_file / snapshots ...

mbr = img.read(0, 512)               # first sector; out-of-bounds raises by default

for p in img.partitions():
    print(p.index, p.kind, p.start, p.length, p.label)

fs = img.filesystem()                # the single filesystem, or the only partition that has one
print(fs.kind_name)                  # ext4 / fat32 / ntfs ...
for e in fs.ls("/etc"):
    print(e.name, e.size, e.is_dir)

print(fs.read_text("/etc/hostname"))
data = fs.read_file("/boot/vmlinuz")
tree = fs.walk("/", max_depth=2)

print(qemu_fs.probe("unknown.img"))  # [{'format': 'qcow2', 'confidence': 100}]
```

A two-partition disk requires an explicit partition:

```python
img = qemu_fs.open("dual.img")
img.filesystem()                     # RuntimeError: multiple filesystems found (partition 1: fat32, partition 2: ext4)
fs = img.filesystem(partition=2)     # explicit choice, partition numbers start at 1
```

`vmdk` partitions and filesystems work the same way; every image object implements the same `BlockDevice` interface:

```python
img = qemu_fs.open("vm.vmdk")
fs = img.filesystem(1)
print(fs.stat("/var/log/syslog").mtime)
```

Android `super.img` works directly, whether it is a raw image or wrapped in an Android sparse image:

```python
img = qemu_fs.open("super.img")
print([(p.name, p.group, p.size, p.readonly, p.available) for p in img.super_partitions()])
fs = img.filesystem(super_partition="system_a")
print(fs.kind_name, fs.read_file("/hello.txt"))
```

`filesystem()` picks the logical partition automatically when exactly one has a supported filesystem; if there are several it raises an error listing them and asks for `super_partition="NAME"`. Passing `super_slot=N` restricts the search to that metadata slot and auto-selects its single filesystem (it errors if the slot has several or none).

## Writing

Writes require an explicit `writable=True`; read-only is the default. Using `backup=True` before modifying an image is recommended.

```python
import qemu_fs

img = qemu_fs.open("disk.qcow2", writable=True, backup=True)  # creates disk.qcow2.bak on first write
fs = img.filesystem()
print(fs.writable())                  # True

if not fs.exists("/etc"):
    fs.mkdir("/etc", mode=0o755)
fs.write_text("/etc/hostname", "box\n")
fs.create("/boot.sh", b"#!/bin/sh\nexec /sbin/init\n", mode=0o755)
fs.write_file("/boot.sh", b"#!/bin/sh\nexec /bin/sh\n", mode=0o700)
fs.remove("/boot.sh")

fs.import_tree("./rootfs")            # host -> image, keeping mode/mtime and symlinks; returns entry count
fs.extract("./out")                   # image -> host; no overwrite, no symlink following, restores mode/mtime
fs.extract("./out", overwrite=True, allow_symlinks=True, preserve=False)
```

No root and no `/dev/fuse` needed: writes update the metadata on the block device directly (FAT tables and directory entries, ext4 bitmaps/extents/checksums, NTFS MFT records and `$Bitmap`), and the result can be checked with `fsck.fat` / `e2fsck` / `ntfsfix`.

Write-protection behaviour:

- `writable=True` takes `flock(LOCK_EX|LOCK_NB)` on the image file, keeping another qemu-fs process from writing concurrently.
- It also queries an existing `WRITE` lock from QEMU / qemu-img via `fcntl(F_GETLK)` and errors out if one is found. This is checked only at open time and does not stop QEMU from starting later; writing alongside QEMU is not supported — close QEMU first.
- Opening the same image again within one process shares the same `flock` file description (dup fd) and does not deadlock itself; when the first handle is dropped the lock stays with the remaining handles and is released only when the last writable handle is dropped.
- `backup=True` requires `writable=True`, otherwise it errors; nothing is copied at `open`. Before the first write the file is copied to a unique temporary file via `SEEK_DATA/SEEK_HOLE`; the temporary file is created `0600`, then `fchmod`ed to the source permissions once copying finishes — the `std::fs::copy` fallback also pre-creates a `0600` temp file, so it never briefly appears as `0644`. On success it is installed atomically as `path.bak` with `renameat2(RENAME_NOREPLACE)` (falling back to `hard_link` where the kernel lacks it), never overwriting a `.bak` that appeared concurrently; a failure or interruption leaves no `.bak` that could be mistaken for a complete backup (a `.bak.tmp.*` may remain and needs manual cleanup). If `.bak` already exists, the first write is refused and asks you to move it away.
- `filesystem(replay=True)` on a read-only image copies it to the system temp directory, replays the journal on the copy, and deletes the copy right after opening — the original is untouched; `replay_copy=False` requires the original image to be opened writable.

## Formatting

Create a filesystem from scratch without `mke2fs` / `mkfs.fat` / `mkisofs`, writing image blocks directly. New files are supported for raw only; existing raw/qcow2 can also be formatted in place.

```python
import qemu_fs

# Create a new 64 MiB raw image and format it; size is only used at creation
img = qemu_fs.mkfs("disk.raw", "ext4", size=64 << 20, label="ROOT")
fs = img.filesystem()

# Format an existing image in place; an existing filesystem/partition table/non-zero data needs an explicit force
img = qemu_fs.open("disk.qcow2", writable=True, backup=True)
fs = img.format_fs("fat32", label="DATA", force=True)
```

`ext4` uses 4096-byte blocks, extents, filetype, large_file and ext_attr / extra_isize (256-byte inodes with `i_extra_isize=32` to carry xattrs); it does not create a journal, lost+found or metadata_csum, so the write path needs no journal replay and the existing `ext4` writer can maintain it directly. `erofs` creates a 4 KiB-block uncompressed flat-plain EROFS volume; only 4096-byte-block EROFS images can be modified (images with other block sizes remain readable but writes fail clearly); `iso` / `iso9660` creates a 2048-byte-sector ISO 9660 volume with Rock Ridge and Joliet descriptors (other logical block sizes are rejected on read). Formatting zeros the first 4 KiB of the image and, for EROFS/ISO, zero-fills the remaining image tail before writing structures (ext4/EROFS live at 1024, FAT/NTFS/MBR at 0) so an old ext4/EROFS superblock cannot survive a FAT32 reformat. `fat` picks FAT12/16/32 from the image size by default, or takes `fat_bits=12/16/32` explicitly. Formatting is destructive: with an existing filesystem, partition table, or non-zero data at the start of a raw image, it refuses without `force=True`.

```bash
qemu-fs mkfs disk.raw ext4 --size 64M --label ROOT
qemu-fs mkfs disk.raw fat32 --size 64M --label DATA
qemu-fs mkfs disk.img ext4 --force --label NEW
qemu-fs mkfs rootfs.erofs erofs --size 64M --label ROOT
qemu-fs mkfs install.iso iso --size 64M --label INSTALL
```

## API

| Object | Member | Description |
|---|---|---|
| module | `open(path, format=None, *, writable=False, allow_backing=False, backup=False)` | Returns an `Image`; `format="auto"` probes the format; qcow2 backing needs `allow_backing=True`; `backup=True` requires `writable=True` and creates a sparse, atomic `.bak` on first write |
| | `probe(path)` / `supported_formats()` / `version()` | Probe, format list, version |
| | `open_memory(bytes)` | Open a bytes object as a read-only raw image (no format probing); meant for in-process fuzzers such as Atheris; malformed input only raises |
| | `mkfs(path, fstype="ext4", *, size=None, label=None, block_size=None, fat_bits=None, force=False, backup=False)` | Create or format raw/qcow2 in place; `size` is only used for a new raw image; an existing filesystem/partition table/non-zero data needs `force=True` |
| `Image` | `.format` `.size` `.path` `.info()` | Basic info and format metadata |
| | `.read(offset, size, *, allow_past_eof=False)` | Read virtual disk bytes; out of bounds raises by default, `allow_past_eof=True` pads with zeros |
| | `.read_sector(n, count=1)` `.read_all()` | 512-byte sectors / whole read (≤ 1 GiB); `read_sector` is just as strict about bounds |
| | `.write(offset, data)` | Raw write at the image layer (qcow2 allocates clusters and does COW) |
| | `.partitions()` `.slice(offset, length)` | Partition table / sub-view |
| | `.logical_volumes()` `.lvm_volumes()` | Scan LVM2 PV metadata and return `LvmVolume` objects (read-only); unsupported segments report `available=False` and a `reason` |
| | `.super_partitions(slot=None)` | Scan Android super LP metadata and return `SuperPartition` objects; when `slot` is omitted, the first readable slot wins |
| | `.filesystem(partition=None, replay=False, force=False, replay_copy=True, *, super_partition=None, super_slot=None)` | Open a filesystem; errors when several candidates exist and needs an explicit `partition=N` or `super_partition="NAME"`; read-only replay uses a temp copy automatically (not supported inside Android sparse/super images, which are read-only) |
| | `.format_fs(fstype="ext4", *, label=None, block_size=None, fat_bits=None, force=False)` | Format in place over the whole image, returning a new `Filesystem`; must be writable, existing content needs `force=True` |
| `Partition` | `.index` `.scheme` `.kind` `.label` `.start` `.length` `.bootable` `.uuid` | |
| | `.open()` / `.filesystem()` | Open as a standalone device |
| `LvmVolume` | `.vg` `.name` `.uuid` `.size` `.status` `.available` `.reason` | One logical volume discovered from LVM2 metadata; read-only |
| | `.open()` / `.filesystem()` / `.info()` | Open as a raw `Image`, auto-detect a filesystem inside it, or return metadata |
| `SuperPartition` | `.name` `.group` `.slot` `.attributes` `.size` `.readonly` `.disabled` `.available` `.reason` | One logical partition from Android super metadata (`_a`/`_b` suffix already applied); read-only; unavailable entries carry a reason |
| | `.open()` / `.filesystem()` / `.info()` | Open as a read-only `android_super` `Image`, detect its inner filesystem, or return raw metadata |
| `Filesystem` | `.kind_name` `.info()` `.ls(path)` `.list()` `.stat()` `.exists()` `.read_file()` `.read_range(path, offset, length)` `.open(path, mode="rb")` `.stream(path, chunk_size)` `.read_text()` `.walk(path, max_depth=2)` | Reading and streaming access; `read_range`/`open`/`stream` fetch only the needed blocks instead of reading big files whole; `open(path, "wb")` returns a streaming writer (see `File`); `open(path, False)` still means legacy `follow=False`; `walk` accepts depth 1..32 |
| | `.streams()` `.read_stream()` `.write_stream(path, name, data)` `.truncate_stream(path, name, size)` `.delete_stream(path, name)` `.read_link()` | NTFS alternate data streams (read/write/truncate/delete; empty name means the default stream) / symlink target |
| | `.writable()` `.capabilities()` `.supports(op)` | `writable()` says whether the current open mode is writable; `capabilities()` is per-format support (`read/write/create/mkdir/remove/symlink/chmod/mtime/rename/truncate/xattr/link`; these describe the format even on a read-only handle) plus `open_writable` for the current handle; `supports(op)` returns a single bool |
| | `.create(path, data=None, mode=None, mtime=None)` `.mkdir(path, mode=None, mtime=None, parents=False)` `.write_file(path, data, mode=None, mtime=None)` `.write_text(path, str)` | Create/overwrite; mode persists on ext4, EROFS and ISO 9660, mtime persists on ext4, NTFS, EROFS and ISO 9660; FAT ignores both and NTFS has no POSIX mode bits; overwriting an NTFS file keeps its ADS, hard links and EAs and clears a reparse point |
| | `.remove(path)` / `.unlink(path)` | Delete (FAT/ext4/NTFS/EROFS/ISO 9660; NTFS rebuilds the directory index) |
| | `.rename(src, dst)` `.truncate(path, size)` `.chmod(path, mode)` `.set_meta(path, mode=None, mtime=None)` | Rename/move (ext4 with POSIX overwrite/subtree checks; NTFS files and directories, including case-only and hard-linked names; EROFS and ISO 9660), sparse truncate or extend (ext4 and NTFS; dense on EROFS/ISO 9660), permission/mtime updates (mode on ext4, EROFS and ISO 9660; mtime on ext4, NTFS, EROFS and ISO 9660); NTFS chmod is a no-op, FAT rejects rename/truncate |
| | `.symlink(path, target, mode=None, mtime=None)` `.link(src, dst)` `.listxattr(path)` `.getxattr(path, name)` `.setxattr(path, name, value)` `.removexattr(path, name)` `.import_tree(src_dir, dest=None, overwrite=False, skip_existing=False)` `.extract(dest, *, overwrite=False, allow_symlinks=False, allow_absolute_symlinks=False, preserve=True)` | Symlinks (ext4, EROFS, ISO 9660; Windows symlink reparse points on NTFS), hard links (ext4/NTFS; NTFS files only), extended attributes (ext4 read/write; NTFS EAs read/write; SquashFS/APFS read-only), and directory tree ↔ image. On ext4, EROFS and ISO 9660, mode/mtime of files, directories and the root are preserved/restored, and symlinks are kept; NTFS preserves mtime and symlinks. The return value is the count of files and symlinks; directories are created but not counted |
| `File` | `.read(n)` `.write(data)` `.tell()` `.size` `.pos` `.seek(offset, whence=0)` `.chunks(chunk_size)` `.flush()` `.close()` | File-like handle returned by `fs.open()`. Read mode supports `read(n)` (default 1 MiB), `chunks`, iteration and `seek`. Write mode (`"w"`/`"wb"`) accepts bytes-like buffers of any size (consumed in internal 1 MiB slices, returning the byte count), keeps a 1 MiB flush buffer plus at most 1 MiB of temporary slice memory beyond the caller's buffer, and commits on `close()` or clean `with` exit; an exception or drop without `close()` aborts and frees newly allocated blocks (the file created/truncated at open stays empty). Reading/writing the wrong direction, including `chunks()` on a writer, raises `RuntimeError`; `flush()` raises `NotImplementedError` on a writer because metadata commits only on `close()`/context exit (it remains a no-op on read handles) |
| `Entry` | `.name` `.path` `.is_dir` `.is_symlink` `.size` `.mode` `.inode` `.inode64` `.nlink` `.mtime` `.mtime_unix` `.link_target` `.to_dict()` | `mode` is an integer including type bits; `mtime` is a UTC string and `mtime_unix` the raw Unix seconds; `inode` is the low 32 bits and `inode64` the full 64-bit inode number; `nlink` is the hard-link count, provided by ext, NTFS and APFS — `None` for FAT/EROFS/SquashFS; `to_dict()` returns `mode` as an integer plus `mode_str` (e.g. `"0644"`) and `mtime_unix`, matching `ls --json` entry fields; `stat --json` additionally adds `xattrs`, `xattr_supported` and `xattr_note` (from the filesystem, not the entry) |

## Command line

Installed by the separate `qemu-fs-cli` package (`pip install qemu-fs-cli`).

```bash
qemu-fs --version
qemu-fs probe disk.qcow2
qemu-fs info disk.qcow2
qemu-fs --allow-backing info overlay.qcow2
qemu-fs partitions disk.img
qemu-fs lvs vg.img                    # list LVM2 logical volumes
qemu-fs lvs vg.img --json
qemu-fs --lv root ls vg.img /          # operate inside an LVM2 logical volume
qemu-fs superls super.img              # list Android super logical partitions
qemu-fs superls super.img --json --super-slot 1
qemu-fs --super-partition system_a ls super.img /
qemu-fs --super-partition system_a cat super.img /hello.txt
qemu-fs --super-partition system_a fsinfo super_sparse.img
qemu-fs ls disk.img /etc
qemu-fs ls disk.img:/etc            # same thing, guestfish style
qemu-fs cat disk.img /etc/hostname
qemu-fs walk disk.img / --depth 3
qemu-fs fsinfo disk.img --partition 2
qemu-fs stat disk.img:/init          # inode, nlink, mode, xattrs
qemu-fs extract disk.img ./data             # safe default: refuses image symlinks
qemu-fs extract disk.img ./rootfs-chroot --allow-symlinks --allow-absolute-symlinks
qemu-fs put disk.img ./host.conf /etc/host.conf --mode 600 --backup
qemu-fs put disk.img:/etc/host.conf ./host.conf   # same, unambiguous order
qemu-fs mkdir -p disk.img /etc/qemu-fs-demo/nested --mode 755
qemu-fs link disk.img:/bin/sh /bin/sh.orig
qemu-fs rename disk.img:/bin/sh.orig /bin/sh.backup
qemu-fs chmod disk.img:/bin/sh.backup 600
qemu-fs truncate disk.img:/var/tmp/blob 0
qemu-fs symlink disk.img:/etc/mtab ../proc/mounts
qemu-fs readlink disk.img:/etc/mtab
qemu-fs rm disk.img:/etc/qemu-fs-demo
qemu-fs setxattr disk.img:/init security.selinux "u:object_r:init_exec:s0" --nul
qemu-fs getxattr disk.img:/init security.selinux | xxd
qemu-fs streams ntfs.img:/notes.txt
qemu-fs setstream ntfs.img:/notes.txt Zone.Identifier "[ZoneTransfer]\r\nZoneId=3"
qemu-fs putstream ntfs.img:/notes.txt backup.dat ./backup.dat
qemu-fs getstream ntfs.img:/notes.txt backup.dat > backup.out
qemu-fs truncstream ntfs.img:/notes.txt backup.dat 1024
qemu-fs rmstream ntfs.img:/notes.txt Zone.Identifier
qemu-fs import-tree disk.img ./system /system   # creates /system if missing
qemu-fs mkfs disk.raw ext4 --size 64M --label ROOT
qemu-fs --json ls disk.img /
```

Every command that takes a path accepts both forms: `image path` and `image:/path`; giving both is an error. `stat`/`xattr`/`getxattr`/`readlink`/`lvs` are read-only; `put`/`import-tree`/`mkdir`/`rm`/`link`/`rename`/`chmod`/`truncate`/`symlink`/`setxattr`/`rmxattr`/`setstream`/`putstream`/`truncstream`/`rmstream` open the image writable (a filesystem inside an LVM2 LV is still read-only). `lvs` lists LVM2 logical volumes (`--lv NAME`, which may also be placed after the subcommand, selects one by name or `vg/name`; it cannot be combined with `--partition`). `superls` lists Android super logical partitions and their inner filesystems (`--json` works); `--super-partition NAME` selects one and `--super-slot N` chooses the metadata slot. All global options (`--json`, `--allow-backing`, `-f/--format`, `--partition`, `--lv`, `--super-partition`, `--super-slot`) may be placed before or after the subcommand; `--super-partition`/`--super-slot` cannot be combined with `--lv` or `--partition`. `--json` applies to read/inspection commands (`info`, `partitions`, `lvs`, `superls`, `probe`, `ls`, `walk`, `fsinfo`, `stat`, `xattr`, `streams`); write commands reject it instead of silently printing text.

`put` streams the source in 1 MiB chunks into the destination; the positional order is always HOSTFILE then IMAGE-DEST (`put <image> <hostfile> <dest>` or `put <image>:/<dest> <hostfile>`), and it refuses a relative destination that already exists as a host path (for example `./...`) so swapped arguments fail before opening the image. Because opening a streaming writer truncates/creates immediately, a read error or full image leaves an existing destination empty rather than preserving its old contents (use `--backup` if you need the original image). `put` **does not copy the host file's extended attributes by default**: if the source has xattrs it prints `not copied` on stderr; use `--preserve-xattr` to keep them (e.g. `security.selinux`), or `--xattr NAME=VALUE` to set one explicitly. Extended attributes on the image side are supported by ext2/3/4 and NTFS (read/write; NTFS uses `$EA_INFORMATION`/`$EA` with resident or non-resident `$EA`), and APFS/SquashFS (read-only); other formats report an error. NTFS alternate data streams are available through `streams`, `getstream`, `setstream`, `putstream`, `truncstream` and `rmstream` (`--json` works for `streams`).

`mkdir` supports `-p`/`--parents` to create missing parent directories; without it an existing target reports `already exists`. `import-tree` creates a missing destination directory automatically; by default it refuses any pre-existing destination entry before writing, `--overwrite` merges existing directories and replaces existing files/symlinks, and `--skip-existing` merges directories while keeping existing files/symlinks (all conflicts are checked before the first write). `put` normalizes `.`/`..` components in its destination path. `put` / `mkdir` open the image writable, `extract` is read-only. Bare `--backup` creates `image.bak` on the first write and reuses an existing `.bak` on later commands (with a note on stderr); use `--backup-strict` to refuse when `.bak` already exists. `put` supports `--mode` (e.g. `755`) and `--mtime` (Unix seconds).

## Serve an image over HTTP

`examples/qfs_http.py` serves the files inside an image over the network, like `python -m http.server` for the image's contents:

```bash
python3 examples/qfs_http.py disk.qcow2                 # http://<this-machine>:8000/
python3 examples/qfs_http.py disk.qcow2 -b 0.0.0.0 -p 8000
python3 examples/qfs_http.py dual.img --partition 2
python3 examples/qfs_http.py super.img --super-partition system_a
python3 examples/qfs_http.py super_sparse.img --super-slot 0
```

With a multi-filesystem `super.img`, omitting `--super-partition` prints the `--super-partition <name>   super:<group> <fs kind>` candidates instead of guessing.

Open the printed URL from another machine on the LAN. It supports directory listings, file downloads (with `Range`), and resolves symlinks inside the image; GET/HEAD only, never writes. There is no authentication — anyone who can reach the port can read the image's files.

## Format support matrix

| Format | Probe | Metadata | Read data | Compression / special | Notes |
|---|---|---|---|---|---|
| raw | ✅ | — | ✅ | — | direct map, in-place writes |
| qcow2 | ✅ | ✅ version/clusters/features/snapshots | ✅ | zlib compressed clusters, extended L2, backing chain | external data-file, zstd, encryption unsupported |
| qcow (v1) | ✅ | ✅ | ✅ | zlib compressed clusters | |
| vmdk | ✅ | ✅ descriptor/flags | ✅ | streamOptimized compressed grains, zero-grain | single file only; split multi-extent unsupported |
| vdi | ✅ | ✅ | ✅ | dynamic/static | differencing images unsupported |
| vpc (VHD) | ✅ | ✅ | ✅ | fixed/dynamic | differencing images unsupported |
| vhdx | ✅ | ✅ | ✅ | 1 MiB / 32 MiB blocks | differencing images; blocks flagged present-but-missing read as zero |
| qed | ✅ | ✅ | ✅ | zero cluster | backing unsupported |
| bochs | ✅ | ✅ | ✅ | growing + bitmap | |
| cloop | ✅ | ✅ | ✅ | zlib blocks | |
| dmg (UDIF) | ✅ | ✅ plist/blkx | ✅ | raw / zlib / zero / ignored mish chunks; virtual size from koly SectorCount; GPT at LBA 1 accepted without a 0x55AA MBR | bzip2/ADC/lzfse chunks and segmented DMGs unsupported |
| parallels | ✅ | ✅ | ✅ | v2/v3 header | differencing images unsupported |
| android_sparse | ✅ | ✅ total/chunks | ✅ | RAW / FILL / DONT_CARE / CRC32 chunks, lazy virtual expansion | read-only wrapper; payload may be a raw supported filesystem, an MBR/GPT-partitioned filesystem, or raw Android super LP metadata (not nested disk-image wrappers such as qcow2) |

Partitions/filesystems: MBR, GPT, FAT12/16/32, exFAT (read-only), ext2/3/4, NTFS, EROFS, ISO 9660, SquashFS, APFS (read-only), plus LVM2 PV scanning (raw disks and MBR/GPT partitions; Linux LVM type `e6d6d379-...`) and Android super LP metadata (raw or Android sparse; logical partitions mapped through linear/zero extents, read-only). LVM2 supports linear and single-stripe segments (`striped` with `stripe_count=1`); thin, striped/RAID with stripe_count > 1 and missing PVs are listed with `available=False` and a reason.

Filesystem read/write matrix:

| Filesystem | Read | Create file/dir | Overwrite | Delete | Rename | Notes |
|---|---|---|---|---|---|---|
| FAT12/16/32 | ✅ | ✅ | ✅ | ✅ | ❌ | 8.3 + LFN, FAT32 FSInfo maintained; no POSIX mode; rename/truncate unsupported |
| exFAT | ✅ | ❌ | ❌ | ❌ | ❌ | read-only; FAT chains and NoFatChain, upcase-table lookup, UTF-16 long names, timestamps, ValidDataLength; no write support |
| ext2/3/4 | ✅ | ✅ | ✅ | ✅ | ✅ | needs metadata_csum; extent trees up to depth 5; htree directories rewritten as linear on write; dirty volumes get jbd2 replay first; mode/mtime preserved; xattr list/get/set/remove (including external blocks); hard links; sparse truncate/extend, chmod/set_meta, POSIX directory/file rename |
| NTFS | ✅ | ✅ | ✅ | ✅ | ✅ | MFT/runlist/`$Bitmap` writes; sparse truncate/extend (resident ↔ non-resident, zero-fill, tail zeroing); hard links with per-link delete/rename/case-only rename; symlink reparse points (`IO_REPARSE_TAG_SYMLINK`, followed in path resolution, exposed via `stat`/`readlink`); mtime updates on `$STANDARD_INFORMATION` and all `$FILE_NAME` attributes; alternate data streams (read/write/truncate/delete, resident or non-resident); EAs in `$EA_INFORMATION`/`$EA` (resident or non-resident, 64 KiB total, ASCII names); directory index uses volume `$UpCase` collation everywhere (resident root inserts, first INDX spill, rebuild, lookup), `$INDEX_ROOT` block size (4 KiB blocks on 64 KiB clusters), `$MFTMirr` sync; delete/rename/build allocation bounds and limits below apply |
| EROFS | ✅ | ✅ | ✅ | ✅ | ✅ | read: flat/inline/chunk, compact/extended inodes, LZ4 compression; write: whole-image rebuild as uncompressed flat-plain (4096-byte blocks, 64-byte extended inodes), preserves uid/gid/mtime_nsec, create/mkdir/remove/rename/truncate/chmod/mtime/symlink, zero-fills unused tail; images with xattrs or special inode types are refused on rebuild; hard links unsupported |
| ISO 9660 | ✅ | ✅ | ✅ | ✅ | ✅ | Rock Ridge (names, modes, mtime, symlinks) + Joliet Unicode names; write: whole-image rebuild on 2048-byte sectors (other logical block sizes rejected on read), zero-fills unused tail, create/mkdir/remove/rename/truncate/chmod/mtime/symlink; multi-extent/interleaved existing files refused; El Torito/UDF/isohybrid metadata is not preserved on rewrite; no hard links/xattrs |
| SquashFS 4.0 | ✅ | ❌ | ❌ | ❌ | ❌ | gzip/xz/lz4/zstd, fragments, sparse blocks, symlinks; read-only; full xattr table + xattr-id parsing (basic/extended inodes, OOL values) for `listxattr`/`getxattr` |
| APFS | ✅ | ❌ | ❌ | ❌ | ❌ | unencrypted volumes; multiple volumes mounted under `/`, sealed volumes (hashed/header-less catalog + file-extent tree + integrity metadata), symlinks, xattrs (inline + data stream), sparse/fragmented extents, decmpfs compression (zlib, plain, LZVN/LZFSE, LZBITMAP); read-only; encrypted volumes are listed but unavailable; Fusion and snapshots unsupported |

## Architecture

```
qemu-fs-rs/
├── src/
│   ├── io.rs            # BlockDevice, FileDevice, SubDevice, flock/F_GETLK, endian helpers
│   ├── format/          # one file per format, ported against QEMU block/*.c; android_sparse.rs
│   ├── partition.rs     # MBR / GPT
│   ├── lvm.rs           # LVM2 PV/MDA/CRC + text metadata scan and LV mapping
│   ├── android_super.rs # Android super LP geometry/metadata/extents + partition devices
│   ├── fs/              # fat.rs, exfat.rs, ext.rs, ext_write.rs, erofs.rs, erofs_write.rs, iso9660.rs, squashfs.rs, ntfs.rs, apfs.rs, mkfs.rs, mod.rs
│   ├── py.rs            # PyO3 bindings
│   ├── bin/qemu-fs.rs   # cargo CLI, same subcommands as the wheel CLI (driven directly by t_cli_bin)
│   └── lib.rs
├── python/qemu_fs/      # Python package inside the qemu-fs wheel: __init__.py, __main__.py
├── cli/                 # separate qemu-fs-cli distribution: pyproject.toml, qemu_fs_cli/cli.py
├── tests/
│   ├── make_images.py, make_qcow2.py, make_qcow2_variants.py, make_android.py
│   ├── test_all.py      # end-to-end Python tests (with optional e2fsck/fsck.fat/ntfs-3g/pycdlib cross-checks)
│   └── test_external.py # qemu-img, fsck.erofs and xorriso cross-checks (required in CI)
├── .github/             # CI workflow, issue forms, PR template, Dependabot
├── CONTRIBUTING.md, SECURITY.md
├── examples/            # demo.py, qfs_http.py (read-only HTTP file browser)
└── docs/qemu-mapping.md
```

Every layer is a `BlockDevice`, so they stack arbitrarily: `qcow2 → partition → ext4`, `vmdk → partition → FAT32`, `qcow2(overlay) → qcow2(base)`.

## Tests

```bash
python3 tests/make_images.py     # ext4 via mkfs.ext4 + debugfs; NTFS needs mkntfs/ntfscp; exFAT needs mkfs.exfat (EXFAT_TOOLS); SquashFS xattr needs mksquashfs (SQUASHFS_TOOLS); LVM fixtures are pure Python (APFS images are generated on the fly by tests/make_apfs.py)
python3 tests/make_android.py    # pure Python: Android sparse/super fixtures
python3 tests/test_all.py        # 1603 passed, 0 failed in the 1.11.1 verification environment (5 SKIPs: ntfs 64k without mkntfs and 4 ntfs-3g tool checks; fsck.fat, mkfs.exfat and mksquashfs checks are optional when present; the optional pycdlib cross-check runs when installed)
python3 tests/test_external.py --require-tools   # qemu-img check/info on qcow2+ext4, fsck.erofs on EROFS, xorriso on ISO 9660
```

Coverage includes all image formats and filesystems, partition tables, write round-trips, journal replay, Android sparse/super, LVM2, both CLIs, Python exception/import-tree regressions, fuzzing and cross-checks with `e2fsck`/`fsck.fat`/ntfs-3g/`pycdlib`, plus `qemu-img`/`fsck.erofs`/`xorriso` in `test_external.py`. GitHub Actions ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) installs those real tools, builds the wheel and both CLIs, and runs the same commands on every push and pull request. See [CONTRIBUTING.md](CONTRIBUTING.md) for the local setup, [CHANGELOG.md](CHANGELOG.md) and [tests/test_all.py](tests/test_all.py) for the complete per-version list.

Robustness: the repo ships three layers of fuzzing, all demanding that "a malformed image may only raise — never panic, read out of bounds, or allocate huge memory".

```bash
# 1) Runs on stable, deterministic mutations, reproducible
FUZZ_ITERS=2000 cargo test --release --test fuzz_malformed -- --nocapture

# 2) Coverage-guided (needs nightly + cargo-fuzz)
cargo install cargo-fuzz
cargo +nightly fuzz run image fuzz/corpus

# 3) Python side (needs pip install atheris)
python fuzz/atheris_qemu_fs.py fuzz/corpus
```

`tests/fuzz_malformed.rs` seeds from the format fixtures with 10 kinds of mutation (header field flips, random bytes, truncation, zeroing, tail append), wrapping `partition::parse` → `probe_dev` → `open_dev` → `read_at` → `fs::detect` → `list`/`stat`/`read_range`/`read_file`/`list_xattr` in `catch_unwind`; failing samples can be dumped with `DUMP_FAIL=1`, restricted to one format with `FUZZ_ONLY=<label>`. `fuzz/` and `fuzz/atheris_qemu_fs.py` are skeletons for those with a libFuzzer/Atheris setup, sharing `qemu_fs::fuzz::exercise_bytes`.

Write paths are cross-checked with external tools: `fsck.fat -n`, `e2fsck -fn`, `ntfsls` / `ntfscat` / `ntfsfix` all come back clean.

## Known limitations

- **Writes are not crash-consistent**: no journal or write-ordering barriers; use `backup=True` or your own copy before modifying an image.
- **Read-only formats**: exFAT, SquashFS, APFS, Android sparse/super and LVM2 logical volumes are read-only. Writes and formatting target raw/qcow2 images only; formatting (`mkfs`) supports ext4, FAT, EROFS and ISO 9660 only (NTFS has no formatter).
- **EROFS / ISO 9660 writers rebuild the whole image**: every mutation loads the full tree and data into memory, applies the change, and rewrites the image in place; writes are not atomic and the full image size is allocated in memory. EROFS rewrite outputs uncompressed flat-plain inodes with 4096-byte blocks (other block sizes fail clearly), preserves uid/gid/mtime_nsec and refuses images with xattrs or unsupported inode types; ISO rewrite outputs a fresh Rock Ridge + Joliet ISO 9660 filesystem, zero-fills the unused tail, and drops El Torito boot catalogs, UDF, isohybrid MBRs and other non-ISO9660 extensions. See [docs/limitations.md](docs/limitations.md).
- **qcow2 limits**: refcount tables do not grow; snapshot deletion/rollback is not supported; do not write the same image concurrently with QEMU.
- **Large files**: use `open()`/`stream()` instead of `read_file()` (which materialises the whole file and refuses files over 1 GiB on some filesystems).
- **Verification scope**: parsers bounds-check malformed images, but the library does not provide `qemu-img check`-grade integrity checking; writes are validated with external tools and round-trip tests.
- **Build/platform scope**: the published wheel is `manylinux_2_34 x86_64` only; other platforms build from source. Host metadata restore in `extract()` is Unix-only.

See [docs/limitations.md](docs/limitations.md) for the full list: qcow2 write constraints, NTFS/ext4/FAT write boundaries, APFS/SquashFS/LVM2/Android details, xattr rules, streaming behaviour and exception semantics.

## License

The project as a whole is distributed under **GPL-2.0-or-later** (`LICENSE`); evaluate the GPL obligations before any closed-source commercial integration.

- Files ported from QEMU keep their original licence: qcow2/qcow/vmdk/vpc/bochs/cloop/dmg/parallels are MIT, vdi is GPL-2.0-or-later, qed/vhdx are LGPL-2.0-or-later; per-file SPDX headers and `NOTICE` list the origin and copyright holders.
- `src/fs/*`, `src/io.rs`, `src/partition.rs`, `src/py.rs`, `src/bin/*`, `python/qemu_fs/*` are original to this project under GPL-2.0-or-later.
- ext4 block-group bitmap initialisation is implemented independently from the on-disk format (matching the kernel's `ext4_init_block_bitmap()` semantics), not a line-by-line kernel port.
- The corresponding source for the LGPL parts is this repository.
