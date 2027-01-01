# qemu-fs

[![PyPI](https://img.shields.io/pypi/v/qemu-fs)](https://pypi.org/project/qemu-fs/)
[![GitHub release](https://img.shields.io/github/v/release/sneak256/qemu-fs-rs)](https://github.com/sneak256/qemu-fs-rs/releases)
[![CI](https://github.com/sneak256/qemu-fs-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/sneak256/qemu-fs-rs/actions/workflows/ci.yml)
[![Python](https://img.shields.io/pypi/pyversions/qemu-fs)](https://pypi.org/project/qemu-fs/)
[![License: GPL-2.0-or-later](https://img.shields.io/badge/license-GPL--2.0--or--later-blue)](LICENSE)

[English](README.md) | 简体中文

**磁盘镜像文件系统工具**：读取 raw、qcow2、vmdk、vhdx、Android sparse 等 13 种镜像格式；在 raw/qcow2 镜像中读写 ext4、FAT、NTFS、EROFS、ISO 9660，并可从零格式化 ext4/FAT/EROFS/ISO 9660；只读 exFAT、SquashFS、APFS；同时支持 MBR/GPT 分区、LVM2 逻辑卷扫描和 Android `super.img` 逻辑分区。提供 Python API 与命令行工具——不需要 root、mount、FUSE，也不需要 qemu-img。写入与格式化仅支持 raw/qcow2，其他容器格式只读。

![qemu-fs 演示](docs/demo.gif)

```python
>>> from qemu_fs import open as qopen
>>> fs = qopen("sdcard.img").filesystem()
>>> fs.read_file("/build.prop")[:40]
b'ro.product.model=Pixel'
```

名字里的 `qemu-` 指的是**能解析 QEMU 生态的镜像格式**，不是 QEMU 的虚拟文件系统。容易混淆的几个东西我都不是：

| 可能会被当成 | 实际是 |
|---|---|
| virtiofs / 9p 共享目录 | 不挂载、不走内核，纯用户态解析镜像字节 |
| libguestfs 的绑定 | 不启动 appliance VM，不依赖 libguestfs |
| qemu-nbd + mount | 不建 NBD 设备、不 echo 到 /dev |
| QEMU 官方子项目 | 第三方 Rust + PyO3 实现（仓库 `sneak256/qemu-fs-rs`），与 QEMU 项目无隶属关系 |

把 QEMU 磁盘镜像（block 层）的格式解析实现为 **Rust 库**，并提供 **Python 扩展**（PyO3）和命令行工具。不依赖 QEMU 或 qemu-img，可以直接在 Python 里打开 qcow2 / vmdk / vdi / vpc / vhdx 等镜像，浏览分区和文件系统，并在 raw / qcow2 上原地写入、从零格式化。xz/lzma 与 zstd 解码使用静态链接的 C 编解码库（`lzma-sys`、`zstd-sys`），wheel 不需要额外安装系统库。

参考实现为 `qemu-src/`（`git clone --depth 1` 的 QEMU master），逐格式对照 `block/*.c` 移植，见 [docs/qemu-mapping.md](docs/qemu-mapping.md)。版本历史见 [CHANGELOG.md](CHANGELOG.md)。

## 目录

- [特性](#特性) · [安装](#安装) · [Termux / Android](#termux--android) · [快速开始](#快速开始) · [写入](#写入) · [格式化](#格式化) · [API](#api) · [命令行](#命令行) · [格式支持矩阵](#格式支持矩阵) · [测试](#测试) · [已知限制](#已知限制) · [许可](#许可)

## 特性

- **13 种镜像格式**：raw、qcow2(v2/v3，压缩簇、扩展 L2、backing 链、快照元数据、簇分配 + 引用计数 + COW 写)、qcow(v1)、vmdk(monolithicSparse / streamOptimized / flat)、vdi、vpc(VHD fixed/dynamic)、qed、bochs、cloop、dmg(UDIF)、parallels、vhdx、android_sparse（只读）
- **分区表**：MBR（含扩展分区链）、GPT（类型名、分区名、GUID）
- **文件系统读**：FAT12/16/32、exFAT（多段 UTF-16 文件名、upcase 表、FAT 链与 NoFatChain、ValidDataLength，只读）、ext2/3/4（extent 树 + 三级间接块 + inline_data）、NTFS（MFT + runlist + 目录 B+ 树 + LZNT1 + ADS + reparse point）、SquashFS 4.0（gzip/xz/lz4/zstd、fragment、稀疏块、符号链接、`user./trusted./security.` xattr 表，只读）、EROFS（flat/inline/chunk、compact/extended inode、LZ4 full/compact 索引、符号链接）、ISO 9660（Rock Ridge 名称/权限/时间戳/符号链接与 Joliet Unicode 名称）、APFS（未加密卷：目录、符号链接、xattr、稀疏/多段 extent、多卷容器、带 64 位系统卷 inode 的卷组、sealed 卷、decmpfs 透明压缩；只读）
- **文件系统写**：FAT、ext4、NTFS、EROFS、ISO 9660 支持建文件、建目录、覆盖写、删除、重命名、截断、chmod/set_meta 与符号链接（按矩阵标注）；ext4 另支持稀疏截断/扩容、目录跨父级重命名并更新 `..` 与父目录链接数；NTFS 另支持稀疏截断/扩容、硬链接、Windows 符号链接 reparse point、`$STANDARD_INFORMATION`/`$FILE_NAME` mtime 更新、备用数据流（ADS 读写/截断/删除）与扩展属性（`$EA_INFORMATION`/`$EA`，驻留或非驻留）；EROFS 与 ISO 9660 使用整镜像重建写入器：把整棵树读入内存、应用修改后写出全新的未压缩镜像（EROFS 用 64 字节 extended inode；ISO 9660 写 Rock Ridge + Joliet 描述符）——EROFS 的压缩/chunk 布局与 ISO 的启动/UDF 元数据在重写后不会保留；`fs.open(path, "wb")` 支持分块流式写大文件；`import_tree` / `extract` 与两套 CLI 均按 1 MiB 分块搬运普通文件，ext4、EROFS、ISO 9660 透传权限、mtime 与符号链接，NTFS 透传 mtime 与符号链接，不需要 root、不需要 FUSE
- **Android sparse 与 super**：可读 Android sparse 镜像（RAW/FILL/DONT_CARE/CRC32 chunk，按需虚拟展开，不整盘分配内存）及其 raw 内容；解析 Android `super.img` 的 LP 元数据（v10.0–10.2、主/备份 geometry 与 metadata slot、`_a`/`_b` 槽位后缀、linear/zero extent、group 与 block device），每个逻辑分区都以只读 `BlockDevice` 暴露，并自动探测其中的文件系统——无需先跑 `simg2img` / `lpunpack`（`Image.super_partitions()` / `SuperPartition`）
- **LVM2 逻辑卷**：从裸 PV 及 MBR/GPT 分区扫描 LVM2 label/MDA 元数据（含环绕 metadata），按 PV UUID 跨盘解析 VG，读取 linear 与单条带（`stripe_count=1`）segment；thin、多条带/RAID 与缺失 PV 会列出但标记 `available=False` 并说明原因。逻辑卷只读（`Image.logical_volumes()` / `LvmVolume`）
- **写保护**：可写打开用 `flock` 阻止并发 qemu-fs 进程，并用 `fcntl(F_GETLK)` 检测 QEMU / qemu-img 的写锁；`backup=True` 在首次写入时生成稀疏、原子的 `.bak`；只读镜像回放日志自动在临时副本上做
- **Python 原生 API**；**可从零格式化 ext4 / FAT12 / FAT16 / FAT32 / EROFS / ISO 9660**。命令行工具是独立分发包 [`qemu-fs-cli`](https://pypi.org/project/qemu-fs-cli/)
- **Rust 核心，无额外运行时依赖**：Rust + PyO3 绑定；xz/lzma 与 zstd 使用静态链接的 C 编解码库（`lzma-sys`、`zstd-sys`）

## 安装

```bash
pip install qemu-fs            # 只装库
pip install qemu-fs-cli        # 可选：qemu-fs 命令（依赖 qemu-fs）

# 从源码构建 wheel（需要 Rust 1.88+）
git clone https://github.com/sneak256/qemu-fs-rs.git && cd qemu-fs-rs
python3 -m pip install maturin
python3 -m maturin build --release -o dist
python3 -m pip install dist/qemu_fs-*.whl

# 开发模式（先建 venv，maturin develop 需要虚拟环境）
python3 -m venv .venv && . .venv/bin/activate
python3 -m pip install maturin
python3 -m maturin develop --release
```

wheel 目前只构建 `manylinux_2_34 x86_64`；Debian 11 / RHEL 8、macOS、Windows、arm64 需要自行从源码构建。`pip install qemu-fs` 只装 Python 库，不带命令行脚本；命令行工具在独立分发包 `qemu-fs-cli` 里（`pip install qemu-fs-cli`，依赖 `qemu-fs`），提供 `qemu-fs` 命令与 `python3 -m qemu_fs_cli`。`src/bin` 下的 Rust 二进制提供同一套命令。

## Termux / Android

没有预编译的 Android wheel，`pip install qemu-fs` 会在手机上从源码编译，现代手机大约 70 秒：

```bash
pkg install rust binutils
pip install qemu-fs-cli      # 会拉取 qemu-fs 并编译
qemu-fs --help
```

命令行模块名是 `qemu_fs_cli`（下划线），`python -m qemu-fs-cli` 不是合法的模块名。

## 快速开始

```python
import qemu_fs

img = qemu_fs.open("disk.qcow2")
print(img.format, img.size)          # qcow2 42949672960
print(img.info()["details"])         # cluster_size / backing_file / snapshots ...

mbr = img.read(0, 512)               # 第一个扇区；越界默认报错

for p in img.partitions():
    print(p.index, p.kind, p.start, p.length, p.label)

fs = img.filesystem()                # 单文件系统，或唯一一个带文件系统的分区
print(fs.kind_name)                  # ext4 / fat32 / ntfs ...
for e in fs.ls("/etc"):
    print(e.name, e.size, e.is_dir)

print(fs.read_text("/etc/hostname"))
data = fs.read_file("/boot/vmlinuz")
tree = fs.walk("/", max_depth=2)

print(qemu_fs.probe("unknown.img"))  # [{'format': 'qcow2', 'confidence': 100}]
```

双分区盘必须显式指定分区：

```python
img = qemu_fs.open("dual.img")
img.filesystem()                     # RuntimeError: multiple filesystems found (partition 1: fat32, partition 2: ext4)
fs = img.filesystem(partition=2)     # 显式选择，分区号从 1 开始
```

`vmdk` 的分区/文件系统用法相同，每个镜像对象都实现同一套 `BlockDevice` 接口：

```python
img = qemu_fs.open("vm.vmdk")
fs = img.filesystem(1)
print(fs.stat("/var/log/syslog").mtime)
```

Android `super.img`（raw 或外层带 Android sparse 封装）可以直接打开：

```python
img = qemu_fs.open("super.img")
print([(p.name, p.group, p.size, p.readonly, p.available) for p in img.super_partitions()])
fs = img.filesystem(super_partition="system_a")
print(fs.kind_name, fs.read_file("/hello.txt"))
```

当恰好只有一个逻辑分区含受支持的文件系统时，`filesystem()` 会自动选中它；有多个候选时会报错并列出它们，提示用 `super_partition="NAME"`。传 `super_slot=N` 会把搜索限制在该 metadata 槽位内并自动选中其中唯一的文件系统（该槽位没有或多个文件系统时会报错）。

## 写入

写入必须显式 `writable=True`；默认只读。建议先 `backup=True`，再改镜像。

```python
import qemu_fs

img = qemu_fs.open("disk.qcow2", writable=True, backup=True)  # 首次写入时生成 disk.qcow2.bak
fs = img.filesystem()
print(fs.writable())                  # True

if not fs.exists("/etc"):
    fs.mkdir("/etc", mode=0o755)
fs.write_text("/etc/hostname", "box\n")
fs.create("/boot.sh", b"#!/bin/sh\nexec /sbin/init\n", mode=0o755)
fs.write_file("/boot.sh", b"#!/bin/sh\nexec /bin/sh\n", mode=0o700)
fs.remove("/boot.sh")

fs.import_tree("./rootfs")            # 宿主 → 镜像，保留 mode/mtime 与符号链接，返回条目数
fs.extract("./out")                   # 镜像 → 宿主，默认不覆盖、不跟随 symlink、还原 mode/mtime
fs.extract("./out", overwrite=True, allow_symlinks=True, preserve=False)
```

不需要 root，也不需要 `/dev/fuse`：写入直接改块设备上的元数据（FAT 表与目录项、ext4 位图/extent/校验和、NTFS 的 MFT 记录与 `$Bitmap`），写完可直接用 `fsck.fat` / `e2fsck` / `ntfsfix` 校验。

写保护行为：

- `writable=True` 会对镜像文件加 `flock(LOCK_EX|LOCK_NB)`，阻止另一个 qemu-fs 进程并发写。
- 同时用 `fcntl(F_GETLK)` 在打开时查询 QEMU / qemu-img 已有的 `WRITE` 锁；检测到就直接报错。这只是打开时检测，不阻止 QEMU 在之后启动，不支持与 QEMU 同时写，请先关闭 QEMU。
- 同一进程内重复打开同一镜像会共享同一个 `flock` 文件描述（dup fd），不会自己锁死自己；第一个句柄释放后锁仍由剩余句柄持有，最后一个可写句柄释放时才解锁。
- `backup=True` 必须同时 `writable=True`，否则直接报错；不会在 `open` 时复制任何东西。第一次写入前用 `SEEK_DATA/SEEK_HOLE` 复制到唯一的临时文件，临时文件先按 `0600` 创建、复制完成后 `fchmod` 成源文件权限；`std::fs::copy` fallback 也先预创建 `0600` 临时文件，复制期间不会短暂变成默认 `0644`。成功后用 `renameat2(RENAME_NOREPLACE)` 原子安装为 `path.bak`（内核不支持时退回 `hard_link`），不会覆盖并发出现的 `.bak`，失败或中断不会留下可被误认成完整备份的 `.bak`（可能留下 `.bak.tmp.*`，需要手动清理）。`.bak` 已存在时，第一次写入会拒绝并提示先移走。
- 只读镜像上 `filesystem(replay=True)` 会在系统临时目录复制一份、在副本上回放日志，打开后立即删除副本，原镜像不变；`replay_copy=False` 要求原镜像以可写方式打开。

## 格式化

从零创建文件系统，不依赖 `mke2fs` / `mkfs.fat` / `mkisofs`，直接写镜像块。新文件只支持 raw；已有 raw/qcow2 也可以原地格式化。

```python
import qemu_fs

# 新建 64 MiB raw 并格式化；size 只在新建时使用
img = qemu_fs.mkfs("disk.raw", "ext4", size=64 << 20, label="ROOT")
fs = img.filesystem()

# 已有镜像原地格式化；已有文件系统/分区表/非零数据必须显式 force
img = qemu_fs.open("disk.qcow2", writable=True, backup=True)
fs = img.format_fs("fat32", label="DATA", force=True)
```

`ext4` 使用 4096 字节块、extent、filetype、large_file、ext_attr / extra_isize（256 字节 inode、`i_extra_isize=32`，用于承载 xattr），不创建 journal / lost+found / metadata_csum；因此写路径不需要 journal 回放，现有 `ext4` 写入器可以直接维护它。`erofs` 创建 4 KiB 块、未压缩 flat-plain 的 EROFS 卷，只允许修改 4096 字节块的 EROFS 镜像（其它块大小仍可读，但写入会明确报错）；`iso` / `iso9660` 创建 2048 字节扇区、带 Rock Ridge 与 Joliet 描述符的 ISO 9660 卷（读取时拒绝其它逻辑块大小）。格式化会先清零镜像最前面 4 KiB，对 EROFS/ISO 还会把剩余镜像尾部清零（ext4/EROFS 在 1024，FAT/NTFS/MBR 在 0），避免旧 ext4/EROFS 签名残留。`fat` 默认按镜像大小选择 FAT12/16/32，也可以显式传 `fat_bits=12/16/32`。格式化是破坏性操作：已有文件系统、分区表、或 raw 开头有非零数据时，不传 `force=True` 会拒绝。

```bash
qemu-fs mkfs disk.raw ext4 --size 64M --label ROOT
qemu-fs mkfs disk.raw fat32 --size 64M --label DATA
qemu-fs mkfs disk.img ext4 --force --label NEW
qemu-fs mkfs rootfs.erofs erofs --size 64M --label ROOT
qemu-fs mkfs install.iso iso --size 64M --label INSTALL
```

## API

| 对象 | 成员 | 说明 |
|---|---|---|
| 模块 | `open(path, format=None, *, writable=False, allow_backing=False, backup=False)` | 返回 `Image`；`format="auto"` 自动探测；qcow2 backing 需 `allow_backing=True`；`backup=True` 要求 `writable=True`，首次写入时生成稀疏、原子的 `.bak` |
| | `probe(path)` / `supported_formats()` / `version()` | 探测、格式列表、版本 |
| | `open_memory(bytes)` | 把一段 bytes 当作只读 raw 镜像打开（不探测容器格式）；供 Atheris 等进程内模糊测试使用，损坏输入只抛异常 |
| | `mkfs(path, fstype="ext4", *, size=None, label=None, block_size=None, fat_bits=None, force=False, backup=False)` | 新建或原地格式化 raw/qcow2；`size` 仅新建 raw 时使用；已有文件系统/分区表/非零数据需 `force=True` |
| `Image` | `.format` `.size` `.path` `.info()` | 基本信息与格式元数据 |
| | `.read(offset, size, *, allow_past_eof=False)` | 读虚拟磁盘字节；越界默认报错，`allow_past_eof=True` 补零 |
| | `.read_sector(n, count=1)` `.read_all()` | 按 512 字节扇区 / 整体读取（≤1 GiB）；`read_sector` 同样严格越界 |
| | `.write(offset, data)` | 镜像层原始写（qcow2 会做簇分配与 COW） |
| | `.partitions()` `.slice(offset, length)` | 分区表 / 子视图 |
| | `.logical_volumes()` `.lvm_volumes()` | 扫描 LVM2 PV 元数据并返回只读 `LvmVolume` 列表；不支持的 segment 会标记 `available=False` 并附 `reason` |
| | `.super_partitions(slot=None)` | 扫描 Android super LP 元数据并返回 `SuperPartition` 列表；不指定 `slot` 时使用第一个可读槽位 |
| | `.filesystem(partition=None, replay=False, force=False, replay_copy=True, *, super_partition=None, super_slot=None)` | 打开文件系统；多候选时报错，需显式 `partition=N` 或 `super_partition="NAME"`；只读镜像回放自动用临时副本（Android sparse/super 只读，不支持回放） |
| | `.format_fs(fstype="ext4", *, label=None, block_size=None, fat_bits=None, force=False)` | 在整个镜像上原地格式化，返回新的 `Filesystem`；必须可写，已有内容需 `force=True` |
| `Partition` | `.index` `.scheme` `.kind` `.label` `.start` `.length` `.bootable` `.uuid` | |
| | `.open()` / `.filesystem()` | 作为独立设备打开 |
| `LvmVolume` | `.vg` `.name` `.uuid` `.size` `.status` `.available` `.reason` | 从 LVM2 元数据扫描到的逻辑卷，只读 |
| | `.open()` / `.filesystem()` / `.info()` | 作为原始 `Image` 打开、自动探测其中的文件系统，或返回元数据 |
| `SuperPartition` | `.name` `.group` `.slot` `.attributes` `.size` `.readonly` `.disabled` `.available` `.reason` | 从 Android super 元数据解析出的逻辑分区（已应用 `_a`/`_b` 后缀），只读；不可用项给出原因 |
| | `.open()` / `.filesystem()` / `.info()` | 作为只读 `android_super` `Image` 打开、探测其中的文件系统，或返回元数据 |
| `Filesystem` | `.kind_name` `.info()` `.ls(path)` `.list()` `.stat()` `.exists()` `.read_file()` `.read_range(path, offset, length)` `.open(path, mode="rb")` `.stream(path, chunk_size)` `.read_text()` `.walk(path, max_depth=2)` | 读取与流式访问；`read_range`/`open`/`stream` 只取需要的块，大文件不再整读；`open(path, "wb")` 返回流式写句柄（见 `File`）；`open(path, False)` 仍保持旧语义 `follow=False`；`walk` 深度只接受 1..32 |
| | `.streams()` `.read_stream()` `.write_stream(path, name, data)` `.truncate_stream(path, name, size)` `.delete_stream(path, name)` `.read_link()` | NTFS 备用数据流（读/写/截断/删除；空名表示默认流）/ 符号链接目标 |
| | `.writable()` `.capabilities()` `.supports(op)` | `writable()` 表示当前打开方式可写；`capabilities()` 是格式级逐项支持（`read/write/create/mkdir/remove/symlink/chmod/mtime/rename/truncate/xattr/link`；只读打开时这些仍表示格式能力）外加表示当前句柄的 `open_writable`，`supports(op)` 返回单项布尔值 |
| | `.create(path, data=None, mode=None, mtime=None)` `.mkdir(path, mode=None, mtime=None, parents=False)` `.write_file(path, data, mode=None, mtime=None)` `.write_text(path, str)` | 创建/覆盖；mode 在 ext4、EROFS、ISO 9660 持久化，mtime 在 ext4、NTFS、EROFS、ISO 9660 持久化；FAT 两者都忽略且 NTFS 没有 POSIX 权限位；覆盖 NTFS 文件时保留其 ADS、硬链接与 EA，并清除 reparse 点 |
| | `.remove(path)` / `.unlink(path)` | 删除（FAT/ext4/NTFS/EROFS/ISO 9660；NTFS 会重建目录索引） |
| | `.rename(src, dst)` `.truncate(path, size)` `.chmod(path, mode)` `.set_meta(path, mode=None, mtime=None)` | 重命名/移动（ext4 带 POSIX 覆盖与子树检查；NTFS 支持文件与目录，含仅大小写与硬链接文件名；EROFS 与 ISO 9660）、稀疏截断/扩容（ext4 与 NTFS；EROFS/ISO 9660 为密实扩展）、权限/mtime 修改（mode 在 ext4、EROFS、ISO 9660；mtime 在 ext4、NTFS、EROFS、ISO 9660）；NTFS 的 chmod 是空操作，FAT 拒绝 rename/truncate |
| | `.symlink(path, target, mode=None, mtime=None)` `.link(src, dst)` `.listxattr(path)` `.getxattr(path, name)` `.setxattr(path, name, value)` `.removexattr(path, name)` `.import_tree(src_dir, dest=None, overwrite=False, skip_existing=False)` `.extract(dest, *, overwrite=False, allow_symlinks=False, allow_absolute_symlinks=False, preserve=True)` | 符号链接（ext4、EROFS、ISO 9660；NTFS 写 Windows 符号链接 reparse point）、硬链接（ext4/NTFS；NTFS 仅文件）、扩展属性（ext4/NTFS 读写；SquashFS/APFS 只读）与目录树 ↔ 镜像。ext4、EROFS、ISO 9660 透传/还原文件、目录、根目录的 mode/mtime 并保留符号链接；NTFS 保留 mtime 与符号链接。返回值是文件与符号链接数，目录会创建但不计数 |
| `File` | `.read(n)` `.write(data)` `.tell()` `.size` `.pos` `.seek(offset, whence=0)` `.chunks(chunk_size)` `.flush()` `.close()` | `fs.open()` 返回的类文件句柄。读模式支持 `read(n)`（默认 1 MiB）、`chunks`、迭代与 `seek`；写模式（`"w"`/`"wb"`）接受任意大小的 bytes-like 缓冲区（内部按 1 MiB 切片消费并返回写入字节数），除调用方缓冲区外保留 1 MiB 刷新缓冲并最多再占 1 MiB 切片临时内存，在 `close()` 或正常离开 `with` 时提交；异常或未关闭即丢弃会中止写入并释放新分配的块（打开时已创建/截断的文件保持为空）。读句柄写、写句柄读（含对写句柄调用 `chunks()`）抛 `RuntimeError`；写句柄调用 `flush()` 会抛 `NotImplementedError`，元数据只在 `close()`/离开上下文时提交（读句柄仍为空操作） |
| `Entry` | `.name` `.path` `.is_dir` `.is_symlink` `.size` `.mode` `.inode` `.inode64` `.nlink` `.mtime` `.mtime_unix` `.link_target` `.to_dict()` | `mode` 是含类型位的整数；`mtime` 是 UTC 字符串，`mtime_unix` 是原始 Unix 秒；`inode` 是低 32 位兼容视图，`inode64` 是完整 64 位 inode 号；`nlink` 是硬链接数，ext、NTFS 与 APFS 提供，FAT/EROFS/SquashFS 返回 `None`；`to_dict()` 与 `ls --json` 条目字段一致，`mode` 为整数并附 `mode_str`（如 `"0644"`）与 `mtime_unix`；`stat --json` 还会附来自文件系统的 `xattrs`、`xattr_supported` 与 `xattr_note` |

## 命令行

由独立包 `qemu-fs-cli` 提供（`pip install qemu-fs-cli`）。

```bash
qemu-fs --version
qemu-fs probe disk.qcow2
qemu-fs info disk.qcow2
qemu-fs --allow-backing info overlay.qcow2
qemu-fs partitions disk.img
qemu-fs lvs vg.img                    # 列出 LVM2 逻辑卷
qemu-fs lvs vg.img --json
qemu-fs --lv root ls vg.img /          # 在 LVM2 逻辑卷内操作
qemu-fs superls super.img              # 列出 Android super 逻辑分区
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
qemu-fs extract disk.img ./data             # 默认安全策略：拒绝镜像内符号链接
qemu-fs extract disk.img ./rootfs-chroot --allow-symlinks --allow-absolute-symlinks
qemu-fs put disk.img ./host.conf /etc/host.conf --mode 600 --backup
qemu-fs put disk.img:/etc/host.conf ./host.conf   # 同上的无歧义写法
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
qemu-fs import-tree disk.img ./system /system   # /system 不存在会自动创建
qemu-fs mkfs disk.raw ext4 --size 64M --label ROOT
qemu-fs --json ls disk.img /
```

每个带路径的命令都接受两种写法：`image path` 与 `image:/path`，两种同时给会直接报错。`stat`/`xattr`/`getxattr`/`readlink`/`lvs` 只读；`put`/`import-tree`/`mkdir`/`rm`/`link`/`rename`/`chmod`/`truncate`/`symlink`/`setxattr`/`rmxattr`/`setstream`/`putstream`/`truncstream`/`rmstream` 以可写方式打开镜像（LVM2 逻辑卷内的文件系统仍只读）。`lvs` 列出 LVM2 逻辑卷；`--lv NAME`（也可写在子命令之后）按 name 或 `vg/name` 选择逻辑卷，不能与 `--partition` 同时使用。`superls` 列出 Android super 逻辑分区及其内部文件系统（支持 `--json`）；`--super-partition NAME` 选择逻辑分区，`--super-slot N` 选择 metadata 槽位。所有全局选项（`--json`、`--allow-backing`、`-f/--format`、`--partition`、`--lv`、`--super-partition`、`--super-slot`）放在子命令前后均可；`--super-partition`/`--super-slot` 不能与 `--lv` 或 `--partition` 同时使用。`--json` 仅适用于读取/查看命令（`info`、`partitions`、`lvs`、`superls`、`probe`、`ls`、`walk`、`fsinfo`、`stat`、`xattr`、`streams`）；写命令会明确拒绝，而不是静默输出文本。

`put` 以 1 MiB 分块流式写入目标；位置参数顺序固定为“宿主文件，然后镜像内目标”（`put <image> <hostfile> <dest>` 或 `put <image>:/<dest> <hostfile>`），若目标是不以 `/` 开头且已存在的宿主相对路径（如 `./...`）会在打开镜像前直接报错，避免把两个参数写反。由于打开流式写会立即创建/截断目标，源文件读取失败或镜像写满时，已存在的目标会保持为空而不是保留旧内容（需要保底请用 `--backup`）。`put` **默认不复制宿主文件的扩展属性**：源文件带 xattr 时会在 stderr 提示 `not copied`，需要保留（例如 `security.selinux`）就加 `--preserve-xattr`，或用 `--xattr NAME=VALUE` 显式指定。镜像侧的 xattr 由 ext2/3/4 与 NTFS（读写；NTFS 用 `$EA_INFORMATION`/`$EA`，支持驻留与非驻留 `$EA`）以及 APFS/SquashFS（只读）支持，其他格式会报错。NTFS 备用数据流可通过 `streams`、`getstream`、`setstream`、`putstream`、`truncstream`、`rmstream` 操作（`streams` 支持 `--json`）。

`mkdir` 支持 `-p`/`--parents` 自动创建缺失的父目录；不加时目标已存在会报 `already exists`。`import-tree` 会自动创建不存在的目标目录；默认在写入前预检并拒绝任何已存在的目标项，`--overwrite` 合并已有目录并替换已有文件/符号链接，`--skip-existing` 合并目录但保留已有文件/符号链接（所有冲突都会在首次写入前检查）。`put` 会归一化目标路径中的 `.`/`..` 组件。`put` / `mkdir` 会以可写方式打开镜像，`extract` 只读。不带参数的 `--backup` 首次写入时生成 `image.bak`，之后再次执行会复用已有 `.bak` 并在 stderr 提示；需要沿用严格拒绝语义时加 `--backup-strict`。`put` 支持 `--mode`（如 `755`）与 `--mtime`（Unix 秒）。

## 通过 HTTP 浏览镜像

`examples/qfs_http.py` 把镜像里的文件通过 HTTP 提供出来，相当于 `python -m http.server` 的镜像版：

```bash
python3 examples/qfs_http.py disk.qcow2                 # http://<本机>:8000/
python3 examples/qfs_http.py disk.qcow2 -b 0.0.0.0 -p 8000
python3 examples/qfs_http.py dual.img --partition 2
python3 examples/qfs_http.py super.img --super-partition system_a
python3 examples/qfs_http.py super_sparse.img --super-slot 0
```

多文件系统的 `super.img` 不指定 `--super-partition` 时，程序会打印形如 `--super-partition <name>   super:<group> <fs kind>` 的候选列表，而不是自行猜测。

把打印出的地址给局域网里其他机器打开即可。支持目录列表、带 `Range` 的文件下载，符号链接在镜像内部解析；只支持 GET/HEAD，不写入。没有鉴权——能连上端口的人都能读镜像里的文件。

## 格式支持矩阵

| 格式 | 探测 | 元数据 | 读数据 | 压缩/特殊 | 说明 |
|---|---|---|---|---|---|
| raw | ✅ | — | ✅ | — | 直接映射，支持原地写 |
| qcow2 | ✅ | ✅ 版本/簇/特性/快照 | ✅ | zlib 压缩簇、扩展 L2、backing 链 | 外部 data-file、zstd、加密不支持 |
| qcow (v1) | ✅ | ✅ | ✅ | zlib 压缩簇 | |
| vmdk | ✅ | ✅ 描述符/flags | ✅ | streamOptimized 压缩 grain、zero-grain | 仅单文件，分离多 extent 不支持 |
| vdi | ✅ | ✅ | ✅ | dynamic/static | 差异盘不支持 |
| vpc (VHD) | ✅ | ✅ | ✅ | fixed/dynamic | 差异盘不支持 |
| vhdx | ✅ | ✅ | ✅ | 1 MiB / 32 MiB 块 | 差异盘、部分存在块按零返回 |
| qed | ✅ | ✅ | ✅ | zero cluster | 带 backing 不支持 |
| bochs | ✅ | ✅ | ✅ | growing + bitmap | |
| cloop | ✅ | ✅ | ✅ | zlib 块 | |
| dmg (UDIF) | ✅ | ✅ plist/blkx | ✅ | raw / zlib / zero / ignored mish 块；虚拟大小取 koly SectorCount；LBA1 的 GPT 不要求扇区 0 有 0x55AA MBR | bzip2/ADC/lzfse 块与分段 DMG 不支持 |
| parallels | ✅ | ✅ | ✅ | v2/v3 头 | 差异盘不支持 |
| android_sparse | ✅ | ✅ total/chunks | ✅ | RAW / FILL / DONT_CARE / CRC32 chunk，按需虚拟展开 | 只读封装；内部可以是原始受支持文件系统、带 MBR/GPT 分区的文件系统或原始 Android super LP 元数据（不支持 qcow2 等嵌套磁盘镜像封装） |

分区/文件系统：MBR、GPT、FAT12/16/32、exFAT（只读）、ext2/3/4、NTFS、EROFS、ISO 9660、SquashFS、APFS（只读），并支持 LVM2 PV 扫描（裸盘与 MBR/GPT 分区；Linux LVM 类型 GUID `e6d6d379-...`）与 Android super LP 元数据（raw 或 Android sparse；逻辑分区经由 linear/zero extent 只读映射）。LVM2 只映射 linear 与单条带（`stripe_count=1`）segment；thin、`stripe_count>1` 的 striped/RAID 与缺失 PV 会列出并标记 `available=False` 及原因。

文件系统读写对照：

| 文件系统 | 读 | 建文件/目录 | 覆盖写 | 删除 | 重命名 | 备注 |
|---|---|---|---|---|---|---|
| FAT12/16/32 | ✅ | ✅ | ✅ | ✅ | ❌ | 8.3 + LFN，维护 FAT32 FSInfo；无 POSIX mode；不支持 rename/truncate |
| exFAT | ✅ | ❌ | ❌ | ❌ | ❌ | 只读；FAT 链与 NoFatChain、upcase 表大小写查找、UTF-16 长文件名、时间戳、ValidDataLength；不支持写入 |
| ext2/3/4 | ✅ | ✅ | ✅ | ✅ | ✅ | 需 metadata_csum；extent 树 depth 5；htree 目录写入重建为线性；脏卷先做 jbd2 回放；mode/mtime 透传；xattr 可 list/get/set/remove（含外置块）；硬链接；稀疏 truncate/扩容、chmod/set_meta、POSIX 文件/目录 rename |
| NTFS | ✅ | ✅ | ✅ | ✅ | ✅ | MFT/runlist/`$Bitmap` 写；稀疏截断/扩容（驻留 ↔ 非驻留、补零、尾块清零）；硬链接及按链接项删除/重命名/仅大小写重命名；符号链接 reparse point（`IO_REPARSE_TAG_SYMLINK`，路径解析会跟随，`stat`/`readlink` 可见）；更新 `$STANDARD_INFORMATION` 与全部 `$FILE_NAME` 的 mtime；备用数据流（读写/截断/删除，驻留或非驻留）；EA 写入 `$EA_INFORMATION`/`$EA`（驻留或非驻留，合计 64 KiB，ASCII 名称）；目录索引全程按卷 `$UpCase` 表排序（常驻 `$INDEX_ROOT` 插入、首次 INDX 溢出、重建、查找），索引块大小取自 `$INDEX_ROOT`（64 KiB 簇上的 4 KiB 块），同步 `$MFTMirr`；索引分配上限与其余限制见下文 |
| EROFS | ✅ | ✅ | ✅ | ✅ | ✅ | 读：flat/inline/chunk、compact/extended inode、LZ4 压缩；写：整镜像重建为未压缩 flat-plain（4096 字节块、64 字节 extended inode），保留 uid/gid/mtime_nsec，支持建文件/建目录/删除/重命名/截断/chmod/mtime/符号链接，未用尾部清零；带 xattr 或特殊 inode 类型的镜像拒绝重建；不支持硬链接 |
| ISO 9660 | ✅ | ✅ | ✅ | ✅ | ✅ | Rock Ridge（名称、权限、mtime、符号链接）+ Joliet Unicode 名称；写：2048 字节扇区整镜像重建（读取时拒绝其它逻辑块大小），未用尾部清零，支持建文件/建目录/删除/重命名/截断/chmod/mtime/符号链接；已有 multi-extent/interleaved 文件会拒绝；重写不保留 El Torito/UDF/isohybrid 元数据；不支持硬链接/xattr |
| SquashFS 4.0 | ✅ | ❌ | ❌ | ❌ | ❌ | gzip/xz/lz4/zstd、fragment、稀疏块、符号链接；只读；完整解析 xattr 表与 xattr-id 表（basic/extended inode、OOL 值），支持 `listxattr`/`getxattr` |
| APFS | ✅ | ❌ | ❌ | ❌ | ❌ | 未加密卷；多卷挂在 `/` 下、sealed 卷（无节点头 hashed 目录 + file-extent 树 + integrity metadata）、符号链接、xattr（内嵌 + 数据流）、稀疏/多段 extent、decmpfs 压缩（zlib、plain、LZVN/LZFSE、LZBITMAP）；只读；加密卷会列出但不可用；不支持 Fusion 与快照 |

## 架构

```
qemu-fs-rs/
├── src/
│   ├── io.rs            # BlockDevice、FileDevice、SubDevice、flock/F_GETLK、字节序工具
│   ├── format/          # 每个格式一个文件，对照 QEMU block/*.c；android_sparse.rs
│   ├── partition.rs     # MBR / GPT
│   ├── lvm.rs           # LVM2 PV/MDA/CRC + 文本 metadata 扫描与 LV 映射
│   ├── android_super.rs # Android super LP geometry/metadata/extent 与只读分区设备
│   ├── fs/              # fat.rs、exfat.rs、ext.rs、ext_write.rs、erofs.rs、erofs_write.rs、iso9660.rs、squashfs.rs、ntfs.rs、apfs.rs、mkfs.rs、mod.rs
│   ├── py.rs            # PyO3 绑定
│   ├── bin/qemu-fs.rs   # cargo 版 CLI，与 wheel 版同一套子命令（t_cli_bin 直接测它）
│   └── lib.rs
├── python/qemu_fs/      # qemu-fs wheel 内 Python 包：__init__.py、__main__.py
├── cli/                 # 独立分发包 qemu-fs-cli：pyproject.toml、qemu_fs_cli/cli.py
├── tests/
│   ├── make_images.py、make_qcow2.py、make_qcow2_variants.py、make_android.py
│   ├── test_all.py      # Python 端到端测试（可选 e2fsck/fsck.fat/ntfs-3g/pycdlib 交叉校验）
│   └── test_external.py # qemu-img、fsck.erofs、xorriso 交叉校验（CI 中强制要求）
├── .github/             # CI workflow、issue 表单、PR 模板、Dependabot
├── CONTRIBUTING.md、SECURITY.md
├── examples/            # demo.py、qfs_http.py（只读 HTTP 文件浏览）
└── docs/qemu-mapping.md
```

每一层都是 `BlockDevice`，因此可以任意堆叠：`qcow2 → 分区 → ext4`、`vmdk → 分区 → FAT32`、`qcow2(overlay) → qcow2(base)`。

## 测试

```bash
python3 tests/make_images.py     # ext4 用 mkfs.ext4 + debugfs；NTFS 需 mkntfs/ntfscp；exFAT 需 mkfs.exfat（EXFAT_TOOLS）；SquashFS xattr 需 mksquashfs（SQUASHFS_TOOLS）；LVM 夹具为纯 Python 生成
python3 tests/make_android.py    # 纯 Python 生成 Android sparse/super 夹具
python3 tests/test_all.py        # 1.11.1 验证环境 1603 passed, 0 failed（5 项 SKIP：缺少 mkntfs 的 ntfs 64k 与 4 项 ntfs-3g 工具检查；fsck.fat/mkfs.exfat/mksquashfs 与可选的 pycdlib 交叉校验在工具可用时自动追加）
python3 tests/test_external.py --require-tools   # 用 qemu-img check/info 检查 qcow2+ext4、fsck.erofs 检查 EROFS、xorriso 检查 ISO 9660
```

测试覆盖所有镜像格式与文件系统、分区表、写入往返、日志回放、Android sparse/super、LVM2、两套 CLI、Python 异常与 import-tree 回归、模糊测试，以及 `e2fsck`/`fsck.fat`/ntfs-3g/`pycdlib` 交叉校验；`test_external.py` 另用 `qemu-img`/`fsck.erofs`/`xorriso` 做真实工具交叉验证。GitHub Actions（[`.github/workflows/ci.yml`](.github/workflows/ci.yml)）会在每次 push 和 pull request 时安装这些真实工具、构建 wheel 与两套 CLI 并运行同一组命令。本地开发环境见 [CONTRIBUTING.md](CONTRIBUTING.md)，完整逐版本清单见 [CHANGELOG.md](CHANGELOG.md) 与 [tests/test_all.py](tests/test_all.py)。

健壮性：仓库自带三层模糊测试，全部要求“损坏镜像只能报错，不能 panic/越界/超大分配”。

```bash
# 1) 稳定工具链即可跑，确定性变异、可复现
FUZZ_ITERS=2000 cargo test --release --test fuzz_malformed -- --nocapture

# 2) 覆盖率引导（需 nightly + cargo-fuzz）
cargo install cargo-fuzz
cargo +nightly fuzz run image fuzz/corpus

# 3) Python 侧（需 pip install atheris）
python fuzz/atheris_qemu_fs.py fuzz/corpus
```

`tests/fuzz_malformed.rs` 以各格式 fixture 为种子，10 类变异（头字段翻转、随机字节、截断、清零、尾部追加），每例把 `partition::parse` → `probe_dev` → `open_dev` → `read_at` → `fs::detect` → `list`/`stat`/`read_range`/`read_file`/`list_xattr` 全包在 `catch_unwind` 里；失败样本可用 `DUMP_FAIL=1` 落盘，单格式用 `FUZZ_ONLY=<label>`。`fuzz/` 与 `fuzz/atheris_qemu_fs.py` 是给有 libFuzzer/Atheris 环境的人用的骨架，共用 `qemu_fs::fuzz::exercise_bytes`。

写路径用外部工具交叉验证：`fsck.fat -n`、`e2fsck -fn`、`ntfsls` / `ntfscat` / `ntfsfix` 均无报错。

## 已知限制

- **写入没有崩溃一致性**：没有 journal 或写顺序屏障；修改镜像前请使用 `backup=True` 或自行备份。
- **只读格式**：exFAT、SquashFS、APFS、Android sparse/super 与 LVM2 逻辑卷均为只读。写入和格式化仅支持 raw/qcow2 镜像；格式化（`mkfs`）仅支持 ext4、FAT、EROFS、ISO 9660（NTFS 没有格式化实现）。
- **EROFS / ISO 9660 写入为整镜像重建**：每次修改都会把整棵树和数据读入内存，应用修改后原地重写整个镜像；并非原子写，内存占用随镜像内容增长。EROFS 重写输出未压缩 flat-plain inode，遇到 xattr 或不支持的 inode 类型会拒绝；ISO 重写输出全新的 Rock Ridge + Joliet ISO 9660 文件系统，不会保留 El Torito 启动目录、UDF、isohybrid MBR 等非 ISO9660 元数据。详见 [docs/limitations.zh-CN.md](docs/limitations.zh-CN.md)。
- **qcow2 限制**：refcount 表不会扩展；不支持快照删除/回滚；不要与 QEMU 同时写同一镜像。
- **大文件**：请使用 `open()`/`stream()`，不要用 `read_file()`（会整文件读入内存，部分文件系统对超过 1 GiB 的文件直接报错）。
- **校验范围**：解析器对损坏镜像做边界检查，但不提供 `qemu-img check` 级别的完整性校验；写入通过外部工具和往返测试验证。
- **构建/平台范围**：已发布 wheel 仅支持 `manylinux_2_34 x86_64`，其他平台需从源码构建；`extract()` 的宿主元数据恢复仅在 Unix 上生效。

完整清单见 [docs/limitations.zh-CN.md](docs/limitations.zh-CN.md)，包括 qcow2 写入约束、NTFS/ext4/FAT 写入边界、APFS/SquashFS/LVM2/Android 细节、xattr 规则、流式行为与异常语义。

## 许可

本项目整体按 **GPL-2.0-or-later** 分发（`LICENSE`），商用闭源集成前请先评估 GPL 义务。

- 从 QEMU 移植的文件保留原始许可证：qcow2/qcow/vmdk/vpc/bochs/cloop/dmg/parallels 为 MIT，vdi 为 GPL-2.0-or-later，qed/vhdx 为 LGPL-2.0-or-later；逐文件 SPDX 头与 `NOTICE` 列出来源和版权人。
- `src/fs/*`、`src/io.rs`、`src/partition.rs`、`src/py.rs`、`src/bin/*`、`python/qemu_fs/*` 为本项目原创，按 GPL-2.0-or-later 授权。
- ext4 块组位图初始化按磁盘格式独立实现（对照内核 `ext4_init_block_bitmap()` 语义），不是内核代码逐行移植。
- LGPL 部分的对应源码即本仓库。
