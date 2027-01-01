# Changelog

## Unreleased

- **GitHub Actions CI**: `.github/workflows/ci.yml` runs on pushes, tags, pull requests and manual dispatch. It installs real external tools (`qemu-img`, `fsck.erofs`, `xorriso`, `e2fsck`, `fsck.fat`, `ntfs-3g`, `mkfs.exfat`, `mksquashfs`), builds fixtures, runs `cargo check --all-targets --locked`, `cargo test --release --locked`, builds the Rust CLI and the wheel + `qemu-fs-cli`, then runs `tests/test_all.py` and `tests/test_external.py --require-tools`.
- **External-tool cross-checks**: new `tests/test_external.py` verifies a freshly created qcow2 after formatting and writing ext4 with `qemu-img check`/`qemu-img info`, an ERoFS image created and modified by qemu-fs with `fsck.erofs`, and an ISO 9660 image created and modified by qemu-fs with `xorriso`. CI requires all three tools, so absence fails instead of skipping.
- **Project templates and docs**: added `CONTRIBUTING.md`, `SECURITY.md`, issue forms, PR template, Dependabot config, CI badge in both READMEs, and updated test/architecture documentation.

## 1.11.1

Patch release fixing all issues confirmed by an independent review of 1.11.0 (no P0 issues were found; one P1, four P2 and ten P3 items). The `v1.11.0` tag and release are unchanged.

- **P1-1 — CLI `mkfs` regains EROFS/ISO**: Python CLI `mkfs` choices, help, summary and `--block-size` help now accept `erofs`, `iso` and `iso9660` (matching `format_fs`), and the Rust CLI `--block-size` help mentions ext4/erofs (4096 only).
- **P2-1 — ISO SUSP CE parsing**: the continuation-area length is read from the correct offset (`e[20..24]`), external Rock Ridge names are no longer truncated at 179 characters, and malformed CE entries with little/big-endian mismatch, out-of-bounds extents, or an oversized length are rejected with explicit errors.
- **P2-2 — whole-image rebuild tail and capacity**: ISO and EROFS rebuilds zero-fill the unused tail up to the original device size (deleted/shrunk data no longer remains readable); ISO `mkfs` rejects images too small for the initial volume and `mkfs`/writes keep PVD `volume space size`, `blocks`, and live/reopened `info()` consistent. qcow2 backing stores received a zero-cluster fast path (`OFLAG_ZERO`) and metadata-cluster reservation at open, so tail zeroing is safe and does not trigger compressed-cluster COW corruption.
- **P2-3 — docs and docstrings**: `src/py.rs` docstrings, README/README.zh-CN and `docs/limitations*.md` now describe EROFS/ISO 9660 write capabilities accurately (including 32-bit uid/gid and mtime_nsec preservation, 4096-byte EROFS write blocks, 2048-byte ISO logical blocks, tail scrubbing, and remaining limits).
- **P2-4 — installed artifacts**: `qemu-fs` and `qemu-fs-cli` are rebuilt at 1.11.1, with matching `dist/` and `dist-cli/` wheels/sdists, `importlib.metadata` versions, `METADATA`, `RECORD`, and installed `cli.py`.
- **P3 fixes — EROFS/ISO**: EROFS `mkfs` and rewrite accept only 4096-byte blocks (others fail clearly while remaining readable); EROFS rewrite preserves uid/gid (32-bit extended-inode IDs) and mtime_nsec, setting `feature_compat` `0x2`; ISO read validates PVD logical block size (fields 128–131 LE/BE) and rejects non-2048 values; ISO `strip_version` no longer removes a legitimate trailing dot from Joliet names; Joliet truncation never splits a UTF-16 surrogate pair; ISO SL continuation entries (`flags & 0x01`) no longer contribute path text; `rename(path, path)` is a no-op for both ISO and EROFS.
- **Tests**: new `t_erofs_iso_regressions` covers all the items above (CLI and Rust-binary `mkfs erofs/iso/iso9660`, malformed CE and PVD block-size errors, non-2048 logical blocks rejected, tiny ISO `mkfs` rejection, Joliet surrogate/trailing-dot cases, SL continue flag, ISO/EROFS rename no-op, uid/gid/mtime_nsec and `feature_compat`, tail scrubbing, capacity/reopen consistency; plus existing `t_erofs_write`, `t_iso9660`, `t_qcow2_write`). `tests/fuzz_malformed.rs` gained an ISO seed, and ISO SL continuation has a Rust unit test. Full verification: `python3 tests/test_all.py` → `1603 passed, 0 failed` (5 SKIPs: `ntfs 64k (no mkntfs)` and 4 ntfs-3g tool checks); `cargo check --offline` clean; `cargo test --release --offline` → 13 unit tests, `fuzz_malformed` and doc-test all pass.

## 1.11.0

Feature release: writable EROFS and ISO 9660 support. The `v1.10.1` and earlier tags and releases are unchanged.

- **EROFS write support**: new `src/fs/erofs_write.rs` implements whole-image rebuild writes for EROFS: the full tree and file data are loaded, the operation is applied, and an uncompressed flat-plain EROFS image (4 KiB default blocks, 64-byte extended inodes) is written back in place. Supports create file (including `create_file_with`), mkdir, overwrite, remove, rename, truncate, set_meta (chmod/mtime), symlink and buffered `fs.open(path, "wb")` writes. Existing compressed/chunk EROFS layouts and xattrs are not preserved (xattrs/special inode types refuse rebuild); hard links are unsupported. `mkfs` / `format_fs` accepts `erofs`.
- **ISO 9660 read/write support**: new `src/fs/iso9660.rs` detects and parses ISO 9660 volumes from sector 16 (`CD001`): Primary Volume Descriptor, Joliet supplementary volume descriptors (UCS-2BE names), directory records with extended-attribute block skipping, Rock Ridge SUSP (`SP`/`RR`/`PX`/`NM`/`TF`/`SL`/`CE`/`ER` continuation areas) and symlinks; `info()` reports the volume label and Joliet presence. All mutations rebuild the complete image with 2048-byte sectors: PVD + Joliet SVD + terminator, little/big-endian path tables for both trees, shared file data extents, Rock Ridge records with `RRIP_1991A` `ER` and Joliet names. Supports create/mkdir/remove/rename/set_meta/symlink/truncate/streaming writes and `mkfs` / `format_fs` `iso`/`iso9660`. Multi-extent/interleaved files are rejected on read; El Torito/UDF/isohybrid metadata is not preserved by a rewrite; 4 GiB file and 255-byte directory-record limits apply.
- **Unified layer, CLIs and packaging**: `FsKind::Iso`, `StreamState::Iso`, ISO detection in `fs::detect_with`, capabilities for EROFS/ISO (xattr/link false, rest true), mkfs dispatch and CLI/Python docstrings updated. Bumped `qemu-fs` and `qemu-fs-cli` to 1.11.0 (`qemu-fs-cli` requires `qemu-fs>=1.11.0`). README/README.zh-CN, `docs/limitations*.md`, package descriptions and CLI docs updated; EROFS/ISO whole-image rebuild limits are documented.
- **Tests**: added `t_erofs_write` (mkfs, create/mkdir/write/rename/overwrite/remove/symlink/chmod/mtime/truncate/streaming with abort, reopen verification, read-only refusal) and `t_iso9660` (mkfs PVD/Joliet/terminator byte checks, full file operations, 55-file multi-sector directory, Unicode names, relative/absolute symlinks, mtime/chmod, streaming/abort, reopen, read-only refusal, pycdlib validation/read/rewrite of an external Rock Ridge + Joliet ISO, ISO formatting inside qcow2); existing EROFS capability assertion updated. Full Python suite after rebuild: `1574 passed / 0 failed` (5 SKIPs: `ntfs 64k (no mkntfs)` and 4 ntfs-3g tool checks); `cargo check --offline` warning-free. The test VM has no `mkfs.erofs`/`mkfs.iso`/`xorriso`, so EROFS is verified by Rust/Python round-trips and ISO additionally by independent `pycdlib` parsing/writing.

## 1.10.1

Usability and safety cleanup after a fresh-user UX audit of 1.10.0. Existing tags/releases are unchanged.

- **Rust CLI never silently picks a partition**: with multiple supported filesystems in a partition table, `qemu-fs` now errors and lists them (`partition 1: ext4, partition 2: ext4`), asking for `--partition N`; an explicit `--partition` is no longer re-routed to another partition when detection fails. Invalid `--partition`/`--depth` values exit with status 2.
- **`put` is unambiguous and guarded**: both CLIs document and accept `put <image> <hostfile> <image-dest>` or `put <image>:/<image-dest> <hostfile>`; the success line now says `copied host ... -> image:...`. If the destination is a relative host path that already exists (for example `./...`), the command refuses before opening the image so swapped arguments cannot overwrite a different in-image file. Python CLI also opens the host source before opening the image writable.
- **Python exception mapping and path context**: `FileNotFoundError`, `FileExistsError`, `IsADirectoryError` and `NotADirectoryError` are raised for the corresponding path failures (including host-side missing files); a non-empty directory removal maps to `OSError` (`ext4: <path>: directory not empty`); missing NTFS attributes/streams and malformed images/read-only filesystems/unsupported features remain `RuntimeError`, and invalid modes remain `ValueError`. Missing-path errors now include the full requested path and the missing component; `mkdir`/`rename`/`link` wrap parent/source/destination context. Partition/super errors no longer leak Python-only hints into CLI output.
- **Safer `flush()` and metadata types**: calling `flush()` on a streaming writer raises `NotImplementedError` with a message to use `close()`/`with` instead of silently doing nothing; `File.__repr__` shows pending/uncommitted bytes. `Entry` gains `mtime_unix`; `Entry.to_dict()` now returns integer `mode` plus `mode_str` and `mtime_unix`, matching CLI JSON fields (`entry_json` and `stat --json` include `mode_str`/`mtime_unix`; Rust CLI JSON too).
- **Directory ergonomics**: `import_tree()`/`import-tree` validate the host source before modifying the image, create missing destination directories automatically, and report source directory errors clearly; `mkdir` gains `parents=True` in Python and `-p/--parents` in both CLIs. `mkdir -p` succeeds on existing directories (leaving their mode unchanged when `--mode` is given), rejects existing files, and rejects `..` before creating any component. `import_tree(src, dest, overwrite=True/False, skip_existing=True/False)` and the CLI flags `--overwrite` (merge directories, replace files/symlinks) and `--skip-existing` (merge directories, keep existing files/symlinks) make re-importing an updated tree possible; the default still refuses any existing destination entry. Destination `base` paths are resolved through guest symlinks (with `..` rejected by the API and normalized by both CLIs) before conflict checks; preflight checks names, host readability and symlink support across the whole source tree, `--skip-existing` preserves existing directory metadata (including the destination base), and `--overwrite` reads the host symlink/source file (and preflight checks host readability, name length and symlink support) before removing an old entry, so failures during preflight or host reads do not discard existing data (write-time failures such as ENOSPC remain non-transactional). With `--overwrite`, an empty existing directory can be replaced by a host file/symlink; a non-empty directory conflict is refused with an actionable "remove its children first" message. Merging into existing directories preserves their mode (rather than applying the source directory mode) under both `--overwrite` and `--skip-existing`; adding/removing children may still update directory times as usual. The Python API raises `ValueError` for `overwrite=True, skip_existing=True`, and Rust CLI `--json` rejection lists supported commands. Rust CLI `--json probe` now emits the same JSON array as the Python CLI, and `--overwrite`/`--skip-existing` are validated at argument-parse time (exit 2).
- **CLI options and extract flags**: Python CLI accepts all global options (`--json`, `--allow-backing`, `-f/--format`, `--partition`, `--lv`, `--super-partition`, `--super-slot`) before or after the subcommand; `--json` is rejected (exit 2) by commands that do not produce JSON instead of silently printing text, and `put` normalizes `.`/`..` components in its destination path. Rust CLI `extract` now supports `--allow-symlinks`, `--allow-absolute-symlinks`, `--overwrite` and `--no-preserve` (and its documented positional form `extract <image> <host-dir>` works again; the 1.10.0 argument resolver expected an extra path and reported `extract needs a host directory`); extract conflict messages mention both the Python keyword and the CLI flag, and README examples no longer show a rootfs extraction that fails on its first symlink. `stat --no-follow` skips target xattr lookup for symlinks in both CLIs (reporting `xattr_note` in JSON instead of failing on a dangling link), and other xattr read errors are surfaced rather than reported as “filesystem has no xattrs”.
- **Backup ergonomics**: bare CLI `--backup` creates `image.bak` on the first write and keeps/reuses an existing `.bak` on later commands with a note (Python and Rust CLIs, including `mkfs`); `--backup-strict` keeps the library's refuse-if-exists behavior and implies backup mode by itself in every command, including Python `mkfs`. `qemu_fs.open(..., backup=True)` is unchanged (strict).
- **CLI feedback and xattr fixes**: empty `ls` prints `(empty)`, empty `partitions` prints `no partition table found`, empty `lvs` says no volumes; `walk` validates `--depth 1..32` (also in the Rust `FsKind::walk` API) and prints a stderr note only when a directory at the depth limit actually has entries (in JSON mode too). `walk --depth 0` and invalid values are rejected. `stat`/`xattr` on ext4/NTFS read `xattr_supported` from `fs.supports("xattr")` instead of treating any error as unsupported; ext4 xattr lookup now allows the root inode, so `stat /` on a mounted-root-style image no longer falsely says the filesystem lacks xattrs.
- **Tests/docs**: added UX regressions (`t_ux_101`) covering exception classes/messages, `ENOTEMPTY` as `OSError`, flush error, `mkdir -p`, import-tree auto-create/preflight/`overwrite`/`skip_existing`, `to_dict()`/CLI JSON schema, put swap guard and destination normalization, backup reuse/strict (including `mkfs`), `--json` rejection on write commands, global option placement, Rust CLI multi-partition error, `stat --no-follow` dangling symlinks, extract flags, empty listings, walk depth validation/notes and root xattr; updated existing error-message assertions. Full Python suite: `1522 passed / 0 failed` (5 SKIPs: `ntfs 64k (no mkntfs)` and 4 ntfs-3g tool checks); `cargo test --release --offline` passes (12 unit tests, `fuzz_malformed`, doc-test); zero compiler warnings. README/README.zh-CN and CHANGELOG updated; `qemu-fs` and `qemu-fs-cli` bumped to 1.10.1 (`qemu-fs-cli` requires `qemu-fs>=1.10.1`).

## 1.10.0

Feature release: bounded-memory streaming file writes on ext4, FAT and NTFS. The `v1.9.2` and earlier tags and releases are unchanged.

- **Python streaming write API**: `with fs.open(path, "wb") as f: f.write(chunk)` (also `"w"`; read mode is `"rb"`/`"r"` or omitted). `File.write(data)` accepts bytes-like buffers of any size, returns the byte count, tracks `tell()`/`pos`/`size`; `bytes`/`bytearray` are consumed zero-copy in internal 1 MiB slices; other bytes-like objects (e.g. `memoryview`) are sliced via Python in 1 MiB pieces so each temporary conversion is at most 1 MiB (non-sliceable objects fall back to `bytes_arg`). Peak memory is the caller's buffer plus about 1–2 MiB (the filesystem flush buffer and one temporary slice). `chunks()` on a writer raises `RuntimeError` like `read()`/`seek()`. `close()` or clean `with` exit commits; an exception inside `with`, a write error, or dropping the handle without `close()` aborts and frees newly allocated blocks, leaving the file created/truncated at open empty. `flush()` is a no-op because metadata commits on close. Legacy positional `fs.open(path, False)` still means `follow=False`; unsupported modes raise `ValueError`, and reading/writing the wrong direction raises `RuntimeError`.
- **ext4 backend**: `ExtStream` allocates and writes data blocks in contiguous runs as 1 MiB flush buffers fill, merges adjacent physical/logical runs into extents (capped at 32768 blocks per initialized extent, the ext4 `ee_len` limit, also applied to existing `write_data`/`truncate`), writes the final partial block on finish, and commits the extent tree, inode size, `i_blocks` and timestamps with existing metadata checksums (`e2fsck -fn` clean). Newly allocated extent-tree metadata blocks are tracked and rolled back on `set_extents`/inode-write failure. Opening truncates existing content as before.
- **FAT backend**: `FatStream` creates or truncates the directory entry at open, allocates and chains clusters as data arrives, pads the final cluster, and updates the directory entry with the final first cluster and size on finish (FAT12/16/32, including subdirectories and long names). Abort frees only the newly allocated chain, leaving the empty entry.
- **NTFS backend**: `NtfsStream` keeps files ≤700 bytes resident until close; larger files allocate and chain clusters in 1 MiB chunks (merging adjacent runs), write the final partial cluster on finish, replace the default `$DATA` attribute (resident or non-resident), update `$STANDARD_INFORMATION`/`$FILE_NAME` sizes/times and MFT records, and refresh hard-link directory index keys. A ≤700-byte file with extra hard links/attributes that no longer fits as a resident `$DATA` attribute falls back to non-resident at finish (matching `write_stream_data`). Alternate data streams and extended attributes (`$EA`) are preserved; overwriting clears an existing reparse point (same as `write_file`). Abort frees new clusters. Streaming writes target the default `$DATA` stream only.
- **Rust API and internal callers**: `FsKind::begin_write` returns a `WriteStream<'_>` guard with `write`, `finish` and `abort`; dropping the guard aborts and frees blocks. `import_tree_to` and `extract_with` now stream regular files in 1 MiB chunks (host read/write and image `read_range`), and `extract()` retains its preflight, O_NOFOLLOW, temp-file-and-rename overwrite and partial-file cleanup guarantees.
- **CLIs**: Python CLI `put` and Rust CLI `put` read the host file in 1 MiB chunks into the streaming writer instead of loading it whole; `--mode`/`--mtime`/xattr handling and output are unchanged. Because `put` now opens a streaming writer directly, a failed source read or full image leaves an existing destination empty; `putstream` (NTFS ADS) still uses a whole `bytes` value.
- **Tests**: new `t_stream_write` (139 checks) covers ext4/FAT32/NTFS streaming writes with varied chunk sizes, `>1 MiB` multi-flush payloads, bytearray/memoryview and large single-write inputs, overwrite/shrink, empty files, NTFS resident 0/1/700/701-byte boundaries, hard links across overwrite/shrink plus a 700-byte two-hard-link record-full nonresident fallback, abort via exception and drop, wrong-direction/mode errors (including `chunks()` on a writer), legacy positional `follow`, Python/rust CLI `put`, post-close `set_meta`, and `e2fsck -fn` cleanliness; Rust unit tests cover splitting/merging extent runs at the 32768-block `ee_len` cap. An extra ENOSPC rollback check and a 140 MiB flex_bg ext4 streamed write with `e2fsck -fn` were verified manually (ext4 filesystem clean; FAT/NTFS usable after abort). Full Python suite: `1422 passed / 0 failed` (5 SKIPs: `ntfs 64k (no mkntfs)` and 4 ntfs-3g tool checks); `cargo test --release --offline` passes (12 unit tests, `fuzz_malformed`, doc-test); zero compiler warnings. Bumped `qemu-fs` and `qemu-fs-cli` to 1.10.0 (`qemu-fs-cli` requires `qemu-fs>=1.10.0`).
- **Known limits (documented in README)**: streaming writes are not crash-consistent (closing commits metadata; a crash mid-write can leave the empty/truncated file and leaked blocks), cover default streams on ext4/FAT/NTFS only, and NTFS ADS still needs `write_stream(path, name, data)` with a full `bytes` value.

## 1.9.2

Cleanup release for 1.9.1 (the `v1.9.1` and earlier tags and releases are unchanged). Addresses the non-blocking observations from the 1.9.1 review.

- **Super replay/force rejects before copying**: `Image.filesystem(replay=True/force=True)` on a read-only raw/auto-detected super image now scans for LP metadata before `replay_on_copy`, so a huge super image is rejected immediately instead of first copying the whole file. Sparse-wrapped super images now report the same `journal replay/force is not supported on Android super logical partitions` error as raw ones (Rust CLI reopens a sparse image read-only to classify a sparse-wrapped super during `--replay-journal`/`--force`; non-super sparse images still report the read-only sparse error).
- **Slot-only error wording**: slot-scoped errors now render `Android super metadata slot 1` / `the selected metadata slot` instead of Rust debug formatting (`Some(1)` / `None`). CLI help and README/README.zh-CN describe `--super-slot N` as a metadata slot index rather than only `0/1`.
- **Python CLI `--super-slot` validation**: non-numeric, negative or greater-than-u32 values are rejected by argparse with `invalid --super-slot value ...` and exit status 2, matching the Rust CLI, instead of surfacing a PyO3 overflow error with status 1.
- **Tests**: added regressions for the unified super replay/force message on raw and sparse-wrapped super images, `replay_copy=False`, slot-only multi/no-fs messages without debug formatting, Python CLI negative/overflowing slot values, and Rust CLI sparse-super replay/force rejection. Full Python suite: `1283 passed / 0 failed` in the verification environment (5 SKIPs: `ntfs 64k (no mkntfs)` and 4 ntfs-3g checks); `cargo test --release --offline` passes (10 unit tests, `fuzz_malformed`, doc-test); zero compiler warnings. Bumped `qemu-fs` and `qemu-fs-cli` to 1.9.2 (`qemu-fs-cli` requires `qemu-fs>=1.9.2`).

## 1.9.1

Bug-fix release for 1.9.0 (the `v1.9.0` and earlier tags and releases are unchanged). Addresses the review findings in the Rust CLI, Android super/sparse handling and documentation.

- **Rust CLI global options and `--super-slot` validation (P2)**: global options (`--json`, `--allow-backing`, `--lv`, `--super-partition`, `--super-slot`, `--format`/`-f`, `--partition`) are now accepted before or after the subcommand. Invalid or missing `--super-slot` values (`abc`, `-1`, trailing flag without value) exit with status 2 and a clear error instead of silently falling back to slot 0. Added `-f` as the documented short form of `--format`.
- **Slot-only `super_slot` auto-selection (P2)**: `Image.filesystem(super_slot=N)` and the Rust CLI `--super-slot N` no longer require `super_partition`: when exactly one logical partition in that metadata slot has a supported filesystem it is selected automatically, otherwise the error lists the multiple candidates (with filesystem kinds) or the slot's partitions. The README `qfs_http.py super_sparse.img --super-slot 0` example now runs as written; `superls` still rejects `--super-partition` explicitly in both Python and Rust CLIs.
- **Android super metadata slots above 1 (P3)**: `adjust_for_slot()` now requires a 0/1 slot suffix only when a partition, group or block device actually carries `SLOT_SUFFIXED`. Slots 2..63 without suffix flags are readable, and `slot=None` skips a slot whose suffix flags are invalid and keeps scanning later slots (with backup metadata fallback).
- **Android sparse strict payload lengths (P3)**: RAW chunks require `data_len == output`, FILL and CRC32 chunks require exactly 4 payload bytes, and DONT_CARE chunks require 0 payload bytes; extra payload is rejected at open time. CRC32 checksums are still skipped by design (documented in README) to keep lazy reads.
- **Auto super path rejects replay/force (P3)**: `Image.filesystem(replay=True/force=True)` on an auto-detected raw or sparse super image now raises `journal replay/force is not supported on Android super logical partitions` (explicit `super_partition=` and both CLIs behave the same); the underlying logical partition remains read-only as before.
- **Documentation**: README/README.zh-CN now list 13 image formats (including read-only `android_sparse`), describe the sparse payload as a raw supported filesystem, MBR/GPT-partitioned filesystem or raw Android super LP metadata (no nested qcow2/etc.), and document slot-suffix, payload-length, CRC32 and replay/force semantics.
- **Tests and packaging**: added regressions for sparse extra payloads, 4-slot LP images (slot 2 readable, slot 3 selected after invalid slot 2 suffix), slot-only auto-selection and errors, auto replay/force rejection, Python/Rust CLI option placement and strict `--super-slot`, `superls` rejection, and `qfs_http.py --super-slot` serving. Full Python suite: `1275 passed / 0 failed` in the verification environment (5 SKIPs: `ntfs 64k (no mkntfs)` and 4 ntfs-3g checks); `cargo test --release --offline` passes (10 unit tests, `fuzz_malformed`, doc-test); zero compiler warnings. Bumped `qemu-fs` and `qemu-fs-cli` to 1.9.1 (`qemu-fs-cli` requires `qemu-fs>=1.9.1`).

## 1.9.0

Feature release: read Android sparse images and Android `super.img` logical partitions directly, without `simg2img` or `lpunpack`. The `v1.8.0` and earlier tags and releases are unchanged.

- **Android sparse images (read-only)**: new `android_sparse` format (`src/format/android_sparse.rs`) recognised by magic `0xED26FF3A`, supporting the 28-byte header and RAW, FILL, DONT_CARE and CRC32 chunks. Reads are lazily expanded per chunk (no whole-image allocation), handle cross-chunk ranges, FILL patterns, DONT_CARE zeroes and EOF padding, validate every chunk header/data bound and require the expanded size to equal `total_blks` exactly. `probe`/`info` report block size, total blocks and chunk counts; writable opens are rejected with a read-only error. Works with any raw payload (EROFS, ext4, FAT, a raw `super.img`, ...).
- **Android super LP metadata (read-only)**: new `src/android_super.rs` parses `super.img` geometry at 4096/8192 with backup fallback, primary/backup metadata slots (LP version 10.0–10.2, 128/256-byte headers), SHA-256 header/table checksums (self-contained implementation, no new crate), partitions, extents, groups and block devices. Applies `_a`/`_b` slot suffixes for slot 0/1, maps LINEAR and ZERO extents into a bounds-checked read-only `PartitionDevice` (`format_name = "android_super"`), and reports disabled partitions, empty partitions, non-device-0 linear references, out-of-range extents and unknown target types via `available=False` + `reason`. Rejects invalid attributes, missing block devices, extent/group index overflows and metadata regions overlapping logical partitions.
- **Python API**: `Image.super_partitions(slot=None)` returns `SuperPartition` objects with `name/group/slot/attributes/size/readonly/disabled/available/reason` and `open()` / `filesystem()` / `info()`. `Image.filesystem(..., *, super_partition=None, super_slot=None)` selects a logical partition; with no `super_partition`, `filesystem()` automatically picks the single logical partition that contains a supported filesystem and otherwise raises an error listing the candidates (`super_a: erofs, ...`). A sparse-wrapped super image works the same way. Journal replay / force / writable opens are refused inside sparse/super layers.
- **Python and Rust CLIs**: new `superls` subcommand (`--json` supported) lists logical partitions and their inner filesystem kinds; new global options `--super-partition NAME` and `--super-slot N` (accepted before or after the subcommand) apply to all commands, with conflicts against `--lv`/`--partition` reported clearly. `qemu-fs fs`-level reads (`ls`, `cat`, `stat`, `extract`, ...) work inside `system_a`/`vendor_a`/etc., and `super_sparse.img` is accepted directly.
- **`examples/qfs_http.py`**: adds `--super-partition` and `--super-slot`, serves files from the selected logical partition, and on a multi-filesystem super image prints both MBR `--partition` and super `--super-partition <name>   super:<group> <fs kind>` candidates when no selector is given.
- **Tests, fuzzing and external cross-checks**: new `tests/make_android.py` generates `android_sparse.img`, `android_sparse_crc.img`, `erofs_sparse.img`, `super.img` and `super_sparse.img`; `t_android_sparse` and `t_android_super` add 122 checks covering chunk types, malformed headers/chunks, sparse-wrapped EROFS, LP v10.0/10.1/10.2, primary/backup fallback, slot suffixes, split/zero extents, unavailable reasons, conflict errors, CLI/JSON/HTTP behaviour. Sparse fixtures were compared byte-for-byte with unpacked output from an AOSP `libsparse` `simg2img` build, and `super.img` metadata plus extracted `system_a`/`vendor_a`/`slotp_b` bytes were cross-checked against AOSP `liblp` `ReadMetadata`. `src/fuzz.rs` and `tests/fuzz_malformed.rs` now also walk Android super partitions and seed the five new fixtures. Full Python suite: `1239 passed / 0 failed` in the verification environment (6 optional 64 KiB-cluster NTFS checks skipped without `mkntfs`/`ntfsfix`); `cargo test --release --offline` passes (10 unit tests, `fuzz_malformed`, doc-test); zero compiler warnings. Bumped `qemu-fs` and `qemu-fs-cli` to 1.9.0 (`qemu-fs-cli` requires `qemu-fs>=1.9.0`).
- **Known limits (documented in README)**: Android sparse and super are read-only; sparse accepts the standard 28-byte header and skips CRC32 data after bounds validation; super supports LP version 10.0–10.2, up to 64 slots, single embedded block device (extents referring to other devices or unknown targets are listed unavailable), linear/zero extents and `_a`/`_b` suffixes; no journal replay or write support inside sparse/super images; no merged multi-partition root view in `qfs_http.py` (select one logical partition explicitly).

## 1.8.0

Feature release: complete NTFS read/write support in the unified API, driven by the Windows/ntfs-3g on-disk semantics. The `v1.7.0`, `v1.7.1` and `v1.7.2` tags and releases are unchanged.

- **NTFS write primitives**: attribute construction is now general: named `$DATA`, resident/non-resident/sparse attribute blobs (`$EA` uses this), runlist encoding with sparse `u64::MAX` runs, accurate `allocated/real/initialized/highest_vcn`, record serialization with extra attributes, kind ordering, record-full errors, update-sequence fixups for any record/cluster size, and preflight serialization so failed writes roll back cleanly. `Meta`/list/stat now expose `nlink`, `is_symlink`, `link_target` and `0o120777` mode for NTFS.
- **NTFS sparse truncate/extend**: `truncate()` (default stream) and `truncate_stream()` support resident shrink/grow, resident-to-non-resident sparse promotion, non-resident growth with sparse zero regions, shrinking runlist trimming and cluster freeing, tail-cluster zero-fill (including when a grow crosses from a partially filled old cluster), and truncation to zero. Compressed streams are refused with a hint to rewrite via `write_file`; EFS streams are refused. Writes zero slack bytes correctly across cluster boundaries.
- **NTFS hard links**: `link(src, dst)` adds a `$FILE_NAME`/directory entry and increments the MFT link count. Delete/rename/case-only rename operate per link, the shared data survives until the last link is removed, overwriting through any link updates shared data and refreshes all directory keys, and renaming two links of the same inode to each other is a POSIX no-op while same-directory case-only renames still update the stored spelling. Directories are refused.
- **NTFS symlinks / reparse points**: `symlink()`/`symlink_with()` write a resident `$REPARSE_POINT` (`IO_REPARSE_TAG_SYMLINK`, `0xA000000C`) with substitute/print UTF-16LE names and relative/absolute flags, record `FILE_ATTR_REPARSE|ARCHIVE` with an empty `$DATA`, and expose `is_symlink`/`link_target`/mode through `stat`/`ls`. Internal path resolution follows symlinks (including parent and leaf paths for truncate, set_meta, xattr, ADS and link), normalizes backslashes and leading `//??/`, handles relative and image-absolute targets, and reports dangling targets. Overwriting a symlink path with `write_file` replaces the reparse record with a plain file.
- **NTFS timestamps**: `set_meta(path, mtime=...)` and the `mtime` arguments of create/mkdir/symlink update `$STANDARD_INFORMATION` and all `$FILE_NAME` attributes, then rebuild the parent directory key and preserve directory flags. Two existing metadata offset bugs were fixed: `patch_metadata_attrs` now writes `$STANDARD_INFORMATION` attributes/times at the correct offsets and keeps the directory index-present flag, and `meta_from_record` reads File Altered Time at offset 8 instead of MFT Changed Time at offset 16.
- **NTFS alternate data streams**: `write_stream(path, stream, data)` (empty stream overwrites the default stream, following leaf symlinks), `truncate_stream(path, stream, size)` and `delete_stream(path, stream)` create/read/write/truncate/delete resident or non-resident named streams, preserve other streams/EAs/hard links, roll back new clusters on record-full failure, and refuse deleting the default stream or writing invalid stream names. Overwriting a compressed file converts it to an uncompressed stream; truncating a compressed stream is refused.
- **NTFS extended attributes**: `listxattr`/`getxattr`/`setxattr`/`removexattr` read/write `$EA_INFORMATION` plus resident or **non-resident** `$EA` (up to 64 KiB combined, per-value limit 65535, printable ASCII names up to 255 bytes, case-insensitive replacement, empty values, delete-missing errors). `store_ea_attrs` preflights the record and falls back to a non-resident `$EA` runlist when the resident value does not fit, freeing the old non-resident EA clusters on shrink/delete and rolling back new clusters on failure. Overwriting file content keeps a file's EAs and ADS.
- **Compressed / EFS behaviour**: EFS-encrypted files reject writes; NTFS write path does not synthesize LZNT1 compressed streams. Writing file content over a compressed file rewrites it as uncompressed; `truncate`/`truncate_stream` on compressed streams return an explanatory error. LZNT1 reading is unchanged.
- **Unified layer and CLI**: `FsKind` capabilities for NTFS now report `symlink/truncate/mtime/xattr/link` all `true` (chmod remains `false`); all new operations resolve NTFS symlinks in parent/leaf paths. Python CLI and Rust CLI gain `streams` (`--json`), `getstream`, `setstream` (`--hex`/`--nul`/`--backup`), `putstream`, `truncstream`, `rmstream`; format summaries state ext4/FAT/NTFS read-write and exFAT/EROFS/SquashFS/APFS read-only. Python CLI docstrings and README/README.zh-CN describe the complete NTFS write surface and its limits.
- **Tests and packaging**: existing `t_write_ntfs` and `t_ntfs_171` hard-link assertions were updated to the new writable semantics; new `t_ntfs_180` (81 checks) covers timestamps, sparse truncate/zero-fill across clusters, ADS CRUD/truncate, resident and non-resident EAs (60 KiB), hard links, symlinks through parent/leaf paths, compressed refusal/rewrite, raw `$INDEX_ROOT` ordering and directory flags, raw `$EA`/reparse/ADS MFT parsing, persistence across reopen, `ntfsfix -n`/`ntfsls`/`ntfscat`/`ntfsinfo`, and CLI stream/xattr/symlink/truncate round-trips. Full Python suite: `1128 passed / 0 failed` with `mkntfs`/`ntfsfix` available; `cargo test --release --offline` passes (8 unit tests, `fuzz_malformed`, doc-test); zero compiler warnings. Bumped `qemu-fs` and `qemu-fs-cli` to 1.8.0 (`qemu-fs-cli` requires `qemu-fs>=1.8.0`).
- **Known limits (documented in README)**: no NTFS formatting; single MFT record per file (no attribute list/extension records; record-full errors on very large attribute sets); resident reparse data only; hard links for files only; runlist deltas use `i16`; no crash-consistency/journaling; ownership/security descriptors and EFS are not written; new directories spill once into one INDX block and existing `$INDEX_ALLOCATION` directories rebuild within their allocated blocks (`directory index is full` rather than allocating more). Directory creation/rename/delete still use the volume `$UpCase` collation and `$INDEX_ROOT` block size everywhere.

## 1.7.2

Bug-fix release for 1.7.1 (the `v1.7.0` and `v1.7.1` tags and releases are unchanged). Completes the NTFS `$UpCase` collation fix for resident directories and the first INDX spill.

- **NTFS resident `$INDEX_ROOT` insertion order (P2)**: `insert_index_entry()` now places new entries using `compare_index_keys()` against the full `$FILE_NAME` key instead of decoding names with `char::from_u32` and comparing Rust `to_uppercase()` strings. Names such as `strasse` vs `straße` and non-BMP surrogate pairs follow the volume's `$UpCase` table from the very first create, so ntfs-3g/Windows binary searches find entries in newly created directories without waiting for a later rebuild. The unreachable legacy INDX fallback was updated to the same comparator as well.
- **NTFS first `$INDEX_ALLOCATION` spill order (P2)**: `create_index_allocation()` now parses and sorts its entries with the same `$UpCase` collation before writing the first INDX block, so a new directory that outgrows its resident root is correctly ordered immediately (not only after a subsequent create/rename/remove rebuild).
- **Tests and packaging**: added `t_ntfs_172` with an independent raw NTFS parser (boot sector/MFT runlist, `$UpCase` table, `$INDEX_ROOT`, `$INDEX_ALLOCATION` INDX blocks) asserting `strasse` < `straße` < `😀emoji` in a new resident directory and in a new directory at the exact first spill to INDX. Bumped `qemu-fs` and `qemu-fs-cli` to 1.7.2 (`qemu-fs-cli` depends on `qemu-fs>=1.7.2`); README/README.zh-CN updated with the verification result and the complete NTFS collation path. Python suite `1045 passed / 0 failed` in the verification environment with `mkntfs`/`ntfsfix`; `cargo test --release --offline` passes (unit tests, `fuzz_malformed`, doc-test).

## 1.7.1

Bug-fix release for 1.7.0 (the `v1.7.0` tag and release are unchanged). Fixes two data-corruption bugs and the P2 correctness issues found in review, plus 64 KiB-cluster NTFS hardening discovered while verifying them.

- **ext4 sparse truncate (P1)**: `truncate()` now keeps each logical extent start when building the new extent list and only merges runs whose logical and physical intervals are both contiguous. Shrinking a sparse file no longer shifts extents into punched holes or silently drops data; the partial last block is still zeroed on shrink and verified with `e2fsck -fn` plus byte-level assertions.
- **Path validation (P1)**: `FsKind::resolve_parent()` now verifies the resolved parent is a directory, and `.`/`..` leaf names are rejected uniformly for create/mkdir/symlink/link/rename/remove. `rename('/src.txt', '/victim.txt/child')` and the equivalent create/mkdir/symlink/link calls now return `...: not a directory` without modifying the image or panicking on short parent files; `.`/`..` names likewise fail before any write. Covered for ext4 and NTFS in `t_path_parent_validation_171`.
- **ext4 rename preflight order (P2)**: the move-directory-into-itself check now runs before destination lookup/removal, so a rejected `rename('/a', '/a/empty')` leaves `/a/empty` intact and the image clean.
- **NTFS case-only rename (P2)**: renaming `hello.txt` to `HELLO.TXT` now rewrites the directory entry and primary `$FILE_NAME` instead of returning a no-op; same-directory case-only directory renames also update the stored name.
- **NTFS `$UpCase` collation (P2)**: directory index sorting now loads the volume's `$UpCase` table and compares UTF-16 code units 1:1 (then raw code units for case-only ties), matching ntfs-3g/Windows instead of Rust `to_uppercase()`/UTF-8 ordering. `ß` no longer expands to `SS`, and non-BMP surrogate pairs are ordered correctly; `utf16_name` and name lookup now preserve surrogate pairs. Added Rust collation unit tests and an independent raw-index ordering check.
- **NTFS hard-link safety (P2)**: deleting, renaming, or overwriting a non-directory MFT record with `link_count > 1` or multiple non-DOS `$FILE_NAME` attributes is refused (`ntfs: cannot ... a hard-linked file (N links)`) so other links and shared data runs cannot be left dangling. Directories keep their NTFS link-count convention. Added `tests/images/ntfs_hardlink.img` and regression checks.
- **NTFS index block size < cluster size (P2)**: `rebuild_dir_index`, `create_index_allocation`, directory parsing and new-directory creation now use the actual `$INDEX_ROOT` index block size instead of rounding to the cluster size. INDX VCNs are counted in sectors when the block is smaller than a cluster (`vcn_size_bits = sector bits`), `$INDEX_ALLOCATION` `real_size` grows to the used blocks without exceeding allocation, and root MFT record writes keep `$MFTMirr` in sync for big-cluster volumes. Verified on a generated 64 KiB-cluster / 4 KiB-index-block volume with 40 entries, two INDX leaves, Unicode/case renames, and `ntfsfix -n` clean.
- **Tests and packaging**: added `t_ext4_sparse_truncate_171`, `t_path_parent_validation_171`, `t_ntfs_171`, and optional `t_ntfs_64k_171` (skipped without `mkntfs`); Python suite `1036 passed / 0 failed` in the verification environment with `mkntfs`/`ntfsfix` available, Rust unit tests for NTFS collation/surrogates pass. Bumped `qemu-fs` to 1.7.1 and `qemu-fs-cli` to 1.7.1 (depends on `qemu-fs>=1.7.1`); README/README.zh-CN updated with the NTFS index/hard-link boundaries.

## 1.7.0

Feature release adding SquashFS xattr parsing, read-only exFAT, LVM2 logical-volume scanning, NTFS delete/rename, and ext4 rename/chmod/truncate. The `v1.6.1` tag and release are unchanged.

- **SquashFS xattr tables**: `src/fs/squashfs.rs` now parses the inode xattr-id table, the xattr key/value table (including out-of-line value references), and exposes `listxattr`/`getxattr` for names such as `user.*`, `trusted.*` and `security.*`; `capabilities()["xattr"]` is now `true` (read-only) and `info()` reports the attribute count. Limits: 4096 attributes per inode, 16 MiB per value. Added `tests/images/sq_xattr.img` (generated by `make_squashfs_xattr()` in `tests/make_images.py` with `mksquashfs -xattrs`) and `t_squashfs_xattr`.
- **exFAT (read-only)**: new `src/fs/exfat.rs`, auto-detected as `FsKind::Exfat`. Supports boot-sector validation, FAT chains and NoFatChain contiguous streams, multi-segment UTF-16 names (`0x85`/`0xC0`/`0xC1`), upcase-table case-insensitive lookup, timestamps with UTC offsets, zero fill for `ValidDataLength < DataLength`, recursive directories and the 1 GiB `read_file()` guard. All write operations report `exfat: filesystem is read-only`; `capabilities()` is read-only and `xattr=false`. Added `tests/make_exfat.py` (drives `mkfs.exfat`, `EXFAT_TOOLS`) and `t_exfat`.
- **LVM2 logical-volume scan**: new `src/lvm.rs`, exported as `qemu_fs.lvm` and through `Image.logical_volumes()` / `Image.lvm_volumes()` / `LvmVolume` (Python) and `qemu-fs lvs` / `--lv NAME` (both CLIs). Scans raw PVs and MBR/GPT partitions (GPT `Linux LVM` GUID `e6d6d379-f507-44c2-a23c-238f2a3df928` now maps to `Linux LVM`), validates LABELONE/PV/MDA checksums and CRC, parses text metadata, chooses the highest VG `seqno`, and maps linear and single-stripe (`stripe_count=1`) segments. Thin, multi-stripe/RAID/mirror/snapshot/cache segments and missing PVs are listed with `available=False` and a `reason`. Logical volumes are read-only (`LvmVolume.open()` returns an `Image`, `LvmVolume.filesystem()` auto-detects a filesystem inside). Added pure-Python fixture generator `tests/make_lvm.py`, GPT/MBR/wrapped/raw fixtures and `t_lvm`.
- **NTFS delete and rename**: implemented `Ntfs::remove` and `Ntfs::rename` with directory index flattening/rebuilding (`$INDEX_ALLOCATION` blocks, `$INDEX_ROOT`, bitmap and separator entries), MFT record freeing, `$FILE_NAME` parent/name updates and `..` handling for directory moves. `FsKind` now dispatches remove/rename; capabilities report remove/rename true, truncate false. Rename enforces POSIX overwrite rules, rejects non-empty directory overwrite, type mismatches and moving a directory into its own subtree. Indexed-directory creation now rebuilds the index instead of inserting into an arbitrary INDX block, keeping separator key ranges consistent. `t_write_ntfs` was rewritten with 26 checks including optional `ntfsfix -n`.
- **ext4 rename/chmod/truncate**: extent-level `truncate` (frees tail blocks, merges physical runs and zeroes the partial last block; sparse growth only updates `i_size`; inline/non-extent fallback rewrites the whole file with a 64 MiB inline guard), `rename` (POSIX overwrite checks, cross-parent directory moves updating `..` and parent `nlink`, rejects moving a directory into its own subtree, degrades htree directories to linear, updates dirent checksums), `chmod`/`set_meta`, and Python `Filesystem.rename/truncate/chmod/set_meta`; `FsKind` capabilities gain `truncate` for ext4. Verified with `e2fsck -fn` and covered by `t_ext4_rename_truncate` (including `ext4_inline.img` and htree directories).
- **CLI additions**: Python `qemu-fs-cli` and Rust `qemu-fs` gained `lvs`, global/hoisted `--lv NAME` (mutually exclusive with `--partition`), `rename`, `chmod`, `truncate`, `symlink` and `readlink`; help/usage and format summaries now list exFAT and LVM2. `t_cli` and `t_cli_bin` cover the new commands and LVM paths.
- **Documentation and packaging**: README/README.zh-CN document the new formats, API rows (`LvmVolume`, `logical_volumes()`, write methods, capabilities `truncate`), CLI examples and known limitations; version bumped to 1.7.0. `qemu-fs-cli` depends on `qemu-fs>=1.7.0`. Note for Rust consumers: `UnifiedEntry` gained a `pub inode64: u64` field (introduced in the 1.6.1 line), so struct-literal construction needs to include it.

## 1.6.1

Bug-fix release for 1.6.0 (the `v1.6.0` tag is unchanged).

- **APFS volume groups / 64-bit inodes (P1)**: the volume root inode is now always 2 instead of OR-ing the `VOLGRP_SYSTEM_INO_SPACE` bit (bit 59) onto it, which made macOS 11+ system/data volume groups list empty volumes and fail every stat. Directory lookup now returns the raw 64-bit `file_id` from the directory record and never round-trips through the 32-bit `UnifiedEntry.inode` view, so inodes with bit 59 set (and low-32-bit collisions like `0x0800000000000010` vs `16`) read the right file. `UnifiedEntry` / Python `Entry` gained `inode64` (and CLI JSON `inode64`; `stat` prints the full value) while `inode` stays as the low-32-bit compatibility getter.
- **APFS name normalization**: hashed directory lookups now compare names after Unicode full case folding (on case-insensitive volumes) and canonical NFD decomposition (via `unicode-casefold` and `unicode-normalization`), so NFC queries match NFD on-disk names such as `cafe\u0301.txt` and uppercase forms. This is a documented approximation of Apple's versioned normalization tables.
- **APFS malformed-image OOM guards (P1)**: `read_file()` rejects files above 1 GiB with the same `use read_range()` error as ext4; inline decmpfs decompression is capped at 16 MiB per file/chunk; xattr data streams are capped at 64 MiB instead of allowing a 4 GiB allocation; corrupted DSTREAM/decmpfs/xattr headers now raise `RuntimeError` instead of aborting the host process (`SIGABRT`).
- **`capabilities()["xattr"]` is now `true` for APFS** (listing/getting xattrs works read-only); SquashFS keeps `false`.
- **DMG (UDIF) reader fixed for real `hdiutil` images**: `mish` header is 204 bytes (`0xcc`) with descriptors starting there; chunk kinds follow UDIF (`0x80000005` = zlib, `0x2` = ignored/zero, `0x1` = raw, `0x0` = zero, `0x7ffffffe` = comment, `0xffffffff` = terminator); descriptor sectors are relative to the mish start sector and virtual size comes from `koly.SectorCount` (chunk max as fallback). Previously the reader treated kind 2 as zlib, stopped at the real zlib kind, and reported absurd sizes. The partition parser now also recognizes a GPT header at LBA 1 when sector 0 has no 0x55AA signature (UDIF DMGs from `hdiutil` zero sector 0), so real `.dmg` → APFS works end to end. Test fixtures (`tests/make_images.py`) were regenerated with spec-conformant kinds.
- **Fuzzing/tests**: the malformed-image fuzz harness now walks directory entries two levels deep and fetches xattrs, so files inside APFS volumes/partitions are exercised; `tests/fuzz_malformed.rs` accepts `FUZZ_APFS_DIR` (APFS fixtures from `tests/make_apfs.py`) and `FUZZ_DMG` (real DMG) plus comma-separated `FUZZ_ONLY` labels. `tests/make_apfs.py` gained volume-group, 64-bit-inode, inode-collision, Unicode (NFD disk name), huge sparse DSTREAM, huge inline decmpfs and huge xattr-stream images; all valid ones (basic, sealed, multi, group, biginode, collide, unicode, huge_size) pass `apfsck` rc=0. New `t_apfs` assertions and a GPT-without-MBR test cover the fixes.

## 1.6.0

New: **read-only APFS (Apple File System) parsing**, so iOS/iPadOS/macOS disk images can be browsed with `ls`, `cat`, `stat`, `xattr`, `extract`, `qfs_http.py` and the Python API. APFS was previously listed as out of scope.

- Container detection at offset `0x20` (`NXSB`), 4 KiB–64 KiB blocks, checkpoint/volume superblocks, container object map, per-volume object map and B-trees (both fixed-KV and variable-KV, physical and virtual, single- and multi-level). Multiple volumes are presented as directories under `/`; an invalid volume name is sanitised (`/` → `_`, empty/`.`/`..` → `volume{i}`) and duplicate names get a `#k` suffix.
- Read path: directories (including case-insensitive and normalisation-insensitive hashed directory records), regular files, symlinks (relative, directory and container-absolute targets resolved against the volume root), sparse files and fragmented extents, xattrs (embedded and data-stream backed), 64-bit inode numbers, nanosecond mtimes and Unix modes.
- Sealed volumes: header-less hashed catalog B-trees with 40-byte index values (`child offset + SHA-256`), the physical file-extent tree (`fext`) and integrity metadata objects are read; the volume is reported as `sealed=yes` in `fsinfo`. Hashes are not verified.
- Transparent decmpfs decompression: zlib (inline and resource fork), plain/uncompressed (inline and absolute resource fork), LZVN and LZFSE (via `ferrosys-lzfse`), and LZBITMAP (via `zbitmap`), for both inline and resource-fork forms. Test fixtures generate zlib, plain and LZBITMAP files; LZVN/LZFSE code paths are implemented but not covered by generated fixtures (no compressor in the test environment).
- Encrypted volumes are listed but reported unavailable (`apfs: volume '...' is encrypted; encrypted APFS volumes are not supported`); no decryption is attempted. Fusion containers and snapshots are not handled. All write operations raise `apfs: filesystem is read-only`; xattr mutation is likewise rejected.
- New dependencies: `ferrosys-lzfse = "0.9"` (requires Rust 1.88, so the documented MSRV moves from 1.75 to 1.88) and `zbitmap = "0.1"`.
- New `tests/make_apfs.py`: a dependency-free Python generator that writes unsealed, sealed, multi-volume (1 GiB sparse, duplicate volume names with different normalisation modes), encrypted and plain-resource-fork APFS images; the unsealed, sealed and multi-volume images pass `apfsck` from apfsprogs. New `t_apfs` test covers the Python API, read-only rejections, compressed files, xattrs, symlinks, the CLI (`ls`/`cat`/`fsinfo`/`stat`/`xattr`/`getxattr`/`extract`) and all generated images.

## 1.5.1

Small follow-up to the 1.5.0 split; nothing changes for existing commands.

- `qemu-fs-cli` now installs **two** console scripts: `qemu-fs` and the `qemu-fs-cli` alias, so `qemu-fs-cli --version` works too. The module is still `qemu_fs_cli` — `python -m qemu-fs-cli` is not a valid module name, and `python -m qemu_fs` now says so explicitly.
- Build warnings cleaned up: `package.homepage` no longer duplicates `package.repository` (Cargo `redundant_homepage`), and an unused `bs` in `ext_write.rs` and an unused `SUMMARY` in the cargo CLI are gone. `pip install qemu-fs` on Termux no longer prints them.
- README: Termux/Android section (`pkg install rust binutils`, ~70 s source build, no prebuilt Android wheel).

## 1.5.0

Packaging change: the CLI is now its own distribution that depends on the library.

- **Breaking**: `qemu-fs` is library-only. The wheel no longer ships `qemu_fs.cli`, the `qemu-fs` console script, or `python -m qemu_fs`; running `python -m qemu_fs` now prints a one-line hint and exits non-zero.
- New package **`qemu-fs-cli`** (`pip install qemu-fs-cli`), in `cli/` of the same repository. It depends on `qemu-fs>=1.5.0` and installs the same `qemu-fs` command plus `python -m qemu_fs_cli`. Subcommands, options and output are unchanged.
- The Rust binary under `src/bin` still builds from the main crate and mirrors the same commands.
- New example `examples/qfs_http.py`: read-only HTTP file browser for a disk image (`python3 examples/qfs_http.py disk.qcow2`), like `python -m http.server` for the image's contents — directory listings, streaming downloads with `Range`, `--partition`, symlinks resolved inside the image.
- Tests: `t_cli` / `t_target_forms` invoke `python -m qemu_fs_cli`; new `t_split_packages` checks that `qemu-fs` ships no `cli` module and no console script, that `qemu-fs-cli` declares the dependency and the `qemu-fs` entry point, and that `python -m qemu_fs` points at the new package.

## 1.4.2.1

Documentation only; no code changes from 1.4.2.

- `README.md` is now English — the PyPI project page and the GitHub landing page show the English text. The Chinese original is kept as `README.zh-CN.md`; both files link to each other.
- The install example no longer references a stale `1.1.0` wheel filename (`qemu_fs-*.whl`).
- `qemu-fs --version`, `qemu_fs.version()` and `__version__` report `1.4.2.1`. The Cargo crate stays at `1.4.2` because Cargo requires three-part semver; the version string now lives in one `VERSION` constant shared by the library, Python bindings and both CLIs.

## 1.4.2

写失败的路径不再损坏镜像，cargo 版 CLI 与 wheel 版 CLI 终于一致。

- **FAT 超限写会报废整个卷**（必修）：8 MiB 的 FAT16 写 20 MiB 时，`alloc_chain` 在簇用尽后直接返回错误，已经分配的簇没有释放，全卷被标成占用；同时 `max_cluster()` 只按头部字段推算，可能给出越过卷尾的簇号，之后任何写入都报 `raw: write past end of image`，重开镜像也无济于事。现在分配失败回收已分配的链，`max_cluster()` 取头部推算与设备实际大小的较小值，`create_file` 在写数据或插入目录项失败时也回收。
- **ext4 写满后 superblock 空闲块翻倍**：`alloc_blocks` 只在全部成功后才 `sb_set_free_blocks`，失败回滚调用的 `free_blocks` 又从没扣减过的 sb 上加了一遍，于是块组描述符是 1003、superblock 是 2006。回滚路径改为只回位图与 GDT（`free_blocks_opts(blocks, false)`），清零失败也一并回滚。
- **`image:/path` 只在 `:/` 处切分**：此前按第一个冒号切，`weird:name.img`、`d:1/x.img`、`disk-2026-12-15T14:00:00.qcow2` 全被截断成打不开的路径。单字母盘符（`C:/x.img`）仍不切分。
- **cargo 版 CLI 与 wheel 版对齐**：`image path` 与 `image:/path` 两种写法都支持（此前 `ls img /etc` 实际列的是 `/`，`rm img /hello.txt` 报 `refusing to remove /`）；新增 `--version`、`--json`（`ls`/`stat`/`xattr`/`fsinfo`/`info`/`partitions`）、`--mode`（此前解析后丢弃，`mkdir` 恒为 0755）、`--no-follow`、`--xattr`、`--preserve-xattr`、`--no-xattr-note`。
- CLI 修复：`xattr` 对不存在的路径返回非零而不是“文件系统没有扩展属性”；`stat --json` 的 xattr 值可读文本就用文本、二进制才用 hex；`getxattr` 在终端补换行、管道里保持字节精确；`fsinfo --json` 的数值字段是 int 而不是 `"4096"`。
- `capabilities()`：NTFS 的 `("xattr", false)` / `("link", false)` 重复项删除，EROFS 与 SquashFS 补上这两项（此前缺失，`supports()` 与字典遍历结果不一致）。
- 新增 `Filesystem.symlink(path, target, mode=None, mtime=None)`：`capabilities()["symlink"]` 早就对 ext 报 true，但一直没有对应方法，`hasattr(fs, "symlink")` 为 False。
- 锁冲突报错不再只甩锅 QEMU：`another process holds a write lock (pid ...)`，并说明第二个 `qemu-fs` 也会占锁。
- 修复 `extract` 预检报错模板里硬编码的续行空格（`allow_symlinks=True                  as appropriate.`）。
- 测试：缺 fixture（`disk.qcow2` 等需要 `qemu-img` 生成的文件）从 Traceback 崩溃改为 `SKIP`；新增 `t_write_rollback`（FAT/ext4 超限写后的可写性与 `fsck`/`e2fsck` 干净）与 `t_target_forms`（`:/` 切分、含冒号文件名、`xattr` 缺路径非零退出）；`t_cli_bin` 直接驱动 `target/release/qemu-fs`（未编译则 SKIP），cargo 版 CLI 不再只靠 `python -m qemu_fs.cli` 的用例背书。
- 文档：README 测试数、`Entry.nlink` 的自相矛盾表述、`ext4_sparse.img` 的实际大小（4 MiB，不是 16/64 MiB）。
- 全量 **751 passed / 0 failed**（PATH 含 `fsck.fat` 时 **764/0**）。

## 1.4.1

命令行与 API 对齐：Python API 早就有的硬链接、xattr、目录树导入，CLI 现在都有对应命令。

- 新增子命令 `stat`（inode / nlink / mode / mtime / 符号链接目标 / xattr 列表）、`rm`（文件、符号链接、空目录）、`link`（硬链接）、`import-tree`（导入宿主目录树，可指定镜像内目标目录）、`xattr` / `getxattr` / `setxattr` / `rmxattr`。
- 所有带路径的命令同时接受 `image path` 与 `image:/path`（guestfish 风格）；两种写法同时给出视为歧义直接报错。Windows 盘符 `C:/x` 不会被误切。
- `put` 明确扩展属性语义：默认不复制宿主 xattr，源文件带 xattr 时在 stderr 提示；新增 `--preserve-xattr` 复制宿主属性、`--xattr NAME=VALUE` 显式设置、`--no-xattr-note` 关闭提示。
- `setxattr` 支持 `--nul`（SELinux 标签需要尾随 NUL）与 `--hex`（非 UTF-8 值）。
- `Entry` 新增 `.nlink`（硬链接数）。只有 ext 解析 `i_links_count`，FAT/NTFS/EROFS/SquashFS 返回 `None`，不猜测。
- `Filesystem.import_tree(src, dest=None)` 支持导入到镜像内已有子目录；Rust 侧新增 `FsKind::import_tree_to`，只有在导入根目录时才改写 `/` 的 mode/mtime。
- 新增 `stat` 的 JSON 输出（`--json`），含 `nlink`、`xattrs`、`xattr_supported`。
- 修正 `--help` 与包描述不一致：两处现在都写 `qcow2, raw, vmdk, vhdx` 与 `ext4/FAT/NTFS/EROFS/SquashFS`。
- 新增 `t_cli`（24 项）：两种路径写法一致性与歧义拒绝、`stat` 的 `nlink` 随 `link` 从 1 变 2 且 inode 相同、`rm` 与只读镜像拒绝、xattr 增删查与尾随 NUL、`import-tree` 到子目录并保留 0755、`put` 的 xattr 提示与 `--preserve-xattr`、`--help` 文案。
- 全量 **726 passed / 0 failed**（PATH 含 `fsck.fat` 时 **738/0**）。

## 1.4.0

新增 SquashFS 4.0 只读支持（OpenWrt / 嵌入式 rootfs 常见格式），不改动已有写入路径。

- 支持 gzip、xz、lz4、zstd 与未压缩块（`-noI -noD -noF`），块大小 4 KiB…1 MiB；basic / extended inode、fragment 表、稀疏块、符号链接、硬链接、256 字节长文件名、跨 metadata block 的大目录（实测 300 项）。
- 新增只读文件系统接口：`kind_name == "squashfs"`，`ls` / `stat` / `read_file` / `read_range` / `readlink` 可用；`writable()` 为 False，任何写入按 read-only 报错，`capabilities()` 只声明 read。
- `read_range` 只解压覆盖到的数据块；fragment 尾块按需解压后切出所需片断，不整文件进内存。
- 明确不支持：SquashFS lzma（2）与 lzo（3）压缩、xattr 表（`list_xattr` 会报 ext-only）；遇到这些镜像给出明确错误而不是错误数据。
- 新增 `tests/images/sq_{gzip,xz,lz4,zstd}.img` 与 `sq_nofrag.img` 五个 fixture（`tests/make_images.py` 在有 `mksquashfs` 时重建），新增 `t_squashfs` 覆盖四种压缩、无 fragment、稀疏块、300 项目录、长名、硬链接/符号链接与只读拒绝。
- 修复 `File.__exit__` 无条件返回 `True`：`with fs.open(...)` 内的异常被静默吞掉；现在正常退出关闭文件，异常照常向外传播（1.3.0 引入，发布阻断项）。
- 修复 `File.read()` 在 `seek()` 越过 EOF 后做无符号减法：release 靠回绕返回空，debug 构建会 panic；改为 `saturating_sub`，越界读返回空。
- 修复 ext4 稀疏文件逻辑大小被卷大小截断：`i_size` 大于卷时 `stat().size` 正确但 `read_range` 会静默短读；现在按逻辑大小返回，超出卷的块填零。`read_file()` 对超过 1 GiB 的文件明确报错并提示用 `read_range`。
- 修复 ext4 fast symlink 判定用 `< 60`：恰好 60 字节的 fast symlink 被当成慢符号链接，`readlink` 返回 60 个 NUL；改为 `<= 60`。
- SquashFS 目录 listing 上限从 1 MiB 提高到 64 MiB（6000 项、约 1.2 MiB 的 rootfs 目录可读）；lzma/lzo 在 `open()` 时直接报“不支持”，不再等到首次读 metadata。
- 新增 `ext4_sparse.img`（4 MiB 卷，`i_size=1e9`，`e2fsck` 干净，附 60 字节 fast symlink）与 `sq_bigdir.img`（6000 项目录）；新增 `t_ext4_sparse`、`t_squashfs_bigdir`，并在 `t_stream_read` 补上下文异常传播与越界 `read` 两条回归。
- 新增依赖 `xz2`（static 静态链接 liblzma）、`zstd`、`lz4_flex`。
- 定位澄清（不改包名）：PyPI Summary、`Cargo.toml` 描述、CLI `--help` 与 README 首屏统一改成“磁盘镜像文件系统工具”，明确“不是 virtiofs/9p、不是 libguestfs 绑定、不是 qemu-nbd、不是 QEMU 官方子项目”；README 补 `keywords`、`project.urls` 与一组对比表。
- 全量 **702 passed / 0 failed**，PATH 含 `fsck.fat` 时 **714/0**。

## 1.3.0

新增流式读取，读写大文件（如 3.9 GB `vmlinux`）不再需要整文件进内存。

- `Filesystem.read_range(path, offset, length, follow=True)`：只读覆盖该范围的块，越界自动截断，偏移超出 EOF 返回空。
- `Filesystem.open(path, follow=True)` 返回 `File`：`read(n)`（默认 1 MiB，内部 1 MiB 切片）、`seek(offset, whence=0/1/2)`、`tell()`、`size`、`chunks(n)`、迭代（每次 1 MiB）、`with` 上下文。
- `Filesystem.stream(path, chunk_size=1048576)` 返回按块迭代器。
- 各格式的范围读取：ext4 走 extent 树（含 legacy 间接块）按逻辑块定位，inline_data 与 fast symlink 直接切片；FAT 沿簇链跳过无关簇；NTFS 走 `$DATA` runlist（稀疏 run 填 0）；EROFS 未压缩布局用 `read_data`，压缩 inode 回退整文件解码后切片。
- 内存实测：256 MiB ext4 文件以 4 MiB 块流式求和，进程峰值 RSS 37 MB；`File.read(1 MiB)` 循环结果与 `read_file()` 一致。
- `extract()` 与 `read_file()` 行为未变，仍需整文件内存；README 已注明。
- 新增 `t_stream_read`：8 MiB ext4 文件的范围读、尾部、越界、`seek`/`chunks`/`stream` 逐字节比对，以及 1 MiB FAT32 文件的 `read_range` 与流式读。
- 新增 `qemu_fs.open_memory(bytes)`：把一段 bytes 当只读 raw 镜像打开，不探测容器格式；配合 Atheris 做进程内模糊测试，损坏输入只抛异常。
- 新增三层模糊测试：`tests/fuzz_malformed.rs`（稳定工具链、确定性变异、`catch_unwind` 断言不 panic，支持 `FUZZ_ITERS`/`FUZZ_ONLY`/`DUMP_FAIL`）、`fuzz/` cargo-fuzz 骨架、`fuzz/atheris_qemu_fs.py`；三者共用 `qemu_fs::fuzz::exercise_bytes`。
- 加固恶意/损坏镜像路径（均先复现为 panic 或 OOM，再修）：
  - dmg：空 chunk 列表时 `binary_search` 越界；chunk 起始扇区之前的读取下溢；`in_chunk` 超出解压长度越界；chunk 扇区数可伪造出 TB 级分配，现限制单块 64 MiB。
  - ext4：`s_inode_size` 为 0（或非 2 的幂/超块大小）导致空切片 panic，打开时直接拒绝。
  - qed：头部虚拟容量可推出 TB 级 L1 表，现要求 L1 表能放进镜像且 ≤ 1 GiB。
  - cloop：偏移表非单调或越界会把读取放大成 TB 级分配，打开时校验单调且不超文件。
  - zlib：统一拒绝解压目标 > 1 GiB 的请求（解压炸弹）。
- 全量 **615 passed / 0 failed**，PATH 含 `fsck.fat` 时 **627/0**。

## 1.2.0

新增 ext4 扩展属性读写与硬链接创建；1.1.1 只提交未发布，其修复一并归入本版。

- `Filesystem.listxattr(path)` / `getxattr(path, name)` / `setxattr(path, name, value)` / `removexattr(path, name)`：支持 `user.` / `trusted.` / `security.` / `system.`，值 4 字节对齐；放得下写 inode body（`128 + i_extra_isize`），放不下分配外置 xattr 块并记账 `i_blocks`，收缩回内联时释放块。`system.data` 只保留不暴露；空 body、>255 字节名、未知命名空间明确报错。
- `Filesystem.link(src, dst)`：建硬链接并递增 `i_links_count`；拒绝已存在目标、目录、缺失源。FAT 上 xattr 与 `link` 都返回 `not supported` 类错误。
- 外置 xattr 块按 e2fsprogs 规则写 `e_hash`（名字 rotate-left 5、值按 32 位小端 rotate-left 16）与块头 `magic/refcount/blocks`，`h_hash` 保持 0（不共享）；值偏移按块起始计算、内联按首条目计算，两条路径分别验证。
- 写 xattr 时补齐 superblock 的 `ext_attr`（compat `0x8`）与 `extra_isize`（ro `0x40`）：缺这两位时 e2fsprogs 会完全忽略 inode body 中的属性。`mkfs` 侧同步置位，早期镜像在首次写入时自动升级。
- 修复 ext4 inline_data 转 extent 时 xattr 未按 4 字节对齐（`e2fsck` 报 `extended attribute is corrupt (allocation collision)` 并清空 inode xattr）；inline 转换遇到外置块内还有其它属性时改为明确拒绝，不再整块释放。
- 新增用例：xattr 内联/外置块/收缩回内联、`debugfs ea_list` 与 `ea_get` 交叉核对、旧镜像特性位升级、备份 superblock 同步、外置块生命周期（覆盖写/截断/收缩/双名删一条/删最后一条的 `Blockcount` 与 `e2fsck`）、`link()` 同 inode 与三类拒绝、FAT 拒绝，全部带 `e2fsck -fn`。
- 修复：内容覆盖写/截断重算 `i_blocks` 时没算 `i_file_acl`，带外置 xattr 块的文件写一次内容就少 8 个扇区，`e2fsck` 报 `i_blocks is 8, should be 16`；改为 `recompute_i_blocks()`（数据块 + extent 索引块 + 外置块）在内容写、截断、属性存储/收缩处统一重算，`drop_inline_xattr` 释放块后也重算。
- 修复：删除带外置 xattr 块的文件时没释放该块，`e2fsck` 报 `Block bitmap differences` 并持续累积泄漏；最后一条链接消失时按 refcount 递减/释放，共享中的块仍保留。
- `ensure_xattr_features` 现在同时刷新已存在的备份 superblock（按块组起点探测同 UUID 的 `0xEF53` 副本），避免用备份 sb 恢复时看不到 `ext_attr`；备份 GDT 计数仍是格式化快照，`e2fsck -b` 报计数差属预期。
- `capabilities()` 新增 `xattr` / `link` 两项（ext4 为 True，FAT/NTFS/EROFS 为 False），`supports()` 与真实行为一致。
- 全量 **599 passed / 0 failed**，PATH 含 `fsck.fat` 时 **611/0**。

## 1.1.0

新增从零格式化 ext4 和 FAT12/16/32，不依赖 e2fsprogs/dosfstools。

- `qemu_fs.mkfs(path, fstype, size=..., label=..., force=...)`：新建 raw 或原地格式化已有 raw/qcow2；已有文件系统、分区表或非零数据必须 `force=True`。
- `Image.format_fs(...)`：对已打开的可写镜像原地格式化，返回新的 `Filesystem`。
- ext4：4 KiB 块、extent、filetype、large_file、ext_attr / extra_isize，主/备份 superblock 与 GDT、每组 bitmap/inode table；支持多块组，e2fsck 干净。刻意不创建 journal / lost+found / metadata_csum。
- FAT：标准 boot sector、双 FAT、FAT32 FSInfo/备份 boot、FAT12/16 固定根目录；自动按镜像大小选 FAT12/16/32，也可显式 `fat_bits`。
- 格式化前先清零最前面 4 KiB（只覆盖主 GPT/MBR 头，磁盘末尾的备份 GPT 不清）：跨格式重写时旧 ext4/EROFS superblock（1024）或 FAT boot（0）不再残留。此前 ext4 → FAT32 后 `detect` 仍返回 ext4，`ls` 报 `not a directory`，写入会落进旧 ext4 结构；FAT32 → ext4 则给 `fsck.fat` 留下旧 boot。
- Python CLI 与 Rust 二进制 CLI 均新增 `qemu-fs mkfs` 子命令；`--size` 支持 `K/M/G` 后缀。
- 顺带修正 FAT16/12 卷标读取偏移（boot sector 43）与 FAT16/12 serial 偏移（39），FAT32 仍为 71/67。
- 已知边界：备份 superblock/GDT 是格式化时刻的快照，写入后 `e2fsck -b` 报计数差属预期；清零只覆盖最前面 4 KiB，磁盘末尾的备份 GPT 不会被清除。
- 新增 ext4 单组/多组（1 MiB…4 GiB）、FAT12/16/32 与 2 MiB…256 MiB 自动选型、ext4↔FAT32 与 EROFS→FAT32 跨格式重写、qcow2 原地格式化、force 保护与 `backup` 触发测试；全量 **545 passed / 0 failed**，PATH 含 `fsck.fat` 时 **557/0**。

## 1.0.0

第一个正式版本。基于 0.10.6 的收口结果冻结发布：备份延迟/稀疏/权限、`extract` 全树预检与覆盖写保护、格式级 capabilities 均已落地，主路径不再有已知 P1/P2 阻塞项。

### 发布范围

- 12 种镜像格式读取；qcow2 支持压缩簇、扩展 L2、backing 链、快照元数据、簇分配/引用计数/COW 写。
- FAT/ext4/NTFS/EROFS 读取；FAT/ext4/NTFS 文件、目录、覆盖写、删除（NTFS 删除除外）；`import_tree` / `extract` 整树搬运。
- `backup=True` 首次写入才创建稀疏 `.bak`，权限不宽于源文件，`renameat2(RENAME_NOREPLACE)` 安装；`writable=True` 仍用 `flock` 与 `F_GETLK` 做并发写保护。
- `extract` 覆盖写先写同目录临时文件，成功后才替换；失败保留原目标并给出真实清理状态。空间不足在创建目标前列出需要/可用字节。
- `capabilities()` / `supports()` 区分格式能力与当前 `open_writable`；NTFS `remove` 明确不支持。
- 全量 **451 passed / 0 failed**；wheel 内置 `qemu-fs` 与 `python -m qemu_fs` 两个 CLI。

### 已知边界（正式版仍保留）

- 写入没有崩溃一致性；断电可能留下泄漏簇或半写状态，写前用 `backup=True` 或外部复制。
- `extract` 不整树回滚，失败时已完成的其他文件保留；SIGKILL 可能留下 `.qfs-tmp-*` / `.bak.tmp.*`。
- 上下文管理器未实现；`read_file()` 整文件物化；Python 异常统一 `RuntimeError`；元数据以字符串返回。
- 仅构建 `manylinux_2_34 x86_64` wheel；GPL-2.0-or-later。

## 0.10.6

只收口 0.10.5 复核的 P3 小尾巴，不扩大范围。

- `create_file` 的 `renameat` 失败路径改用 `cleanup_error`：错误包含路径、已写字节/总字节，并按 `unlinkat` 实际结果写 `partial file removed` 或 `partial file could not be removed`；不再忽略临时文件删除失败。
- `std::fs::copy` fallback 改为先以 `0600` 预创建临时文件再复制，复制期间不会出现默认 `0644` 的权限窗口；完成后仍 `set_permissions` 为源文件权限。
- 旧测试 `t_extract_replace_host_symlink` 的 `overwrite=False` 分支改为显式要求拒绝；如果未来成功而不碰目标，会失败而不是静默少一条 PASS。
- README 补充 `extract` 的 `.qfs-tmp-*` SIGKILL 硬杀残留说明，测试覆盖段落更新为 0.10.6 的 qcow2 backup、空间预检、覆盖失败和 capability 用例。
- 新增 `copy_sparse_fallback` 的 Rust 单元测试：预创建文件必须是 `0600`，复制完成后仍是源文件 `0600`；`t_extract_replace_host_symlink` 增加一条显式拒绝断言。全量 **451 passed / 0 failed**。

## 0.10.5

修复 0.10.4 复核发现的备份权限回归、覆盖写失败误删原目标，并补齐对应自动测试。

### 备份权限与安装

- `.bak.tmp` 创建时先按 `0600`，复制完成后 `fchmod` 成源文件权限；`SEEK_DATA/SEEK_HOLE` 为主路径和 `std::fs::copy` fallback 都保留权限。源镜像 `0600` 的 `.bak` 不再变成 `0644`。
- `.bak` 安装从 `rename` 改为 `renameat2(RENAME_NOREPLACE)`（同目录、原子 no-replace；内核不支持时退回 `hard_link`）；复制期间外部创建 `.bak` 不会再被覆盖，而是报 existing backup。
- 新增源 `0600` 权限、qcow2 backup、ext/EROFS capability 自动用例。

### extract 覆盖写失败

- `overwrite=True` 改为同目录临时文件写入：`fchmod/futimens/sync_all` 全部成功后才 `renameat` 覆盖目标。写失败、权限失败或 `EFBIG/ENOSPC` 时临时文件删除，原目标内容和路径保持不变；不再先 `O_TRUNC` 再 `unlink` 把旧文件删掉。
- 新建文件失败仍只删除这个新建的半截文件；错误中的清理状态按 `unlinkat` 实际返回值写 `partial file removed` 或 `partial file could not be removed`，不再固定宣称已删除。
- 新增 `overwrite=True` + `RLIMIT_FSIZE` 保留旧目标、无临时残留的用例。

### 测试

- 新增 `/dev/shm` 小空间预检用例：镜像内逻辑大文件超过可用空间时，`extract` 在创建 `dest` 前失败。
- 全量 **450 passed / 0 failed**。

## 0.10.4

修复备份、空间失败和能力查询三个“用户被悄悄误导”的问题。

### backup

- `backup=True` 不再在 `open()` 时复制镜像：打开一个 4 GiB 稀疏盘不会立刻变成 4 GiB 实盘，也不会出现九秒空白。第一次真正写入前才创建备份。
- 备份用 `SEEK_DATA/SEEK_HOLE` 保留空洞，写到唯一的 `.bak.tmp.<pid>.<stamp>`，成功后 `rename` 为 `.bak`；复制失败、Ctrl-C 或 SIGKILL 都只会留下临时文件，不会出现名字像完整备份的半截 `.bak`。`.bak` 已存在时第一次写入明确拒绝。
- `backup=True` 而未开 `writable=True` 现在直接报 `backup=True requires writable=True`，不再静默不备份。

### extract 空间与失败文件

- 预检同时按文件逻辑大小检查目的地剩余空间（`statvfs` 的 `f_bavail`）；空间不足时在写第一个字节前失败，并给出需要字节数与可用字节数。
- 单个文件写入/`flush` 失败（`ENOSPC`、`EFBIG` 等）时，删除该半截文件，错误消息给出完整路径、已写字节/总字节和“partial file removed”，不再留下大小正常、名字正常的假完整文件。
- 已完成的其他文件仍不回滚；没有 continue 或逐项失败清单，README 已写明。

### 能力查询

- 新增 `Filesystem.capabilities()` 和 `supports(op)`：逐项返回格式级的 `read/write/create/mkdir/remove/symlink/chmod/mtime/rename`，另加 `open_writable` 表示当前 Image 是否以可写方式打开。NTFS 的 `create`/`mkdir` 为 True、`remove` 为 False，`remove()` 错误直接指向 `capabilities`。
- `writable()` 文档明确为“卷可写且 create/overwrite 可用”，不再暗示所有修改都支持；CLI `fsinfo` 文本和 `--json` 都输出 capability 表。
- README 的 `mkdir("/etc")` 示例改为先 `exists` 再建；CLI `mkdir` 示例改成不存在的 `/etc/qemu-fs-demo`，并注明 `mkdir` 非幂等。

全量 **434 passed / 0 failed**；新增延迟稀疏备份、备份参数校验、extract 写失败清理、NTFS capability 用例。

## 0.10.3

文档精度小修；运行时行为不变，只新增一条策略回归测试。

- README 的写保护文案从“同进程计数放行”改为与 0.10.1 实现一致：同进程共享同一个 `flock` dup fd，最后一个可写句柄释放才解锁。
- README 的 extract 预检限制改为“最多列出 20 条冲突，超出只显示剩余数量”，并补上“预检不是原子操作，扫描后外部新建冲突仍可能中途失败”。
- README 与 CHANGELOG 明确宿主符号链接策略：`overwrite=False` 一律拒绝；`overwrite=True` 时镜像普通文件不覆盖宿主链接，镜像符号链接可以替换宿主链接本身（`unlinkat` 删除、`symlinkat` 重建，不跟随 target），目录不能被文件或链接替换。
- 新增回归测试锁定“镜像链接替换宿主链接”行为，并验证链接目标文件未被写入；全量 **416 passed / 0 failed**。

## 0.10.2

按 0.10.1 交叉复核意见做的产品层收口。

### extract 不再留半棵树

- 默认路径现在先对整棵镜像树做只读预检：检查非法条目名、镜像符号链接策略、绝对/逃逸 target，以及宿主上已存在的文件、符号链接和“目录路径被非目录占用”的冲突。
- 预检发现问题时不写任何字节，一次性列出最多 20 条冲突（超出显示剩余数量），再失败；不再在写了几十个文件后碰到 `small.txt` 才中止。
- `overwrite=True` 只放行“覆盖普通文件 / 用链接替换普通文件 / 用镜像链接替换宿主链接本身”；镜像中的普通文件不会覆盖宿主符号链接，目录不能被文件或链接替换。预检后若发生磁盘 I/O/权限错误，仍可能留下部分目录树；回滚/continue/逐项失败清单未实现，README 已写明。
- `import_tree` / `extract` 的返回值统一写明为“文件 + 符号链接数，目录创建但不计数”。

### 文本与参数

- `read_text(encoding=...)` 现在接受任意 Python 编解码器（实测 `gbk` 读回中文），解码严格；非法字节抛 `UnicodeDecodeError`，不再静默替换。
- `create(path, "text")` / `write_file(path, "text")` 不再落成 PyO3 的 `Can't extract 'str' to 'Vec'`，改为 `data must be bytes, not str; encode it first...`；`write_text()` 仍直接收 `str`。

### 文档与 CLI

- README 的 API 表、已知限制补齐：extract 预检边界、`read_text` 编码、无上下文管理器、`create(str)`、NTFS capability、异常/字符串元数据/重复命名、wheel 与 sdist 范围。
- CLI `extract --help` 的 `--allow-absolute-symlinks` 注明必须同时传 `--allow-symlinks`。
- 全量 **411 passed / 0 failed**；新增 extract 预检不落盘、GBK 严格解码、`create/write_file(str)` 报错用例。

## 0.10.1

修复 0.10.0 交叉复核指出的 rootfs 与写保护边界。

### rootfs 导入

- `import_tree` 现在保留符号链接：短目标（<60 字节）按 ext4 fast symlink 写入 `i_block`，长目标走普通数据块与 extent；FAT/NTFS 没有链接支持，会明确报错而不是静默跳过。
- 目录先写子树、再 `set_meta` 恢复源目录 mode/mtime；导入结束后对镜像根目录 `/` 应用源根目录的 mode/mtime。此前空目录测试通过、但带子项的目录会被子项创建时间覆盖。
- `import_tree` 返回值改为条目数（文件 + 符号链接）；`create` / `mkdir` / `write_file` 增加可选 `mtime` 参数，`import_tree` 内部使用同一路径。
- `extract` 继续支持符号链接（`allow_symlinks=True`，仅相对且不逃逸的 target）；新增 `allow_absolute_symlinks=True` 保留绝对 target，供 chroot 式 rootfs 使用（在宿主上会指向 `dest` 之外，默认仍拒绝）。文件、目录和根目录的 mode/mtime 照常还原。

### 写保护

- 同进程多个可写句柄现在共享同一个 flock 文件描述：第一个 `Image` 释放后，锁由剩余句柄的 `dup` fd 持有；最后一个句柄释放时才解除。此前只做计数，第一个句柄一关锁就丢了。
- QEMU 互斥仍是“打开时检测已有 `F_GETLK` 写锁”，不承诺阻止 QEMU 在之后启动；README 已改成“打开时检测，不能与 QEMU 同时写，请先关闭 QEMU”。
- `read_sector` 不再内部传 `allow_past_eof=True`，越界扇区同样报错。

### CLI 与文档

- README 的 `qemu-fs info --allow-backing overlay.qcow2` 改为 `qemu-fs --allow-backing info overlay.qcow2`；`--backup` 的一次性语义写明。
- `qemu-fs put` 增加 `--mode` / `--mtime`；`qemu-fs ls` 的人读输出只显示权限位（`644` 而不是 `100644`），JSON 仍保留完整 `Entry.mode`。
- 测试新增嵌套目录/长短期符号链接/根目录元数据、`read_sector` 越界、同进程锁生命周期；全量 **403 passed / 0 failed**。

## 0.10.0

面向“普通用户验收”的产品层修复。核心写路径不变，但默认行为有破坏性调整，升级前请读“迁移”一节。

### 权限与时间

- `Filesystem.create(path, data=None, mode=None)`、`mkdir(path, mode=None)`、`write_file(path, data, mode=None)` 接受 POSIX 权限位；ext4 写入新 inode 的 `S_IFREG|mode` / `S_IFDIR|mode`，覆盖写也会同步 mode。FAT 与 NTFS 没有 POSIX mode，忽略该参数。
- `import_tree(src)` 读取宿主每个文件的 `st_mode & 0o7777` 与 `st_mtime`，目录与文件都透传；`extract(dest, preserve=True)` 默认用 `fchmod` / `futimens` 还原文件和目录的权限与时间，目录在子树写完后再次 `apply_meta`，避免被子项创建覆盖 mtime。`preserve=False` 退回 0755/0644 与当前时间。
- 修复新 inode 的 mtime 被 `write_data()` 无条件改成当前时间的问题：创建/导入传入的时间在数据写完后重新落盘。
- 非 Unix 宿主上 `extract` 的元数据恢复为空实现。

### 写保护

- `open(path, writable=True)` 对镜像文件加 `flock(LOCK_EX|LOCK_NB)` 阻止另一个 qemu-fs 进程，并用 `fcntl(F_GETLK)` 查询 QEMU / qemu-img 持有的 `WRITE` 锁；任一冲突都直接报错并提示关闭占用者或改用副本。同一进程内重复打开同一镜像通过进程内计数放行，不会自己锁死自己。`F_GETLK` 只查询不取锁，避免在 overlayfs 等锁实现特殊的文件系统上泄漏锁。
- `open(path, writable=True, backup=True)` 在写入前复制 `path.bak`；`.bak` 已存在时拒绝覆盖。备份是整文件复制，大镜像需要预留空间。
- 只读镜像上 `filesystem(replay=True)` 不再报“先 writable 打开”，而是自动复制到系统临时目录、在副本上回放，打开后立即 unlink 副本；原镜像字节不变。`replay_copy=False` 保留旧的显式拒绝行为。
- 回放副本不复制 backing 链：带外部 backing 的 qcow2 在副本上可能因找不到 backing 而失败，错误会说明原因；这类镜像仍需先手动准备完整副本或以 `writable=True` 打开。

### 不再静默

- `Image.read(offset, size)` 越界默认报错，并给出结束偏移与镜像大小；确实要补零时显式传 `allow_past_eof=True`。`read_sector` 保持补零语义，`read_all` 走严格读。
- `Image.filesystem()` 自动探测到多个分区都有文件系统时（例如 FAT32 + ext4 双分区盘）报错并列出每个分区的类型，要求 `partition=N`；不再静默取第一个而忽略其余。显式分区号不存在时报“从 1 开始编号”。
- `walk(max_depth=0)` 与 `max_depth>32` 直接报错，不再夹到 1/32。
- 文件系统探测失败时保留首个探针的真实错误，并在最终错误里列出实际支持的 `FAT12/16/32, ext2/3/4, NTFS, EROFS`，不再用漏掉 NTFS/EROFS 的旧文案。

### CLI 与打包

- wheel 现在包含 Python CLI 包 `qemu_fs.cli` 与 `qemu-fs` 入口点；`pip install` 后 `qemu-fs` 与 `python -m qemu_fs` 都可用，不再需要 `cargo build`。支持 `--version`、全局 `--json`、`--format`，命令包括 `probe / info / partitions / ls / cat / walk / fsinfo / extract / put / mkdir`；`put` / `mkdir` 写镜像，`extract` 读镜像并默认还原 mode/mtime。
- 安装后包布局改为 `qemu_fs/__init__.py` + `qemu_fs/qemu_fs.abi3.so` + `qemu_fs/cli.py`，`import qemu_fs` 的公开 API 不变。

### 测试与卫生

- 新增 `t_api_contract`：import/extract 的 mode/mtime、create/mkdir/write_file 的 mode、严格越界读与 `allow_past_eof`、walk 深度报错、双分区显式选择、跨进程 flock、只读 replay 副本不改原盘、`replay_copy=False` 拒绝、`backup=True` 的 `.bak` 内容。
- 测试临时目录从 `tests/images/` 移到系统临时目录，清掉历史 `qfs_*` 残留；删除未被跟踪的 `_dbg_csum.img`，`demo.py` 不再把它当样例。
- 全量 **387 passed / 0 failed**。

### 迁移（破坏性变更）

- `img.read(offset, size)` 越界从补零改为报错：旧代码若依赖补零，传 `allow_past_eof=True`。
- `img.filesystem()` 在多分区盘上从“取第一个”改为报错：传 `partition=N`。
- `fs.walk(max_depth=0)` 与 `>32` 从夹取改为报错：传 1..32。
- `fs.extract(dest)` 默认开始还原 mode/mtime；要旧行为传 `preserve=False`。
- 只读镜像 `filesystem(replay=True)` 默认改为在临时副本上回放，原盘不再被修改。

### 0.9.3

- 新增 `qcow2_multi_l1.img`：1 GiB 虚拟盘、`l1_size=2`，两个 L1 项分别挂不同的 L2 表，低地址簇为 `A`、512 MiB 处簇为 `B`；带一个 `extra=8` 的快照，两个 L1 项都被快照共享，L2/数据簇 refcount=2。测试向第二个 L1 区域写 64 KiB：断言只有 `L1[1]` COW 到新 L2、`L1[0]` 保持旧表，低地址仍读 `A`、高地址读 `C`、快照低读 `A` 高读 `B`，旧/新 L2 计数均为 1，引用平衡。
- 补 `make_qcow2_variants.py` 的 docstring 和结尾输出：之前只列三个 fixture，实际还写 `qcow2_ext4_snap_multi.img` 与 `qcow2_multi_l1.img`；README 0.9.2 段补记 `Image.write`。
- 全量 362 passed / 0 failed。

### 0.9.2

- 快照 extra 阈值对齐 QEMU：`extra_data_size >= 8` 就开始采用 `VMStateSizeLarge`（此前写成 >= 24，`extra_data_size=8/16` 的合法旧快照会误读 header 里的 32 位值）；README 同步更正。
- 新增 `qcow2_ext4_snap_multi.img`：同一镜像里三个快照连续存放（extra=24、16、8），共享同一个 L2 表，L2/数据簇 refcount=4；测试逐个按快照 L1 重建虚拟盘并与原始 ext4 逐字节比较，同时核对元数据、COW 后的新旧 L2 与引用平衡。
- `Image.write(offset, data)` 暴露原始写入，稀疏 L1 与跨 refcount 块用例直接用它在镜像层验证。
- `_qcow2_refcheck()` 改为对 refcount 与引用计数的键取并集，补上“有引用但 refcount 为 0”的盲区；稀疏 L1 与跨 refcount 块用例也加入引用平衡断言，跨块用例改为连续写 10 个簇。
- sdist 纳入 `tests/images/ext4_inline.img`：新快照用例和 `make_qcow2_variants.py` 都依赖这份 raw 镜像，此前解包 sdist 无法复现快照 fixture。
- 全量 349 passed / 0 failed。

### 0.9.1

- 修复带快照镜像的写入：L1 表项没有 `OFLAG_COPIED` 时说明 L2 表与快照共享，`ensure_l2()` 现在复制一份私有 L2 表、把 L1 指过去并释放旧表的引用（等价于 QEMU `get_cluster_table()` 的 `l2_allocate()`），不再原地改写快照正在使用的 L2。共享数据簇仍按引用计数 COW。
- 修复合法稀疏 L1：L1 表项为 0 时按未分配处理（读零或 backing），不再报 `qcow2: L1 entry unallocated`；这样空 qcow2 或大 `l1_size` 镜像里的 4 KiB partial 写入也能先读旧内容再分配。
- 修复跨 refcount block 的分配递归：分配器先记下“已选中、refcount 尚未写入”的簇（reserved 列表），refcount 块自身需要分配时不会再次选到同一个簇；块覆盖自身时直接在块内写入自己的计数，否则递归登记。
- 修复 snapshot header 解析：按 `QCowSnapshotHeader` 的真实布局读取（`l1_table_offset`@0、`vm_state_size`@32、`extra_data_size`@36，数据顺序为 extra → id → name），`extra_data_size >= 8` 时采用 `vm_state_size_large`（QEMU 的 `endof(..., vm_state_size_large)` 语义）；快照表本身按 QEMU 的内联布局遍历，不再当成指针数组。
- 新增 fixture：`qcow2_ext4_snap.img`（QEMU 布局快照，当前 L1 与快照 L1 共享同一 L2，L2/数据簇 refcount=2）、`qcow2_sparse_l1.img`（1 GiB 虚拟盘、第二个 L1 项为 0）、`qcow2_full_512.img`（512 B 簇、256 个 host 簇全分配，写 guest 簇 256 触发第二个 refcount 块）；生成脚本 `tests/make_qcow2_variants.py`。
- 测试覆盖：快照写入后按快照 L1 重建的虚拟镜像与原始 ext4 逐字节一致、L2 已复制且新旧 L2 refcount 均为 1、独立引用计数核对 0 处不平衡；稀疏 L1 零读/partial 写/重开；跨 refcount 块写入、重开与引用平衡。全量 341 passed / 0 failed。
- 已知限制：refcount 表本身不扩展（`refcount_table_clusters` 在创建时固定，host 簇超出覆盖范围会明确报 `refcount table is too small`），只有 refcount 块按需分配；写入仍无崩溃一致性保证。

### 0.9.0

- qcow2 支持原地写入，`qemu_fs.open(path, writable=True)` 现在返回真正可写的盘：未分配簇按需分配（必要时扩展镜像文件），L2 表缺失时分配并回写 L1，引用计数块按需分配并维护（表容量在创建时固定）；`refcount == 1` 的簇直接原地写，`refcount > 1`（快照或 backing 共享的簇）先复制到新簇再修改，旧簇计数减一，保证共享者看到的内容不变。
- 为此新增 `BlockDevice::ensure_len()`（默认报错，`FileDevice` 与 `CachedDevice` 实现），并给 `FileDevice` 的尺寸加了原子更新，分配新簇时可以安全地增长镜像文件；`qcow2` 的 `read_at`/`write_at` 共用同一套 L1/L2 缓存，写入后同步失效。
- 明确拒绝：压缩簇上写入、extended L2、外部 data file、加密镜像；有 backing 文件但没以 `allow_backing=True` 加载时，可写打开直接报错，避免把 backing 内容当成零覆盖。
- 新增 `tests/images/qcow2_ext4.img`（`tests/make_qcow2.py` 生成：64 KiB 簇、完整引用计数表/块、只有 3 个非零数据簇但仍可分配），覆盖写文件、建目录、覆盖已有文件、跨簇大文件、重新只读打开校验，以及“共享簇 refcount=2 时 COW”用例（断言旧簇字节不变、旧簇计数回到 1、新簇计数为 1）。全量 327 passed / 0 failed。
- 已知限制：写入不提供崩溃一致性（没有 dirty bit、写顺序屏障和 journal），断电可能留下泄漏簇或半写状态；qemu-img check 未做交叉验证（环境无 qemu-img）；快照存在时可写，但当时只更新当前 L1（共享 L2 的 COW 缺失，已在 0.9.1 修复）。

### 0.8.4

- 修 `qemu_fs.open(path, writable=True)` 在非 raw 镜像上静默降级：qcow2/vmdk/vdi 等格式层只实现读路径，返回的设备 `writable()` 恒为 false，于是 `filesystem()` 拿到一个只读盘，写操作报 `ext: image is read-only`，与文档“写打开失败会直接报错”的约定相反。现在 `open_ext_opts()` 在格式化之后检查 `writable && !dev.writable()`，直接报 `qcow2: writable open is not supported; only raw images can be written in place`；镜像仍可只读打开。
- 新增 `tests/images/qcow2_ext4.img`（`tests/make_qcow2.py` 生成的最小 QCOW2 v2：64 KiB 簇、只落 3 个非零数据簇、refcount 表留空），覆盖“qcow2 里套 ext4”的只读读取与写打开拒绝；raw 镜像的 `writable=True` 仍然返回可写盘。
- 写支持范围不变：只有 raw 镜像能原地写，qcow2/vmdk/vdi 等格式没有簇分配与 L2/refcount 更新路径，本版不实现。

### 0.8.3

- 只加测试与 fixture，不改解码逻辑：新增 `erofs_lz4_0pad_over.img`（0padding 超级块、同一个解出 8192 字节的零流和 200 个 literal），断言严格分支对超界 match 返回 `match exceeds output`、对超界 literal 返回 `literals out of bounds`。此前 0.8.2 的 0padding fixture 都是精确流，把 `strict_end` 误置为 `false` 也不会失败，这条缺口由本用例补上。
- 无运行时变化；`erofs_lz4_no0pad_over.img` 继续覆盖宽松分支的截断行为。

### 0.8.2

- 无 `LZ4_0PADDING` 的镜像现在完整按内核 `LZ4_decompress_safe_partial()` 语义解码：legacy 生产者会把整个输入块压进一个 pcluster，压缩流可能解出比请求 extent 更多的字节。literal 或 match 越过 extent 尾部时不再报 `literals out of bounds` / `match exceeds output`，而是写到 extent 填满就停止；带 0padding 的镜像仍保持严格，超界继续报错。
- 新增 `erofs_lz4_no0pad_over.img`：4 KiB 文件背后是解出 8192 字节的零流（match 超界），100 字节文件背后是 200 个 literal（literal 超界），两者都按 safe-partial 截断返回，与 liblz4 对照一致。
- 已记录但本版不处理的边界：`PLAIN`（`SHIFTED` / `INTERLACED`）变换仍按 4 KiB 页语义处理，13/14-bit cluster 下 `clusterofs >= 4096` 的 plain extent 没有 fixture 也未验证；压缩目录、`COMPACTED_2B` 的多 HEAD / 尾部 4B 区同样缺真实镜像；`strict_end` 只看超级块 flag，将来做范围读取时需按请求携带 `partial_decoding`。

### 0.8.1

- 修 LZ4 解码在无 `LZ4_0PADDING` 镜像上的误判：这类镜像的压缩流左对齐、块尾留零，合法流若以 literal 结尾，尾部零会被当成下一个 token 并报 `invalid lz4 match offset`。现在解码器在输出 extent 填满时立即结束（对应内核的 `LZ4_decompress_safe_partial()`）；带 0padding 的镜像仍按 `LZ4_decompress_safe()` 处理，输出已满但流仍在继续时报错。
- compact 索引的 2B 拆分改用 `erofs_iblks()`（按块计数，与内核 `compacted_load_cluster_from_disk()` 一致），逻辑簇计数只用于 lcn 范围检查；`COMPACTED_2B` 与 `z_clusterbits != 12` 的组合在 `read_inode()` 直接拒绝，因为内核 `unpack_compacted_index()` 只接受 4 KiB 簇，之前这类镜像会被当成尾部 4B 区解析并报无关的覆盖错误。
- 压缩 inode 的 extent 列表不再按 `i_size` 预留全量容量（上限 4096 项，其余按已校验的 pcluster 增长），畸形超大 `i_size` 不会先触发一次大分配。
- 新增 fixture：`erofs_lz4_no0pad.img`（`feature_incompat=0`，压缩流左移、尾部补零，fsck 提取结果与 `erofs_lz4.img` 逐字节一致）与 `erofs_compact_14bit.img`（2B 索引 + 16 KiB 簇）。全量测试 302 passed / 0 failed，vivo `product.img` 175 个文件仍与 `fsck.erofs` 一致。
- 已知限制不变：压缩文件的 `read(offset, len)` 仍会解出整个文件，`read_file()` 没有 `max_read_size` 上限；overcommit 下 `try_reserve` 可能成功，内存压力留到真正触碰页面时才暴露。

### 0.8.0

- EROFS 开始支持 LZ4 压缩文件与目录：`COMPRESSED_FULL`（layout 1）与 `COMPRESSED_COMPACT`（layout 3），compact 索引覆盖首 4 字节区、`COMPACTED_2B` 的 16 项位打包与尾部 4 字节项；full 布局按每 lcluster 8 字节索引读取。
- LZ4 块解码器在 crate 内实现（不引新依赖），只解请求的 extent，能跳过 `LZ4_0PADDING` 的前导零填充，尾部残余字节不会被误当成下一个 token；`SHIFTED` / `INTERLACED` 的 plain 尾 pcluster 也已处理。
- 压缩 pcluster 在分配输出缓冲前先校验索引类型、cluster 范围、块地址与镜像边界，畸形 inode 报格式错误而不是先按 `i_size` 物化。
- 用真实 vivo OTA 验证：`odm.img` 11 个文件、`product.img` 175 个文件（397 MB）与 `fsck.erofs` 逐字节一致；fixture 覆盖 compact 与 legacy-full，包括 9,000 字节压缩文件最后一个 PLAIN 项正好落在 EOF。
- 明确拒绝：LZMA/其他算法、大 pcluster（`COMPR_CFGS`）、tail-packing（`INLINE_PCLUSTER`）、fragments/dedupe 与多设备镜像。`read_file()` 仍物化整文件，没有可配置大小上限。

### 0.7.3

- The chunk branch now validates every needed chunk index entry (including `device_id`, block address and data range) before allocating the output buffer; a malformed 128 MiB chunk image under a 96 MiB `RLIMIT_AS` reports `multi-device erofs is not supported` instead of the allocation error.
- More checked arithmetic: `disk_bytes`, `inline_off`, chunk spans and the chunk-table alignment; `table_off + unit * chunk` is checked explicitly.
- `read_file()` still materializes the whole file and has no configurable size cap; memory exhaustion is reported as `erofs: cannot allocate N bytes for nid X` via `try_reserve_exact`, but overcommit may still OOM later. The chunk pre-scan avoids allocating before table validation, not a full read-size limit.
- `Entry.inode` now carries a Python-visible docstring noting the 32-bit view can collide for nids above 2^32.

### 0.7.2

- Chunk-based files are allowed to be larger than the image: `i_size` is a logical length and `EROFS_NULL_ADDR` chunks read as zeroes, so `list` / `stat` / `read_file` now work on sparse files whose logical size exceeds the device size. Flat layouts keep the strict `size <= device size` bound.
- Null and inline-tail validation now happens before the output buffer is allocated; all large allocations use `try_reserve_exact` and return `erofs: cannot allocate N bytes for nid X` instead of aborting the process on OOM. A 128 MiB `i_size` at the device-size boundary now reports `inline data cross block boundary` (or the allocation error for flat files) under a 96 MiB address-space limit.
- Checked arithmetic for `meta_blkaddr * block + nid * 32`, the chunk index table length, and chunk data offsets; 8-byte chunk indexes with a non-zero `device_id` are refused instead of silently reading the primary device.
- `fmt_ts()` computes days/seconds from the full `u64`, so mtimes above `i64::MAX` no longer wrap into negative years.

### 0.7.1

- EROFS hardening against malformed images: the inline tail is rejected unless it stays inside the metadata block (`inline data cross block boundary @ nid`, matching `erofs_map_blocks_flatmode()`), and `i_size` above the device size is refused before any allocation instead of aborting the process with a giant `vec![0; size]`.
- Flat data blocks, the chunk index table and every chunk address are bounds-checked against the image size; unknown `feature_incompat` bits are refused (`known mask 0x3f`) instead of being silently accepted.
- Compact inodes now inherit `build_time` / `build_time_nsec` from the superblock, and extended-inode `i_mtime` is kept as 64-bit end to end instead of being truncated to 32 bits.
- Directory entries keep the full 64-bit nid for lookup; the public `inode` field remains the 32-bit view, so sparse EROFS images with nids above 2^32 resolve correctly.
- New fixtures/tests: a 4 KiB-chunk image with a 40000-byte file crossing many chunk boundaries, a hand-built 8-byte chunk-index image with a NULL (hole) chunk, and a sparse 64-bit-nid image.

### 0.7.0

- 新增只读 EROFS 支持（`src/fs/erofs.rs`）：按 Linux 6.1 `fs/erofs/erofs_fs.h` 的磁盘格式实现，不是移植内核代码。支持 32 字节 compact / 64 字节 extended inode、flat plain / flat inline（尾块内联）/ chunk-based（chunk 索引或 4 字节块映射、空洞补零）数据布局、多块目录、符号链接、`feature_compat` 的超级块校验和（crc32c 覆盖块内 1024 字节之后的部分）。
- 压缩（LZ4/LZMA、tail-packing、fragments/dedupe）与多设备镜像在打开或读取 inode 时明确报 `compressed erofs is not supported`，不会把压缩数据当文件内容返回；写操作报 `filesystem is read-only`。
- 测试用真实 `mkfs.erofs 1.5` 生成的镜像（默认布局、`--chunksize=4096`、`-zlz4hc`、`--preserve-mtime` 扩展 inode），覆盖目录遍历、跨块文件、内联文件、符号链接、400 项多块目录、extract 与只读拒绝。



### 0.6.1

- 修 panic：`s_maxlen` 来自日志超级块、块数来自 `i_size`，两者不一致时 `jb(blk)` 会切片越界。现在读完 jsb 校验 `i_size` 是块大小整数倍、`s_maxlen <= 块数`、`s_first` 在范围内、`s_start`（非 0 时）在范围内；所有日志块读取改走 `jb_at()`，越界返回 `journal block N outside journal inode` 错误。`replay=True` 与 `force=True` 都走同一套检查，不再 panic。
- `csum_v2` 的用例改成双 tag（14 字节步长：12 字节 tag + 2 字节增量），确认第二个 tag 从 +14 开始，而不是被单 tag fixture 掩盖步长错误。
- 测试辅助函数按日志 inode 的块表写块，不再假设日志区物理连续。

### 0.6.0

- 日志校验补到 tag 级：按 `jbd2_block_tag_csum_verify()` 复算 `crc32c(seed, seq)` 再叠整个数据块，`csum_v3` 比较 32 位、`csum_v2` 只比较低 16 位。数据块被改但 descriptor 块尾 csum 仍然正确时，现在会报 `journal data block N checksum mismatch in transaction S`，`force=True` 仍可覆盖。
- 测试：fixture 的 tag csum 改为内核公式（原来是对 tag 字节算的，只够骗过自己的校验器）；新增“只翻数据块一个字节、descriptor 不动 → 拒绝且镜像 sha256 不变”；新增 `csum_v2`（12 字节 tag、低 16 位）回放用例。
- `_csum_journal_image()` 的临时文件改用 `tempfile.TemporaryDirectory()`，写临时文件失败也不会漏目录。

### 0.5.4

- 打包卫生：`_csum_journal_image()` 的临时输入改到系统临时目录并在写盘后删除，不再落进 `tests/images/`；已从 Git 索引移除 `tests/images/_jc_hello.txt`、`_jc_world.txt`，`.gitignore` 加 `/tests/images/_jc_*.txt`。单跑 `t_ext4_journal_valid_csum` 不会再把工作区弄脏，sdist 不再包含这两个文件。无运行时变化。

### 0.5.3

- 新增 `journal_csum_mode()`：`s_checksum_type` 与 `feature_incompat` 的 csum_v2/csum_v3 位必须一致，否则拒绝——`type 0` 但 feature 带 csum（原来会直接 `return Ok()` 跳过全部块级校验）、`type 1` 但两个 feature 位都没置、v2 与 v3 同时置位，三种组合都报错。`verify_journal_checksums()` 与 `replay_journal()`（含 `start == 0` 早返回与 `force=True` 路径）共用这套判定。
- `t_ext4_journal_csum_gate` 补两条：`type 0 + csum_v3 + 坏 descriptor csum` 默认拒绝且镜像 sha256 不变；`type 1 + feature 清空` 同样拒绝。

### 0.5.2

- `replay_journal()` 的 `csum_type` 检查移到 `start == 0` 早返回之前：`force=True` 遇到未知类型（如 3）时直接报错，不再进 `finish_recovery()` 改镜像。
- 重写 `t_ext4_journal_valid_csum` 的 fixture：单个 tag 指向 `/world.txt`、`flags = SAME_UUID|LAST_TAG`，数据在块 2、commit 在块 3；`/world.txt` 初始为 15 个 `X`，回放后必须是 `VALID-CSUM-REPL`（0.5.1 的用例没设 LAST_TAG，回放块数为 0，断言的是文件初始值，属假阳性）。校验和类型门禁补 `force=True` + `start=0` 断言：必须报 unsupported，且镜像 sha256 不变。

### 0.5.1

- 修 `verify_journal_checksums()` 里 jbd2 超级块校验和清零位置：`s_checksum` 在 `0xFC..0x100`，之前误清零 1020..1024，导致合法 `csum_v3` 日志被全部判死（只能 `force` 回放）。
- 日志校验和类型只接受 0（无）与 1（crc32c）；其他类型在 `replay_journal()` 写盘前直接拒绝，不再被当作 crc32c 静默接受；`finish_recovery()` 也只对类型 1 重写校验和。
- 新增 `t_ext4_journal_valid_csum`：用真实 `csum_v3` 日志（超级块/descriptor/commit 校验和齐全）验证 `replay=True` 成功且数据落地；篡改 descriptor 一个字节后默认拒绝、`force=True` 可通过。
