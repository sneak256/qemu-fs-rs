# qemu-fs

[English](README.md) | [简体中文](README.zh-CN.md)

**A disk image filesystem tool** — read and write ext4/FAT/NTFS, format ext4/FAT, and read exFAT/EROFS/SquashFS/APFS *inside* qcow2, raw, vmdk and vhdx images (plus Android sparse images and Android `super.img` logical partitions), with LVM2 logical-volume scanning, from Python or the CLI. No root, no mount, no FUSE, no `qemu-img`.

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

The block-layer format parsing of QEMU disk images is ported into a **pure Rust library**, with a **Python extension** (PyO3) and a command-line tool. There is no dependency on QEMU, qemu-img or any C library: open qcow2 / vmdk / vdi / vpc / vhdx images straight from Python, browse partitions and filesystems, write in place on raw / qcow2, and format volumes from scratch.

The reference implementation is `qemu-src/` (a `git clone --depth 1` of QEMU master); every format was ported against `block/*.c` — see [docs/qemu-mapping.md](docs/qemu-mapping.md). Version history lives in [CHANGELOG.md](CHANGELOG.md).

## Features

- **13 image formats**: raw, qcow2 (v2/v3 — compressed clusters, extended L2, backing chains, snapshot metadata, cluster allocation + refcounts + COW writes), qcow (v1), vmdk (monolithicSparse / streamOptimized / flat), vdi, vpc (VHD fixed/dynamic), qed, bochs, cloop, dmg (UDIF), parallels, vhdx, android_sparse (read-only)
- **Partition tables**: MBR (including extended partition chains), GPT (type names, partition names, GUIDs)
- **Filesystem read**: FAT12/16/32, exFAT (multi-segment UTF-16 names, upcase table, FAT chains and NoFatChain, ValidDataLength; read-only), ext2/3/4 (extent trees + triple indirect blocks + inline_data), NTFS (MFT + runlists + directory B+ trees + LZNT1 + ADS + reparse points), SquashFS 4.0 (gzip/xz/lz4/zstd, fragments, sparse blocks, symlinks, `user./trusted./security.` xattr tables; read-only), EROFS (flat/inline/chunk, compact/extended inodes, LZ4 full/compact indexes, symlinks), APFS (unencrypted volumes: directories, symlinks, xattrs, sparse/fragmented extents, multi-volume containers, volume groups with 64-bit system-volume inodes, sealed volumes, decmpfs compression; read-only)
- **Filesystem write**: FAT, ext4 and NTFS create file, mkdir, overwrite, delete and rename; ext4 adds sparse truncate/extend, chmod/set_meta and directory rename with `..`/parent link-count updates; NTFS adds sparse truncate/extend, hard links, Windows symlink reparse points, `$STANDARD_INFORMATION`/`$FILE_NAME` mtime updates, alternate data streams (read/write/truncate/delete) and extended attributes (`$EA_INFORMATION`/`$EA`, resident or non-resident); `fs.open(path, "wb")` streams large files in bounded chunks; `import_tree` / `extract` and both CLIs stream regular files in 1 MiB chunks, preserving mode, mtime and symlinks on ext4 (mtime and symlinks on NTFS) — no root, no FUSE
- **Android sparse & super**: read Android sparse images (RAW/FILL/DONT_CARE/CRC32 chunks, expanded lazily without allocating the whole image) and their raw payloads; parse Android `super.img` LP metadata (v10.0–10.2, primary/backup geometry and metadata slots, `_a`/`_b` slot suffixes, linear and zero extents, groups and block devices) and expose each logical partition as a read-only `BlockDevice` with its inner filesystem detected automatically — no `simg2img` / `lpunpack` needed (`Image.super_partitions()` / `SuperPartition`)
- **LVM2 logical volumes**: scan raw PVs and MBR/GPT partitions for LVM2 labels/MDA metadata (including wrapped metadata), resolve VG/PV ids across disks, read linear and single-stripe segments, and report thin/striped/RAID volumes as unavailable with a reason. Logical volumes are read-only (`Image.logical_volumes()` / `LvmVolume`)
- **Write protection**: writable opens use `flock` to keep out concurrent qemu-fs processes and `fcntl(F_GETLK)` to detect QEMU / qemu-img write locks; `backup=True` creates a sparse, atomic `.bak` on first write; journal replay on a read-only image happens on a temporary copy
- **Native Python API**; **format ext4 / FAT12 / FAT16 / FAT32 from scratch**. The CLI is a separate distribution, [`qemu-fs-cli`](https://pypi.org/project/qemu-fs-cli/)
- Pure Rust core, no runtime dependencies

## Installation

```bash
pip install qemu-fs            # library only
pip install qemu-fs-cli        # optional: the qemu-fs command (depends on qemu-fs)

# Build a wheel from source (Rust 1.88+)
cd qemu-fs-rs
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

A two-partition disk no longer "picks the first one":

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
- `filesystem(replay=True)` on a read-only image copies it to the system temp directory, replays the journal on the copy, and deletes the copy right after opening — the original is untouched; `replay_copy=False` restores the old "must be explicitly writable" behaviour.

## Formatting

Create a filesystem from scratch without `mke2fs` / `mkfs.fat`, writing image blocks directly. New files are supported for raw only; existing raw/qcow2 can also be formatted in place.

```python
import qemu_fs

# Create a new 64 MiB raw image and format it; size is only used at creation
img = qemu_fs.mkfs("disk.raw", "ext4", size=64 << 20, label="ROOT")
fs = img.filesystem()

# Format an existing image in place; an existing filesystem/partition table/non-zero data needs an explicit force
img = qemu_fs.open("disk.qcow2", writable=True, backup=True)
fs = img.format_fs("fat32", label="DATA", force=True)
```

`ext4` uses 4096-byte blocks, extents, filetype, large_file and ext_attr / extra_isize (256-byte inodes with `i_extra_isize=32` to carry xattrs); it does not create a journal, lost+found or metadata_csum, so the write path needs no journal replay and the existing `ext4` writer can maintain it directly. All three target formats zero the first 4 KiB of the image before writing their own structures, to avoid leaving the previous filesystem's superblock signature behind (ext4/EROFS live at 1024, FAT/NTFS/MBR at 0) — otherwise FAT32's 32 reserved sectors would not touch 1024, `detect` would keep recognising the new volume as the old ext4/EROFS, and writes would land in the old structures. `fat` picks FAT12/16/32 from the image size by default, or takes `fat_bits=12/16/32` explicitly. Formatting is destructive: with an existing filesystem, partition table, or non-zero data at the start of a raw image, it refuses without `force=True`.

```bash
qemu-fs mkfs disk.raw ext4 --size 64M --label ROOT
qemu-fs mkfs disk.raw fat32 --size 64M --label DATA
qemu-fs mkfs disk.img ext4 --force --label NEW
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
| | `.create(path, data=None, mode=None, mtime=None)` `.mkdir(path, mode=None, mtime=None, parents=False)` `.write_file(path, data, mode=None, mtime=None)` `.write_text(path, str)` | Create/overwrite; mode persists on ext4 only, mtime persists on ext4 and NTFS, FAT ignores both; overwriting an NTFS file keeps its ADS, hard links and EAs and clears a reparse point |
| | `.remove(path)` / `.unlink(path)` | Delete (FAT/ext4/NTFS; NTFS rebuilds the directory index) |
| | `.rename(src, dst)` `.truncate(path, size)` `.chmod(path, mode)` `.set_meta(path, mode=None, mtime=None)` | Rename/move (ext4 with POSIX overwrite/subtree checks; NTFS files and directories, including case-only and hard-linked names), sparse truncate or extend (ext4 and NTFS), permission/mtime updates (mode on ext4; mtime on ext4 and NTFS); NTFS chmod is a no-op, FAT rejects rename/truncate |
| | `.symlink(path, target, mode=None, mtime=None)` `.link(src, dst)` `.listxattr(path)` `.getxattr(path, name)` `.setxattr(path, name, value)` `.removexattr(path, name)` `.import_tree(src_dir, dest=None, overwrite=False, skip_existing=False)` `.extract(dest, *, overwrite=False, allow_symlinks=False, allow_absolute_symlinks=False, preserve=True)` | Symlinks (ext4; Windows symlink reparse points on NTFS), hard links (ext4/NTFS; NTFS files only), extended attributes (ext4 read/write; NTFS EAs read/write; SquashFS/APFS read-only), and directory tree ↔ image. On ext4 mode/mtime of files, directories and the root are preserved/restored, and symlinks are kept; NTFS preserves mtime and symlinks. The return value is the count of files and symlinks; directories are created but not counted |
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

Partitions/filesystems: MBR, GPT, FAT12/16/32, exFAT (read-only), ext2/3/4, NTFS, EROFS, SquashFS, APFS (read-only), plus LVM2 PV scanning (raw disks and MBR/GPT partitions; Linux LVM type `e6d6d379-...`) and Android super LP metadata (raw or Android sparse; logical partitions mapped through linear/zero extents, read-only). LVM2 supports linear and single-stripe segments (`striped` with `stripe_count=1`); thin, striped/RAID with stripe_count > 1 and missing PVs are listed with `available=False` and a reason.

Filesystem read/write matrix:

| Filesystem | Read | Create file/dir | Overwrite | Delete | Rename | Notes |
|---|---|---|---|---|---|---|
| FAT12/16/32 | ✅ | ✅ | ✅ | ✅ | ❌ | 8.3 + LFN, FAT32 FSInfo maintained; no POSIX mode; rename/truncate unsupported |
| exFAT | ✅ | ❌ | ❌ | ❌ | ❌ | read-only; FAT chains and NoFatChain, upcase-table lookup, UTF-16 long names, timestamps, ValidDataLength; no write support |
| ext2/3/4 | ✅ | ✅ | ✅ | ✅ | ✅ | needs metadata_csum; extent trees up to depth 5; htree directories rewritten as linear on write; dirty volumes get jbd2 replay first; mode/mtime preserved; xattr list/get/set/remove (including external blocks); hard links; sparse truncate/extend, chmod/set_meta, POSIX directory/file rename |
| NTFS | ✅ | ✅ | ✅ | ✅ | ✅ | MFT/runlist/`$Bitmap` writes; sparse truncate/extend (resident ↔ non-resident, zero-fill, tail zeroing); hard links with per-link delete/rename/case-only rename; symlink reparse points (`IO_REPARSE_TAG_SYMLINK`, followed in path resolution, exposed via `stat`/`readlink`); mtime updates on `$STANDARD_INFORMATION` and all `$FILE_NAME` attributes; alternate data streams (read/write/truncate/delete, resident or non-resident); EAs in `$EA_INFORMATION`/`$EA` (resident or non-resident, 64 KiB total, ASCII names); directory index uses volume `$UpCase` collation everywhere (resident root inserts, first INDX spill, rebuild, lookup), `$INDEX_ROOT` block size (4 KiB blocks on 64 KiB clusters), `$MFTMirr` sync; delete/rename/build allocation bounds and limits below apply |
| EROFS | ✅ | ❌ | ❌ | ❌ | ❌ | flat/inline/chunk, compact/extended inodes, LZ4 compression; read-only |
| SquashFS 4.0 | ✅ | ❌ | ❌ | ❌ | ❌ | gzip/xz/lz4/zstd, fragments, sparse blocks, symlinks; read-only; full xattr table + xattr-id parsing (basic/extended inodes, OOL values) for `listxattr`/`getxattr` |
| APFS | ✅ | ❌ | ❌ | ❌ | unencrypted volumes; multiple volumes mounted under `/`, sealed volumes (hashed/header-less catalog + file-extent tree + integrity metadata), symlinks, xattrs (inline + data stream), sparse/fragmented extents, decmpfs compression (zlib, plain, LZVN/LZFSE, LZBITMAP); read-only; encrypted volumes are listed but unavailable; Fusion and snapshots unsupported |

## Architecture

```
qemu-fs-rs/
├── src/
│   ├── io.rs            # BlockDevice, FileDevice, SubDevice, flock/F_GETLK, endian helpers
│   ├── format/          # one file per format, ported against QEMU block/*.c; android_sparse.rs
│   ├── partition.rs     # MBR / GPT
│   ├── lvm.rs           # LVM2 PV/MDA/CRC + text metadata scan and LV mapping
│   ├── android_super.rs # Android super LP geometry/metadata/extents + partition devices
│   ├── fs/              # fat.rs, exfat.rs, ext.rs, ext_write.rs, erofs.rs, squashfs.rs, ntfs.rs, apfs.rs, mkfs.rs, mod.rs
│   ├── py.rs            # PyO3 bindings
│   ├── bin/qemu-fs.rs   # cargo CLI, same subcommands as the wheel CLI (driven directly by t_cli_bin)
│   └── lib.rs
├── python/qemu_fs/      # Python package inside the qemu-fs wheel: __init__.py, __main__.py
├── cli/                 # separate qemu-fs-cli distribution: pyproject.toml, qemu_fs_cli/cli.py
├── tests/
│   ├── make_images.py, make_qcow2.py, make_qcow2_variants.py, make_android.py
│   └── test_all.py
├── examples/            # demo.py, qfs_http.py (read-only HTTP file browser)
└── docs/qemu-mapping.md
```

Every layer is a `BlockDevice`, so they stack arbitrarily: `qcow2 → partition → ext4`, `vmdk → partition → FAT32`, `qcow2(overlay) → qcow2(base)`.

## Tests

```bash
python3 tests/make_images.py     # ext4 via mkfs.ext4 + debugfs; NTFS needs mkntfs/ntfscp; exFAT needs mkfs.exfat (EXFAT_TOOLS); SquashFS xattr needs mksquashfs (SQUASHFS_TOOLS); LVM fixtures are pure Python (APFS images are generated on the fly by tests/make_apfs.py)
python3 tests/make_android.py    # pure Python: Android sparse/super fixtures
python3 tests/test_all.py        # 1522 passed, 0 failed in the 1.10.1 verification environment (5 SKIPs: ntfs 64k without mkntfs and 4 ntfs-3g tool checks; fsck.fat, mkfs.exfat and mksquashfs checks are optional when present)
```

Covers data reads for every format (compressed clusters, extended L2, backing chains), metadata, MBR/GPT, FAT/exFAT/ext4/NTFS/SquashFS/APFS reads (cross-extent, cross-runlist, 80-entry indexed directories, four SquashFS compressors with a 300-entry directory, SquashFS xattr values including binary/empty/long OOL values, generated APFS unsealed/sealed/multi-volume/volume-group/64-bit-inode/Unicode/encrypted/malformed images with xattrs, symlinks and decmpfs compression, UDIF raw/zlib/ignored chunks and GPT-without-MBR partitions), write round-trips for three filesystems, ext4 inline_data and htree, heavily fragmented files, dirty-volume journal replay, NTFS compressed streams and ADS, qcow2 snapshot COW / sparse L1 / multi-L1 / cross-refcount-block, what 1.7.0 added: SquashFS xattr table parsing, exFAT read-only support, LVM2 raw/MBR/GPT PV scan and LV mapping (including wrapped MDA metadata, unavailable thin/striped reasons, and ext4 inside an LV), NTFS delete/rename with index rebuilds and `ntfsfix -n`, ext4 rename/chmod/truncate (including inline images) verified with `e2fsck -fn`, and new CLI commands `lvs`/`--lv`/`rename`/`chmod`/`truncate`/`symlink`/`readlink` in both the wheel and cargo CLIs; plus the 1.7.1 regressions: sparse ext4 truncate with `debugfs punch` + `e2fsck -fn`, non-directory parents and `.`/`..` leaf rejection (image bytes unchanged), NTFS case-only renames, UTF-16/`$UpCase` collation and hard-link refusal, and optional 64 KiB-cluster / 4 KiB-index-block NTFS multi-leaf rebuilds verified with `ntfsfix -n`. The 1.7.2 regression (`t_ntfs_172`) uses an independent raw NTFS parser to assert that a new resident `$INDEX_ROOT` and the exact first spill to an INDX block are already ordered by the volume `$UpCase` table (`strasse` < `straße` < `😀emoji`). The 1.8.0 regression (`t_ntfs_180`) exercises the complete NTFS write path through the Python API, raw MFT/index/EA/reparse parsing, the Python CLI and ntfs-3g (`ntfsfix -n`, `ntfsls`, `ntfscat`, `ntfsinfo`): timestamps on files/directories/hard links, resident/non-resident/sparse truncate and zero-fill, ADS CRUD/truncate, resident and non-resident EAs (up to 60 KiB), hard-link semantics, symlink resolution through parent and leaf paths, compressed-stream refusal and rewrite-to-plain, resident index order and directory flags. The 1.9.0 additions (`t_android_sparse`, `t_android_super`) cover Android sparse RAW/FILL/DONT_CARE/CRC32 chunks, cross-chunk and end-of-image reads, malformed headers/chunks, sparse-wrapped EROFS and super images, LP geometry/metadata primary and backup fallback, version 10.0–10.2 headers, slot suffixes, linear/zero extents, unavailable-partition reasons, auto-detection and conflict errors, plus `superls`/`--super-partition`/`--super-slot` in both CLIs and `qfs_http.py` serving files from a logical partition. The 1.9.1 regressions cover exact sparse chunk payload lengths (extra RAW/FILL/DONT_CARE/CRC32 payload rejected), metadata slots above 1 and skipping invalid suffix-flagged slots, `super_slot`-only auto-selection, rejection of `replay`/`force` on auto super paths, strict Rust CLI global options and `--super-slot` validation, `superls` rejecting `--super-partition`, and `qfs_http.py` serving a slot-only super image. The 1.9.2 cleanups add checks for the unified super replay/force error on raw and sparse-wrapped super images, `replay_copy=False` on read-only super, human-readable slot numbers in slot-only errors, Python CLI rejection of negative/overflowing `--super-slot` with exit status 2, and Rust CLI sparse-super replay/force rejection. The 1.10.0 streaming-write regression (`t_stream_write`) covers ext4/FAT32/NTFS chunked writes (varied sizes, multi-flush payloads, overwrite/shrink, empty files, NTFS 700/701-byte resident boundary, hard links, exception/drop abort, wrong-direction and invalid modes, legacy positional `follow`, Python and Rust CLI `put`, post-close `set_meta`, and `e2fsck -fn` cleanliness). The 1.10.1 usability regression (`t_ux_101`) covers standard Python path exceptions and full-path messages (including host-side missing files), `ENOTEMPTY` as `OSError`, `flush()` on writers raising `NotImplementedError`, `mkdir(parents=True)`/`mkdir -p` idempotence and atomic `..` rejection, `import_tree` auto-creation, pre-validation of the host source, conflict preflight and `overwrite`/`skip_existing` merging, `--json` rejection on write commands, destination normalization for `put`, `Entry.to_dict()`/CLI JSON schema (`mode`/`mode_str`/`mtime_unix`), root xattr support, swapped `put` arguments and source checks, backup reuse and `--backup-strict` (including `mkfs`), global option placement after subcommands, `stat --no-follow` on dangling symlinks, empty listings, walk depth validation/notes, Rust CLI multi-partition rejection and `extract` flags. Sparse fixtures are byte-identical to AOSP `simg2img` output; `super.img` metadata and extracted logical partitions were cross-checked against AOSP `liblp` (`ReadMetadata`).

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

- **Writes are not crash-consistent**: no dirty bit, no write-ordering barriers, no journal; a power cut can leave leaked clusters or half-written state. Use `backup=True` or make your own copy before writing.
- **qcow2 refcount tables do not grow**: table capacity is fixed at creation; host clusters beyond its coverage raise `refcount table is too small`; refcount blocks are allocated on demand. Snapshot deletion/rollback is not supported.
- **Do not write the same image as QEMU**: the library detects an existing holder at open time via `flock` + `F_GETLK` and refuses, but it does not coordinate writes with QEMU; QEMU started after the library has opened the image may still grab the lock — close QEMU first.
- **ext4 sparse files**: the logical size may exceed the volume size; `stat().size` agrees with `read_range()`, and blocks past the volume read as zero; `read_file()` errors on files over 1 GiB — use `read_range()`/`open()` instead.
- **SquashFS boundaries**: directory streams are capped at 64 MiB; lzma/lzo compression is explicitly reported as unsupported at `open()`; `extract()` handles regular files, directories and symlinks only and errors on fifo/device nodes; xattrs are read-only (`listxattr`/`getxattr`, prefix names such as `user.`, `trusted.`, `security.`), with limits of 4096 attributes per inode and 16 MiB per attribute value; OOL xattr values are supported.
- **exFAT boundaries**: read-only — writes raise `exfat: filesystem is read-only`. Directory enumeration, UTF-16 multi-segment names, upcase-table case-insensitive lookup, FAT chains and NoFatChain contiguous streams, valid-volume zero fill for `ValidDataLength < DataLength`, timestamps and read-only detection/attributes are supported. TexFAT/transactional exFAT, encryption and allocation bitmap consistency checks are not implemented; the sector-size/cluster-size combinations are validated but only 512-byte sectors are covered by fixtures.
- **Android sparse / super boundaries**: both layers are read-only (`writable=True` is rejected on the wrapper, and logical partitions are always read-only). Replay/force on raw, sparse-wrapped or auto-detected super images is rejected with `journal replay/force is not supported on Android super logical partitions` before any temporary copy; other read-only sparse/super wrappers report a layer-specific error. Sparse chunks require exact payload lengths (RAW `data_len == output`, FILL/CRC32 4 bytes, DONT_CARE 0 bytes); CRC32 checksums are skipped after bounds validation, and only the standard 28-byte header is accepted. Super parsing supports LP metadata version 10.0–10.2, up to 64 slots, single block-device linear and zero extents, slot suffix `_a`/`_b` (only defined for slot 0/1; slots above 1 are readable when no partition/group/device carries the suffix flag, and `slot=None` skips slots whose suffix flags are invalid); non-linear targets (e.g. `ZERO` is mapped, unknown/custom targets are reported unavailable), multi-device super layouts, disabled partitions and out-of-range extents are listed with `available=False` and a reason; metadata checksums are verified with SHA-256. No journal replay or writes inside a super image: `filesystem(replay=True/force=True)` is rejected, `superls` rejects `--super-partition` (use `--super-slot`), and reads use `open()`/`filesystem()`.
- **LVM2 boundaries**: metadata scanning is read-only and supports entire-disk PVs and MBR/GPT partitions with the Linux LVM type GUID; multiple PVs in one VG are matched by normalized PV UUID, and the highest metadata `seqno` wins. Only linear and single-stripe (`stripe_count=1`) segments are mapped; thin/thin-pool, striped with `stripe_count>1`, RAID, mirror, snapshot, cache and missing PVs are reported in `logical_volumes()` with `available=False` and a `reason`. LVM metadata text is parsed but never written; device-mapper labels, duplicate PV resolution policies and non-4KiB extent sizes beyond metadata-encoded extent_size are not covered by tests. Logical volumes are exposed as read-only `BlockDevice` views (`LvmVolume.open()` returns an `Image`, `LvmVolume.filesystem()` detects their contents).
- **APFS boundaries**: read-only — every mutation raises `apfs: filesystem is read-only`. Encrypted volumes are listed in the top-level directory but raise `apfs: volume '...' is encrypted; encrypted APFS volumes are not supported` when accessed (no decryption is attempted). Fusion containers and snapshots are not handled. Volume groups are supported by keeping the root inode at 2 and keeping full 64-bit file ids internally (the system volume inode space bit 59 is preserved; `Entry.inode` is the low-32-bit compatibility view, `Entry.inode64` has the full value). Hashed directory lookups compare names after Unicode full case folding (when case-insensitive) and canonical NFD decomposition; Apple's exact APFS Unicode table version may differ on rare code points. `read_file()` refuses files above 1 GiB (use `read_range()`); inline decmpfs payloads above 16 MiB and xattr data streams above 64 MiB are rejected instead of allocated. LZVN/LZFSE decompression uses `ferrosys-lzfse`, but the generated test fixtures only cover zlib, plain and LZBITMAP compression (no LZVN/LZFSE compressor exists in the test environment).
- **Streaming reads and writes**: `fs.read_range(path, offset, length)` fetches only the blocks covering that range; `with fs.open(path) as f:` yields a `File` supporting `read(n)` (default 1 MiB, sliced internally at 1 MiB), `seek`/`tell`, `chunks(n)`, iteration, and `stream(path, chunk_size)`. ext4 resolves by extent (including indirect blocks), FAT walks the cluster chain skipping unrelated clusters, NTFS walks the $DATA runlist, and EROFS uncompressed layouts are read block-by-block; EROFS compressed inodes and NTFS compressed streams still decode the whole file before slicing (compression units are not independently addressable). For large writes, `with fs.open(path, "wb") as f:` returns a `File` whose `write(data)` accepts bytes-like chunks of any size and returns the byte count; mode strings are `"rb"`/`"r"` (default) and `"wb"`/`"w"`, while the legacy positional bool `open(path, False)` still means `follow=False`. `bytes`/`bytearray` inputs are read zero-copy and fed in internal 1 MiB slices; other bytes-like objects (e.g. `memoryview`) are sliced via Python in 1 MiB pieces so each temporary conversion is at most 1 MiB (non-sliceable objects fall back to a copied value). Peak memory thus stays bounded by the caller's buffer plus about 1–2 MiB (1 MiB flush buffer per filesystem; NTFS keeps files ≤700 bytes resident until close, falling back to non-resident if extra hard links/attributes fill the MFT record). ext4 allocates/writes data blocks in runs capped at 32768 blocks per initialized extent (the `ee_len` limit) and commits the extent tree, size and timestamps on close; FAT creates/truncates the directory entry at open, chains clusters as data arrives and updates the entry on close; NTFS allocates/writes/chains clusters, writes resident or non-resident `$DATA`, updates MFT metadata and refreshes hard-link directory keys on close. If a write fails, or the `with` block raises, or the handle is dropped without `close()`, the writer aborts and frees newly allocated blocks; because the file is created/truncated at open it remains empty. `close()`/clean context exit commits; `flush()` on a writer raises `NotImplementedError` (it is not a silent no-op). Streaming writes cover the default file stream on ext4/FAT/NTFS only; NTFS alternate data streams still use `write_stream(path, name, data)` with a whole `bytes` value. `import_tree()`, `extract()` and both CLIs' `put` stream regular files in 1 MiB chunks.
- **`read_file()` still materialises the whole file**: reading a 3.9 GB `vmlinux` takes 3.9 GB of RAM. For large files, use `open()`/`stream()` and write to disk yourself; `extract()` now streams regular files in 1 MiB chunks.

- **FAT ignores mode/mtime; NTFS ignores mode**: NTFS persists mtime in `$STANDARD_INFORMATION`/`$FILE_NAME` and `extract` restores host file times from the reported mtime; `chmod` is a no-op on NTFS (no POSIX mode).
- **Metadata types**: the numeric fields of `info()` and `Entry.mtime` come back as strings (`Entry.mtime_unix` gives raw seconds); `Entry.mode` is an integer including the `S_IFREG/S_IFDIR` type bits — compare with `& 0o7777`; `Entry.to_dict()` and CLI JSON use the same integer `mode` plus `mode_str`.
- **Exceptions**: path failures map to standard Python classes (`FileNotFoundError`, `FileExistsError`, `IsADirectoryError`, `NotADirectoryError`); invalid `open()` modes raise `ValueError`; wrong-direction file operations, read-only filesystems, malformed images and unsupported features raise `RuntimeError`. Error messages include the full requested path and missing component where applicable. `extract()` conflicts mention both the Python keyword and the CLI flag.
- **extract metadata restore is Unix-only**: on Windows builds permission/time restore is a no-op.
- **Host symlink policy**: with `overwrite=False`, any existing file or symlink on the host is refused. With `overwrite=True`, a regular file in the image never overwrites a host symlink (`O_NOFOLLOW`); a symlink in the image may replace the host link itself, implemented by `unlinkat` to remove the link and `symlinkat` to create it — the link target is never followed or written. A directory can't be replaced by a file or link.
- **extract always does a whole-tree preflight first**: on an existing file, a host symlink, or a disabled/escaping image link, it lists the conflicts and fails before writing a single byte (up to 20 entries, then only the remaining count); it also does a conservative free-space check against the logical sizes, failing before writing if space is short. The preflight is not atomic: a conflict created by another process after the scan can still fail the write midway, and disk I/O or permission errors after the preflight can leave a partial tree behind. A failed new-file write deletes the partial new file; a failed `overwrite=True` write goes to a temp file in the same directory and only `rename`s over on success, so the original target survives and the temp file is removed; if the process is SIGKILLed, `.qfs-tmp-*` files may remain and need manual cleanup. Errors report the path, bytes written/total and the cleanup result; other files already completed are not rolled back, and there is no continue or per-item failure list.
- **Formatting scope**: `ext4` supports 4096-byte blocks only, and creates no journal / lost+found / metadata_csum; `format_fs` formats the whole image and does not touch partitions inside a partition table. Formatting overwrites the target: an existing filesystem/partition table/non-zero data needs `force=True`.
- **Backup superblocks are format-time snapshots**: each block group's backup superblock/GDT is written once at format time and later allocations do not update them (the same semantics as `mke2fs`'s `sparse_super`). So running `e2fsck -fn -b 32768` on a used image reports free block/inode and directory count differences — expected, not corruption; the purpose of `e2fsck -b` is to locate the filesystem from a backup and then check and fix everything, which loses no data. A freshly formatted image checks clean with `-b`.
- **Only the primary partition table is wiped**: formatting zeroes the first 4 KiB only, covering the MBR/GPT primary header, the FAT/NTFS boot area and the ext/EROFS superblock; the GPT backup header and backup partition entries at the end of the disk are not cleared. `qemu_fs.partitions()` no longer sees the old table and `blkid`/`file` recognise the new filesystem, but `gdisk`/`parted` may still offer to recover the old partition table — the recovered partitions would cover the new volume, so don't do that. For a full re-partition, clear the last 16.5 KiB yourself.
- **`read_text()` decoding is strict**: `encoding=` accepts any Python codec (e.g. `gbk`), default UTF-8; invalid bytes raise `UnicodeDecodeError` and are no longer silently replaced with ``.
- **No context manager**: `with qemu_fs.open(...)` is currently unavailable; file handles and write locks are released when the object is dropped (CPython refcounting/GC). For deterministic release, `del img` and `gc.collect()` explicitly.
- **`create()` / `write_file()` accept bytes-like only**: passing `str` gives a clear error; `encode()` it first or use `write_text()`.
- **NTFS write capabilities**: `capabilities()` reports read/write/create/mkdir/remove/rename/truncate/symlink/mtime/xattr/link all `true`, `chmod` `false` (no POSIX mode). Writes cover MFT records, `$MFTMirr`, `$Bitmap`, data/ADS runlists, resident/non-resident `$EA`, stubbed `$REPARSE_POINT` symlinks, hard links and directory indexes. Limits: no NTFS formatter (`mkfs` is ext4/FAT only); EFS-encrypted files reject writes; LZNT1 compression is not written (overwriting a compressed file converts it to uncompressed, truncating a compressed stream raises an error asking for `write_file`); only one MFT record is used per file — there is no attribute-list/extension-record support, so a file whose attributes exceed the 1024-byte MFT record (for example more than a few large non-resident ADS/EAs) returns `ntfs: record is too small to hold the attributes`; symlink reparse data is resident and therefore length-limited by the record; hard links are files only; runlist delta encoding uses `i16` (very large single-run jumps raise an error); write operations are not crash-consistent (no journal/transaction); node ownership/security descriptors are not written. Directory index growth: a new directory's resident `$INDEX_ROOT` spills once to a single allocated INDX block; when `$INDEX_ALLOCATION` already exists, insert/delete/rename rebuild the depth-1 index inside the already allocated INDX blocks and return `directory index is full` rather than allocating more blocks. Directory entries are sorted with the volume's `$UpCase` table using 1:1 UTF-16 code-unit collation (Windows/ntfs-3g order, including non-BMP names) in every path: resident `$INDEX_ROOT` inserts, the first `$INDEX_ALLOCATION` spill, lookups and rebuilds; index block size comes from `$INDEX_ROOT`, so 4 KiB index blocks on 64 KiB-cluster volumes use sector-based INDX VCNs. Case-only renames update the stored name; `$FILE_NAME` parent/name updates apply to the primary name. `$EA_INFORMATION`/`$EA` handle names up to 255 printable ASCII characters, values up to 65535 bytes and a 64 KiB combined EA budget; case-insensitive name replacement follows ntfs-3g rules. Windows absolute symlink targets such as `\??\C:\...` are stored verbatim but cannot be resolved into the image namespace (relative and image-absolute targets resolve).

- **Replay copies do not include the backing chain**: on a read-only image with an external backing file, the automatic copy may not find the backing file and errors; prepare a complete copy first.
- **Encryption / differencing images**: qcow2 AES/LUKS is only recognised and rejected; vdi/vpc/vhdx/qed child disks are explicitly rejected; qcow2 backing chains are capped at 8 levels and off by default.
- **vmdk** supports single files only (monolithicSparse, streamOptimized, flat); `twoGbMaxExtent*` is unsupported.

- **ext4** requires `metadata_csum`; encrypted/casefold directories are unsupported; `meta_bg` volumes refuse writes. `truncate` frees tail extent blocks (merging physical runs and zeroing the partial last block), grows sparsely by updating `i_size`, and falls back to whole-file rewrite for inline or non-extent files (capped at 64 MiB for inline files). `rename` supports files and directories across parents (updates `..` and parent `nlink`, degrades htree directories to linear), POSIX overwrite checks, and rejects moving a directory into its own subtree. `chmod`/`set_meta` persist POSIX mode/mtime on ext4, while NTFS persists mtime only and treats chmod as a no-op; FAT rejects truncate/rename.
- **ext4 extended attributes (xattr)**: `listxattr` / `getxattr` / `setxattr` / `removexattr` support the `user.` / `trusted.` / `security.` / `system.` namespaces, with values packed 4-byte aligned: they go into the inode body (`128 + i_extra_isize`) if they fit, otherwise an external xattr block is allocated/reused and accounted for in `i_blocks`, and the block is freed when shrinking back. `system.data` carries inline_data and is preserved but not exposed; `system.posix_acl_*` sharing an inode with `system.data` gets no special handling (read and written as-is). Writing an attribute also sets the superblock's `ext_attr` (compat `0x8`) and `extra_isize` (ro `0x40`) bits — without them e2fsprogs ignores inode-body attributes entirely, which was the case for images made by early `qemu_fs mkfs`; writes now fill them in, refreshing the primary superblock and each block group's backup (backup GDT counts are still snapshot semantics, so `e2fsck -b` count diffs are expected). Old inodes with `i_extra_isize=0` have no body space, so attributes always go to an external block — even one byte takes a whole block. `i_blocks` is always recomputed by `recompute_i_blocks()` (data blocks + extent index blocks + external xattr blocks): overwrite, truncate, attribute shrink and delete all take the same path, no more ±8 accumulation. An external block's `e_hash` follows e2fsprogs' rotate-left algorithm (5-bit name hash, value as 32-bit little-endian 16-bit halves) and `h_hash` stays 0 (blocks are not shared, matching `debugfs`).
- **ext4 hard links**: `link(src, dst)` creates a new one and increments `i_links_count`; with several directory entries pointing at one inode, `stat().inode` is the same, `remove()` just decrements the count and data blocks are freed only when the last link is gone. Existing targets, directories (`hard links to directories are not supported`) and missing sources are refused. `Entry.nlink` gives the hard-link count directly (ext reads `i_links_count`, NTFS the MFT link count; FAT/EROFS/SquashFS return `None`). NTFS has both capabilities too (`Entry.nlink` reflects the MFT link count). FAT has neither: `xattr: <kind> has no extended attributes (ext2/3/4, NTFS, APFS and SquashFS only)`, `link: hard links are not supported on <kind>`.
- **Exceptions, string metadata and legacy names**: path failures use standard Python exceptions (`FileNotFoundError`, `FileExistsError`, `IsADirectoryError`, `NotADirectoryError`), other errors `RuntimeError`; `info()` numeric fields and `Entry.mtime` are strings; `Entry.mode` includes type bits; `ls`/`list`, `remove`/`unlink`, `readlink`/`read_link` all coexist; `Entry.inode` is only the low 32-bit view — use `Entry.inode64` (and `inode64` in CLI JSON) for the full inode number.
- **Release scope**: the wheel is `manylinux_2_34 x86_64` only; the sdist omits old fixtures such as `tests/images/disk.qcow2` and the `dual.img` case is skipped; the library does not provide `qemu-img check`-grade integrity checking.
- The parser bounds-checks malformed images (no panic) but does not provide `qemu-img check`-grade integrity checking; the current environment has no `qemu-img`, so qcow2 writes are verified against an independent parser and the semantics of the QEMU source.

## License

The project as a whole is distributed under **GPL-2.0-or-later** (`LICENSE`); evaluate the GPL obligations before any closed-source commercial integration.

- Files ported from QEMU keep their original licence: qcow2/qcow/vmdk/vpc/bochs/cloop/dmg/parallels are MIT, vdi is GPL-2.0-or-later, qed/vhdx are LGPL-2.0-or-later; per-file SPDX headers and `NOTICE` list the origin and copyright holders.
- `src/fs/*`, `src/io.rs`, `src/partition.rs`, `src/py.rs`, `src/bin/*`, `python/qemu_fs/*` are original to this project under GPL-2.0-or-later.
- ext4 block-group bitmap initialisation is implemented independently from the on-disk format (matching the kernel's `ext4_init_block_bitmap()` semantics), not a line-by-line kernel port.
- The corresponding source for the LGPL parts is this repository.