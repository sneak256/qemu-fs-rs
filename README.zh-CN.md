# qemu-fs

[English](README.md) | 简体中文

**A disk image filesystem tool** — read and write ext4/FAT/NTFS, format ext4/FAT, and read exFAT/EROFS/SquashFS/APFS *inside* qcow2, raw, vmdk and vhdx images, from Python or the CLI. No root, no mount, no FUSE, no `qemu-img`.

**磁盘镜像文件系统工具**：直接读写镜像**内部**的文件系统（ext4、FAT、NTFS 可读写，ext4/FAT 可从零格式化，exFAT、EROFS、SquashFS、APFS 只读），同时支持 LVM2 逻辑卷扫描和 Android `super.img` 逻辑分区——支持 qcow2 / raw / vmdk / vhdx 以及 Android sparse 等容器。**不需要 root，不需要 mount，不需要 FUSE，也不需要 qemu-img。**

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

把 QEMU 磁盘镜像（block 层）的格式解析移植成 **纯 Rust 库**，并提供 **Python 扩展**（PyO3）和命令行工具。不依赖 QEMU、qemu-img 或任何 C 库，可以直接在 Python 里打开 qcow2 / vmdk / vdi / vpc / vhdx 等镜像，浏览分区和文件系统，并在 raw / qcow2 上原地写入、从零格式化。

参考实现为 `qemu-src/`（`git clone --depth 1` 的 QEMU master），逐格式对照 `block/*.c` 移植，见 [docs/qemu-mapping.md](docs/qemu-mapping.md)。版本历史见 [CHANGELOG.md](CHANGELOG.md)。

## 特性

- **13 种镜像格式**：raw、qcow2(v2/v3，压缩簇、扩展 L2、backing 链、快照元数据、簇分配 + 引用计数 + COW 写)、qcow(v1)、vmdk(monolithicSparse / streamOptimized / flat)、vdi、vpc(VHD fixed/dynamic)、qed、bochs、cloop、dmg(UDIF)、parallels、vhdx、android_sparse（只读）
- **分区表**：MBR（含扩展分区链）、GPT（类型名、分区名、GUID）
- **文件系统读**：FAT12/16/32、exFAT（多段 UTF-16 文件名、upcase 表、FAT 链与 NoFatChain、ValidDataLength，只读）、ext2/3/4（extent 树 + 三级间接块 + inline_data）、NTFS（MFT + runlist + 目录 B+ 树 + LZNT1 + ADS + reparse point）、SquashFS 4.0（gzip/xz/lz4/zstd、fragment、稀疏块、符号链接、`user./trusted./security.` xattr 表，只读）、EROFS（flat/inline/chunk、compact/extended inode、LZ4 full/compact 索引、符号链接）、APFS（未加密卷：目录、符号链接、xattr、稀疏/多段 extent、多卷容器、带 64 位系统卷 inode 的卷组、sealed 卷、decmpfs 透明压缩；只读）
- **文件系统写**：FAT、ext4、NTFS 建文件、建目录、覆盖写、删除与重命名；ext4 另支持稀疏截断/扩容、chmod/set_meta、目录跨父级重命名并更新 `..` 与父目录链接数；NTFS 另支持稀疏截断/扩容、硬链接、Windows 符号链接 reparse point、`$STANDARD_INFORMATION`/`$FILE_NAME` mtime 更新、备用数据流（ADS 读写/截断/删除）与扩展属性（`$EA_INFORMATION`/`$EA`，驻留或非驻留）；`fs.open(path, "wb")` 支持分块流式写大文件；`import_tree` / `extract` 与两套 CLI 均按 1 MiB 分块搬运普通文件，ext4 透传权限、mtime 与符号链接，NTFS 透传 mtime 与符号链接，不需要 root、不需要 FUSE
- **Android sparse 与 super**：可读 Android sparse 镜像（RAW/FILL/DONT_CARE/CRC32 chunk，按需虚拟展开，不整盘分配内存）及其 raw 内容；解析 Android `super.img` 的 LP 元数据（v10.0–10.2、主/备份 geometry 与 metadata slot、`_a`/`_b` 槽位后缀、linear/zero extent、group 与 block device），每个逻辑分区都以只读 `BlockDevice` 暴露，并自动探测其中的文件系统——无需先跑 `simg2img` / `lpunpack`（`Image.super_partitions()` / `SuperPartition`）
- **LVM2 逻辑卷**：从裸 PV 及 MBR/GPT 分区扫描 LVM2 label/MDA 元数据（含环绕 metadata），按 PV UUID 跨盘解析 VG，读取 linear 与单条带（`stripe_count=1`）segment；thin、多条带/RAID 与缺失 PV 会列出但标记 `available=False` 并说明原因。逻辑卷只读（`Image.logical_volumes()` / `LvmVolume`）
- **写保护**：可写打开用 `flock` 阻止并发 qemu-fs 进程，并用 `fcntl(F_GETLK)` 检测 QEMU / qemu-img 的写锁；`backup=True` 在首次写入时生成稀疏、原子的 `.bak`；只读镜像回放日志自动在临时副本上做
- **Python 原生 API**；**可从零格式化 ext4 / FAT12 / FAT16 / FAT32**。命令行工具是独立分发包 [`qemu-fs-cli`](https://pypi.org/project/qemu-fs-cli/)
- 纯 Rust 核心，无运行时依赖

## 安装

```bash
pip install qemu-fs            # 只装库
pip install qemu-fs-cli        # 可选：qemu-fs 命令（依赖 qemu-fs）

# 从源码构建 wheel（需要 Rust 1.88+）
cd qemu-fs-rs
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

双分区盘不再“自动挑第一个”：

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
- 只读镜像上 `filesystem(replay=True)` 会在系统临时目录复制一份、在副本上回放日志，打开后立即删除副本，原镜像不变；`replay_copy=False` 可退回“必须显式可写”的旧行为。

## 格式化

从零创建文件系统，不依赖 `mke2fs` / `mkfs.fat`，直接写镜像块。新文件只支持 raw；已有 raw/qcow2 也可以原地格式化。

```python
import qemu_fs

# 新建 64 MiB raw 并格式化；size 只在新建时使用
img = qemu_fs.mkfs("disk.raw", "ext4", size=64 << 20, label="ROOT")
fs = img.filesystem()

# 已有镜像原地格式化；已有文件系统/分区表/非零数据必须显式 force
img = qemu_fs.open("disk.qcow2", writable=True, backup=True)
fs = img.format_fs("fat32", label="DATA", force=True)
```

`ext4` 使用 4096 字节块、extent、filetype、large_file、ext_attr / extra_isize（256 字节 inode、`i_extra_isize=32`，用于承载 xattr），不创建 journal / lost+found / metadata_csum；因此写路径不需要 journal 回放，现有 `ext4` 写入器可以直接维护它。三种目标格式在写自己的结构前都会先清零镜像最前面 4 KiB，避免上一份文件系统的 superblock 签名残留（ext4/EROFS 在 1024，FAT/NTFS/MBR 在 0）——否则 FAT32 的 32 个保留扇区不碰 1024，`detect` 会继续把新卷认成旧的 ext4/EROFS，写入也会落到旧结构里。`fat` 默认按镜像大小选择 FAT12/16/32，也可以显式传 `fat_bits=12/16/32`。格式化是破坏性操作：已有文件系统、分区表、或 raw 开头有非零数据时，不传 `force=True` 会拒绝。

```bash
qemu-fs mkfs disk.raw ext4 --size 64M --label ROOT
qemu-fs mkfs disk.raw fat32 --size 64M --label DATA
qemu-fs mkfs disk.img ext4 --force --label NEW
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
| | `.create(path, data=None, mode=None, mtime=None)` `.mkdir(path, mode=None, mtime=None, parents=False)` `.write_file(path, data, mode=None, mtime=None)` `.write_text(path, str)` | 创建/覆盖；mode 仅 ext4 持久化，mtime 在 ext4 与 NTFS 持久化，FAT 两者都忽略；覆盖 NTFS 文件时保留其 ADS、硬链接与 EA，并清除 reparse 点 |
| | `.remove(path)` / `.unlink(path)` | 删除（FAT/ext4/NTFS；NTFS 会重建目录索引） |
| | `.rename(src, dst)` `.truncate(path, size)` `.chmod(path, mode)` `.set_meta(path, mode=None, mtime=None)` | 重命名/移动（ext4 带 POSIX 覆盖与子树检查；NTFS 支持文件与目录，含仅大小写与硬链接文件名）、稀疏截断/扩容（ext4 与 NTFS）、权限/mtime 修改（mode 仅 ext4；mtime ext4 与 NTFS）；NTFS 的 chmod 是空操作，FAT 拒绝 rename/truncate |
| | `.symlink(path, target, mode=None, mtime=None)` `.link(src, dst)` `.listxattr(path)` `.getxattr(path, name)` `.setxattr(path, name, value)` `.removexattr(path, name)` `.import_tree(src_dir, dest=None, overwrite=False, skip_existing=False)` `.extract(dest, *, overwrite=False, allow_symlinks=False, allow_absolute_symlinks=False, preserve=True)` | 符号链接（ext4；NTFS 写 Windows 符号链接 reparse point）、硬链接（ext4/NTFS；NTFS 仅文件）、扩展属性（ext4/NTFS 读写；SquashFS/APFS 只读）与目录树 ↔ 镜像。ext4 透传/还原文件、目录、根目录的 mode/mtime 并保留符号链接；NTFS 保留 mtime 与符号链接。返回值是文件与符号链接数，目录会创建但不计数 |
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

分区/文件系统：MBR、GPT、FAT12/16/32、exFAT（只读）、ext2/3/4、NTFS、EROFS、SquashFS、APFS（只读），并支持 LVM2 PV 扫描（裸盘与 MBR/GPT 分区；Linux LVM 类型 GUID `e6d6d379-...`）与 Android super LP 元数据（raw 或 Android sparse；逻辑分区经由 linear/zero extent 只读映射）。LVM2 只映射 linear 与单条带（`stripe_count=1`）segment；thin、`stripe_count>1` 的 striped/RAID 与缺失 PV 会列出并标记 `available=False` 及原因。

文件系统读写对照：

| 文件系统 | 读 | 建文件/目录 | 覆盖写 | 删除 | 重命名 | 备注 |
|---|---|---|---|---|---|---|
| FAT12/16/32 | ✅ | ✅ | ✅ | ✅ | ❌ | 8.3 + LFN，维护 FAT32 FSInfo；无 POSIX mode；不支持 rename/truncate |
| exFAT | ✅ | ❌ | ❌ | ❌ | ❌ | 只读；FAT 链与 NoFatChain、upcase 表大小写查找、UTF-16 长文件名、时间戳、ValidDataLength；不支持写入 |
| ext2/3/4 | ✅ | ✅ | ✅ | ✅ | ✅ | 需 metadata_csum；extent 树 depth 5；htree 目录写入重建为线性；脏卷先做 jbd2 回放；mode/mtime 透传；xattr 可 list/get/set/remove（含外置块）；硬链接；稀疏 truncate/扩容、chmod/set_meta、POSIX 文件/目录 rename |
| NTFS | ✅ | ✅ | ✅ | ✅ | ✅ | MFT/runlist/`$Bitmap` 写；稀疏截断/扩容（驻留 ↔ 非驻留、补零、尾块清零）；硬链接及按链接项删除/重命名/仅大小写重命名；符号链接 reparse point（`IO_REPARSE_TAG_SYMLINK`，路径解析会跟随，`stat`/`readlink` 可见）；更新 `$STANDARD_INFORMATION` 与全部 `$FILE_NAME` 的 mtime；备用数据流（读写/截断/删除，驻留或非驻留）；EA 写入 `$EA_INFORMATION`/`$EA`（驻留或非驻留，合计 64 KiB，ASCII 名称）；目录索引全程按卷 `$UpCase` 表排序（常驻 `$INDEX_ROOT` 插入、首次 INDX 溢出、重建、查找），索引块大小取自 `$INDEX_ROOT`（64 KiB 簇上的 4 KiB 块），同步 `$MFTMirr`；索引分配上限与其余限制见下文 |
| EROFS | ✅ | ❌ | ❌ | ❌ | ❌ | flat/inline/chunk、compact/extended inode、LZ4 压缩；只读 |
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
│   ├── fs/              # fat.rs、exfat.rs、ext.rs、ext_write.rs、erofs.rs、squashfs.rs、ntfs.rs、apfs.rs、mkfs.rs、mod.rs
│   ├── py.rs            # PyO3 绑定
│   ├── bin/qemu-fs.rs   # cargo 版 CLI，与 wheel 版同一套子命令（t_cli_bin 直接测它）
│   └── lib.rs
├── python/qemu_fs/      # qemu-fs wheel 内 Python 包：__init__.py、__main__.py
├── cli/                 # 独立分发包 qemu-fs-cli：pyproject.toml、qemu_fs_cli/cli.py
├── tests/
│   ├── make_images.py、make_qcow2.py、make_qcow2_variants.py、make_android.py
│   └── test_all.py
├── examples/            # demo.py、qfs_http.py（只读 HTTP 文件浏览）
└── docs/qemu-mapping.md
```

每一层都是 `BlockDevice`，因此可以任意堆叠：`qcow2 → 分区 → ext4`、`vmdk → 分区 → FAT32`、`qcow2(overlay) → qcow2(base)`。

## 测试

```bash
python3 tests/make_images.py     # ext4 用 mkfs.ext4 + debugfs；NTFS 需 mkntfs/ntfscp；exFAT 需 mkfs.exfat（EXFAT_TOOLS）；SquashFS xattr 需 mksquashfs（SQUASHFS_TOOLS）；LVM 夹具为纯 Python 生成
python3 tests/make_android.py    # 纯 Python 生成 Android sparse/super 夹具
python3 tests/test_all.py        # 1.10.1 验证环境 1522 passed, 0 failed（5 项 SKIP：缺少 mkntfs 的 ntfs 64k 与 4 项 ntfs-3g 工具检查；fsck.fat/mkfs.exfat/mksquashfs 检查在工具可用时自动追加）
```

覆盖所有格式的数据读取（压缩簇、扩展 L2、backing 链）、元数据、MBR/GPT、FAT/exFAT/ext4/NTFS/SquashFS/APFS 读取（跨 extent、跨 runlist、80 项索引目录、SquashFS 四压缩器与 300 项目录、SquashFS xattr 含二进制/空值/长 OOL 值、测试生成的 APFS 未封存/封存/多卷/卷组/64 位 inode/Unicode/加密/损坏镜像，含 xattr、符号链接与 decmpfs 压缩、UDIF raw/zlib/ignored 块与无 MBR 的 GPT 分区）、三种文件系统写入往返、ext4 inline_data 与 htree、强碎片文件、脏卷日志回放、NTFS 压缩流与 ADS、qcow2 快照 COW / 稀疏 L1 / 多 L1 / 跨 refcount 块，1.7.0 新增的 SquashFS xattr 表解析、exFAT 只读支持、LVM2 裸盘/MBR/GPT PV 扫描与 LV 映射（含环绕 MDA、thin/striped 不可用原因、LV 内 ext4）、NTFS 删除/重命名与索引重建及 `ntfsfix -n` 校验、ext4 rename/chmod/truncate（含 inline 镜像）与 `e2fsck -fn` 校验，以及 wheel 与 cargo 两套 CLI 的 `lvs`/`--lv`/`rename`/`chmod`/`truncate`/`symlink`/`readlink` 用例；1.7.1 回归覆盖 ext4 稀疏 truncate（`debugfs punch` + `e2fsck -fn`）、普通文件父路径与 `.`/`..` 叶子名拒绝（镜像字节不变）、NTFS 仅改大小写重命名、UTF-16/`$UpCase` 排序与硬链接拒绝，以及可选的 64 KiB 簇 / 4 KiB 索引块 NTFS 多块重建（`ntfsfix -n` 校验）。1.7.2 回归（`t_ntfs_172`）使用独立原始 NTFS 解析器断言新建目录的常驻 `$INDEX_ROOT` 与恰好首次溢出到 INDX 的目录块在创建时即按卷 `$UpCase` 表排序（`strasse` < `straße` < `😀emoji`）。1.8.0 回归（`t_ntfs_180`）通过 Python API、原始 MFT/索引/EA/reparse 解析、Python CLI 与 ntfs-3g（`ntfsfix -n`、`ntfsls`、`ntfscat`、`ntfsinfo`）覆盖完整 NTFS 写路径：文件/目录/硬链接的 mtime、驻留/非驻留/稀疏 truncate 与补零、ADS 增删改查与截断、驻留与非驻留 EA（最大 60 KiB）、硬链接语义、经父路径与叶路径的符号链接解析、压缩流拒绝与重写为未压缩、常驻索引顺序与目录属性位。1.9.0 新增（`t_android_sparse`、`t_android_super`）覆盖 Android sparse 的 RAW/FILL/DONT_CARE/CRC32 chunk、跨 chunk 与镜像末尾读取、畸形 header/chunk、sparse 封装的 EROFS 与 super 镜像，LP geometry/metadata 主备回退、10.0–10.2 版本头、槽位后缀、linear/zero extent、不可用分区原因、自动探测与冲突报错，以及 Python/Rust 两套 CLI 的 `superls`/`--super-partition`/`--super-slot` 和 `qfs_http.py` 从逻辑分区提供文件。1.9.1 回归覆盖 sparse chunk 精确载荷长度（拒绝 RAW/FILL/DONT_CARE/CRC32 的多余载荷）、大于 1 的 metadata 槽位与跳过后缀标志非法的槽位、仅给 `super_slot` 的自动选择、自动 super 路径拒绝 `replay`/`force`、Rust CLI 全局选项前置与 `--super-slot` 严格校验、`superls` 拒绝 `--super-partition`，以及 `qfs_http.py` 仅用槽位提供文件。1.9.2 清理项补测 raw 与 sparse 封装的 super 镜像统一 replay/force 报错、只读 super 的 `replay_copy=False`、仅给槽位时的人类可读槽位号、Python CLI 对负数和溢出的 `--super-slot` 以退出码 2 拒绝，以及 Rust CLI 对 sparse super 的 replay/force 拒绝。1.10.0 流式写回归（`t_stream_write`）覆盖 ext4/FAT32/NTFS 分块写入（多种块大小、跨多次刷新的大文件、覆盖/缩小、空文件、NTFS 700/701 字节驻留边界、硬链接、异常/丢弃中止、错误方向与非法模式、旧式位置参数 `follow`、Python 与 Rust CLI `put`、关闭后 `set_meta` 以及 `e2fsck -fn` 清洁性）。1.10.1 体验回归（`t_ux_101`）覆盖标准 Python 路径异常与完整路径文案（含宿主侧缺失文件）、`ENOTEMPTY` 映射 `OSError`、写句柄 `flush()` 抛 `NotImplementedError`、`mkdir(parents=True)`/`mkdir -p` 幂等与 `..` 原子拒绝、`import_tree` 自动创建、先校验宿主源、冲突预检与 `overwrite`/`skip_existing` 合并、写命令拒绝 `--json`、`put` 目标路径归一化、`Entry.to_dict()`/CLI JSON 字段（`mode`/`mode_str`/`mtime_unix`）、根目录 xattr、`put` 反序守卫与源检查、备份复用与 `--backup-strict`（含 `mkfs`）、全局选项后置、`stat --no-follow` 悬空符号链接、空输出、`walk` 深度校验与提示、Rust CLI 多分区拒绝及 `extract` 选项。sparse 夹具与 AOSP `simg2img` 解包结果逐字节一致；`super.img` 元数据与提取出的逻辑分区已用 AOSP `liblp`（`ReadMetadata`）交叉核对。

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

- **写入没有崩溃一致性**：没有 dirty bit、写顺序屏障和 journal；断电可能留下泄漏簇或半写状态。写前请用 `backup=True` 或自行复制。
- **qcow2 的 refcount 表不扩展**：表容量创建时固定，host 簇超出覆盖范围会报 `refcount table is too small`；refcount 块按需分配。快照删除/回滚不支持。
- **不支持用 QEMU 同时写同一镜像**：本库在打开时用 `flock` + `F_GETLK` 检测已有占用并拒绝，但不会与 QEMU 协同写入；QEMU 在本库打开之后启动仍可能抢到锁，请先关闭 QEMU。
- **ext4 稀疏文件**：逻辑大小可以大于卷大小，`stat().size` 与 `read_range()` 一致，超出卷的块按零返回；`read_file()` 对超过 1 GiB 的文件会报错，请改用 `read_range()`/`open()`。
- **SquashFS 边界**：目录流上限 64 MiB；lzma/lzo 压缩在 `open()` 时明确报不支持；`extract()` 只处理普通文件/目录/符号链接，遇到 fifo/设备节点会报错；xattr 只读（`listxattr`/`getxattr`，支持 `user.`/`trusted.`/`security.` 等前缀），每 inode 最多 4096 个属性、单值上限 16 MiB，支持 OOL（out-of-line）值。
- **exFAT 边界**：只读——写入报 `exfat: filesystem is read-only`。支持目录枚举、UTF-16 多段长文件名、upcase 表大小写不敏感查找、FAT 链与 NoFatChain 连续流、`ValidDataLength < DataLength` 尾部补零、时间戳与只读属性识别；不实现 TexFAT/事务 exFAT、加密与分配位图一致性校验；夹具覆盖 512 字节扇区。
- **Android sparse / super 边界**：两层均只读（wrapper 拒绝 `writable=True`，逻辑分区始终只读）。对 raw、sparse 封装或自动探测的 super 镜像使用 replay/force 时，会在任何临时复制前报 `journal replay/force is not supported on Android super logical partitions`；其它只读 sparse/super 封装报对应层的只读错误。sparse chunk 要求精确载荷长度（RAW `data_len == output`、FILL/CRC32 4 字节、DONT_CARE 0 字节），CRC32 校验和在边界检查后跳过，只接受标准 28 字节头。super 解析支持 LP 元数据 10.0–10.2、最多 64 个槽位、单内嵌 block device 的 linear 与 zero extent、槽位后缀 `_a`/`_b`（仅对槽位 0/1 有效；槽位大于 1 且没有 partition/group/device 带后缀标志时可读，`slot=None` 会跳过后缀标志非法的槽位）；引用其它 block device（`target_source != 0`）或未知 target 类型、被禁用、空分区会以 `available=False` + `reason` 列出；属性非法、缺 block device、extent/group 索引越界、metadata 区重叠会直接拒绝；SHA-256 校验头与各表。不支持 journal 回放或写入 super 内部：`filesystem(replay=True/force=True)` 会被拒绝，`superls` 拒绝 `--super-partition`（用 `--super-slot` 选择槽位），读取请用分区的 `open()`/`filesystem()`。
- **LVM2 边界**：元数据扫描只读，支持整盘 PV 与带 Linux LVM 类型 GUID 的 MBR/GPT 分区；同一 VG 的多个 PV 按规范化 PV UUID 匹配，取元数据 `seqno` 最大的一份。仅映射 linear 与单条带（`stripe_count=1`）segment；thin/thin-pool、`stripe_count>1` 的 striped、RAID/mirror/snapshot/cache 及缺失 PV 在 `logical_volumes()` 中列出并给出 `available=False` 与 `reason`。解析 LVM 文本元数据但不写回；不实现设备映射标签、重复 PV 消歧策略与测试未覆盖的非常规 extent_size。逻辑卷为只读 `BlockDevice` 视图（`LvmVolume.open()` 返回 `Image`，`LvmVolume.filesystem()` 探测其内文件系统）。
- **APFS 边界**：只读——所有写操作报 `apfs: filesystem is read-only`。加密卷会出现在顶层目录但访问时明确报 `apfs: volume '...' is encrypted; encrypted APFS volumes are not supported`（不尝试解密）。不支持 Fusion 容器与快照。卷组通过“根 inode 恒为 2、内部全程保留完整 64 位 file id”支持（保留系统卷 inode 空间 bit 59；`Entry.inode` 是低 32 位兼容视图，完整值看 `Entry.inode64`）。hashed 目录查找对名字做 Unicode 完整大小写折叠（大小写不敏感卷）与规范 NFD 分解；极少数码点上 Apple 特定版本的 Unicode 表可能不同。`read_file()` 拒绝大于 1 GiB 的文件（改用 `read_range()`）；内联 decmpfs 超过 16 MiB、xattr 数据流超过 64 MiB 会直接报错而不分配。LZVN/LZFSE 解压依赖 `ferrosys-lzfse`，但当前测试生成器只覆盖 zlib、plain 与 LZBITMAP（测试环境没有 LZVN/LZFSE 压缩器）。
- **流式读写**：`fs.read_range(path, offset, length)` 只取覆盖该范围的块；`with fs.open(path) as f:` 得到 `File`，支持 `read(n)`（默认 1 MiB，内部按 1 MiB 切片）、`seek`/`tell`、`chunks(n)`、迭代与 `stream(path, chunk_size)`。ext4 按 extent（含间接块）定位，FAT 走簇链跳过不相关簇，NTFS 走 $DATA runlist，EROFS 未压缩布局按块直读；EROFS 压缩 inode 与 NTFS 压缩流仍要整文件解码后切片（压缩单元不可独立寻址）。大文件写入用 `with fs.open(path, "wb") as f:`，返回的 `File.write(data)` 接受任意大小 bytes-like 分块并返回写入字节数；模式串为 `"rb"`/`"r"`（默认）与 `"wb"`/`"w"`，旧式位置参数 `open(path, False)` 仍表示 `follow=False`。`bytes`/`bytearray` 零拷贝读取并按内部 1 MiB 切片写入；其他 bytes-like 对象（如 `memoryview`）由 Python 侧按 1 MiB 切片，单次临时转换不超过 1 MiB（不可切片对象退回复制）。峰值内存以调用方缓冲区加约 1–2 MiB 为上限（每个文件系统 1 MiB 刷新缓冲；NTFS ≤700 字节文件在关闭前保持驻留，额外硬链接/属性占满 MFT 记录时回退为非驻留）。ext4 按块段分配/写入，每个已初始化 extent 最多 32768 块（`ee_len` 上限），关闭时提交 extent 树、大小与时间戳；FAT 打开时即创建/截断目录项，随数据到达链接簇并在关闭时更新目录项；NTFS 分配/写入/链接簇，关闭时写入驻留或非驻留 `$DATA`、更新 MFT 元数据并刷新硬链接目录键。写入失败、`with` 块抛异常或未 `close()` 即丢弃时，会中止并释放新分配的块；因打开时已创建/截断，文件保持为空。`close()`/正常离开上下文提交；写句柄调用 `flush()` 抛 `NotImplementedError`（不再是静默空操作）。流式写仅覆盖 ext4/FAT/NTFS 的默认文件流；NTFS 备用数据流仍用 `write_stream(path, name, data)` 整块写入。`import_tree()`、`extract()` 与两套 CLI 的 `put` 均按 1 MiB 分块搬运普通文件。
- **`read_file()` 仍会物化整文件**，读 3.9 GB `vmlinux` 会占 3.9 GB 内存。大文件请用 `open()`/`stream()` 自己写盘；`extract()` 现在按 1 MiB 分块写出普通文件。

- **FAT 忽略 mode/mtime；NTFS 忽略 mode**：NTFS 在 `$STANDARD_INFORMATION`/`$FILE_NAME` 中持久化 mtime，`extract` 会按报告的 mtime 还原宿主文件时间；`chmod` 在 NTFS 上是空操作（没有 POSIX mode）。
- **元数据类型**：`info()` 的数值字段与 `Entry.mtime` 以字符串返回（原始秒数看 `Entry.mtime_unix`）；`Entry.mode` 是含 `S_IFREG/S_IFDIR` 类型位的整数，比较权限请 `& 0o7777`；`Entry.to_dict()` 与 CLI JSON 统一使用整数 `mode` 加 `mode_str`。
- **异常**：路径类失败映射为标准 Python 异常（`FileNotFoundError`、`FileExistsError`、`IsADirectoryError`、`NotADirectoryError`）；无效的 `open()` 模式抛 `ValueError`；读写方向错误、只读文件系统、损坏镜像与不支持特性抛 `RuntimeError`。错误文案包含完整请求路径与缺失组件；`extract()` 冲突提示同时给出 Python 关键字与 CLI 选项。
- **extract 的元数据恢复仅 Unix**：Windows 构建时权限/时间恢复为空实现。
- **宿主符号链接策略**：`overwrite=False` 时，宿主上已存在的文件或符号链接一律拒绝。`overwrite=True` 时，镜像中的普通文件不会覆盖宿主符号链接（`O_NOFOLLOW`）；镜像中的符号链接可以替换宿主链接本身，实现用 `unlinkat` 删除链接、再 `symlinkat` 创建，绝不跟随或写入链接目标。目录不能被文件或链接替换。
- **extract 默认先做全树预检**：遇到已存在文件、宿主符号链接或禁用/逃逸的镜像链接时，会在写第一个字节前列出冲突并失败，最多列出 20 条，超出只显示剩余数量；同时按文件逻辑大小做一次保守的剩余空间检查，空间不足会在写前失败。预检不是原子操作：扫描通过后外部进程新建冲突路径，仍可能在写入中途失败；预检之后的磁盘 I/O 或权限错误也可能留下已完成的部分目录树。新建文件写失败时删除半截新文件；`overwrite=True` 写失败时先写同目录临时文件、成功后才 `rename` 覆盖，因此原目标保留、临时文件删除；如果进程被 SIGKILL 硬杀，可能留下 `.qfs-tmp-*` 临时文件，需要手动清理。错误会给出路径、已写字节/总字节和清理结果；已完成的其他文件不会回滚，也没有 continue 或逐项失败清单。
- **格式化范围**：`ext4` 只支持 4096 字节块，不创建 journal / lost+found / metadata_csum；`format_fs` 格式化整个镜像，不处理分区表内部的分区。格式化会覆盖目标，已有文件系统/分区表/非零数据必须 `force=True`。
- **备份 superblock 是格式化快照**：每个块组的备份 superblock/GDT 只在格式化时写一次，之后的分配不会同步更新它们（与 `mke2fs` 的 `sparse_super` 语义一致）。因此对用过的镜像跑 `e2fsck -fn -b 32768` 会报 free blocks/inodes、目录数等计数差，这是预期行为，不是镜像损坏；`e2fsck -b` 的用途是“用备份定位文件系统再全量检查并修正”，不会丢数据。刚格式化的镜像用 `-b` 检查是干净的。
- **只清主分区表头**：格式化只清零最前面 4 KiB，覆盖 MBR/GPT 主头、FAT/NTFS boot 与 ext/EROFS superblock；磁盘末尾的 GPT 备份头与备份分区表项不会被清除。`qemu_fs.partitions()` 已看不到旧分区表，`blkid`/`file` 也认新文件系统，但 `gdisk`/`parted` 仍可能提示恢复旧分区表——恢复出来的分区会盖住新卷，请勿这样操作。整盘重分区请自行清除末尾 16.5 KiB。
- **`read_text()` 解码是严格的**：`encoding=` 接受任意 Python 编解码器（如 `gbk`），默认 UTF-8；非法字节抛 `UnicodeDecodeError`，不再静默替换成 `�`。
- **没有上下文管理器**：`with qemu_fs.open(...)` 目前不可用；文件句柄和写锁靠对象释放（CPython 引用计数/GC）。需要确定性释放时显式 `del img` 并 `gc.collect()`。
- **`create()` / `write_file()` 只接受 bytes-like**：传 `str` 会得到明确 error，请先 `encode()` 或用 `write_text()`。
- **NTFS 写能力**：`capabilities()` 的 read/write/create/mkdir/remove/rename/truncate/symlink/mtime/xattr/link 全部为 `true`，`chmod` 为 `false`（没有 POSIX mode）。写路径覆盖 MFT 记录、`$MFTMirr`、`$Bitmap`、数据/ADS runlist、驻留/非驻留 `$EA`、stub 的 `$REPARSE_POINT` 符号链接、硬链接与目录索引。限制：不支持 NTFS 格式化（`mkfs` 仅 ext4/FAT）；EFS 加密文件拒绝写入；不写 LZNT1 压缩流（覆盖压缩文件会转成未压缩文件，截断压缩流会报错并提示用 `write_file`）；每个文件只使用一条 MFT 记录——不支持 attribute list/扩展记录，属性超出 1024 字节 MFT 记录时（例如多个大体积非驻留 ADS/EA）报 `ntfs: record is too small to hold the attributes`；符号链接 reparse 数据为驻留形式，受记录容量限制；硬链接仅支持文件；runlist delta 编码使用 `i16`（单段跨度极大时报错）；写操作没有崩溃一致性（无 journal/事务）；不写所有权/安全描述符。目录索引增长：新建目录的常驻 `$INDEX_ROOT` 最多溢出一次到单个已分配的 INDX 块；已有 `$INDEX_ALLOCATION` 时，插入/删除/重命名在已分配 INDX 块内重建 depth-1 索引，超出容量返回 `directory index is full`，不会再分配新块。目录项全程按卷 `$UpCase` 表做 1:1 UTF-16 code unit 排序（与 Windows/ntfs-3g 一致，含非 BMP 字符）：常驻 `$INDEX_ROOT` 插入、首次 `$INDEX_ALLOCATION` 溢出、查找与重建；索引块大小取自 `$INDEX_ROOT`，64 KiB 簇卷上的 4 KiB 索引块使用按扇区计数的 INDX VCN；被镜像的 MFT 记录会同步更新 `$MFTMirr`。仅大小写变化的 rename 会更新存储名称；`$FILE_NAME` 的父目录/名称更新作用于主文件名。`$EA_INFORMATION`/`$EA` 支持最多 255 字节可打印 ASCII 名称、单值最多 65535 字节、合计 64 KiB EA 预算；同名属性大小写不敏感替换遵循 ntfs-3g 规则。Windows 绝对符号链接目标（如 `\??\C:\...`）按原样保存，但无法映射到镜像命名空间（相对目标与镜像内绝对目标可解析）。
- **replay 副本不含 backing 链**：只读镜像带外部 backing 时，自动副本可能找不到 backing 文件并报错；请先准备完整副本。
- **加密/差异盘**：qcow2 AES/LUKS 只识别报错；vdi/vpc/vhdx/qed 的 child 盘明确报错；qcow2 backing 最多 8 层且默认关闭。
- **vmdk** 只支持单文件（monolithicSparse、streamOptimized、flat）；`twoGbMaxExtent*` 不支持。

- **ext4** 要求 `metadata_csum`；加密/casefold 目录不支持；`meta_bg` 卷拒写。`truncate` 对 extent 文件按尾部释放数据块（合并物理 run 并清零最后部分块）、扩容只更新 `i_size` 形成稀疏区；inline 或非 extent 文件退回整文件重写（inline 文件上限 64 MiB）。`rename` 支持跨父目录的文件和目录（更新 `..` 与父目录 `nlink`，htree 目录降级为线性），带 POSIX 覆盖检查，拒绝把目录移入自身子树。`chmod`/`set_meta` 在 ext4 持久化 POSIX mode/mtime，NTFS 仅持久化 mtime 且 chmod 为空操作；FAT 拒绝 truncate/rename。
- **ext4 扩展属性（xattr）**：`listxattr` / `getxattr` / `setxattr` / `removexattr` 支持 `user.` / `trusted.` / `security.` / `system.` 命名空间，值按 4 字节对齐打包，放得下就写 inode body（`128 + i_extra_isize`），放不下自动分配/复用外置 xattr 块并按 `i_blocks` 记账，收缩回去时释放块。`system.data` 是 inline_data 的载体，只保留不暴露；`system.posix_acl_*` 与 `system.data` 共处一 inode 时不做特殊处理（原样读写）。写属性会顺带把 superblock 的 `ext_attr`（compat `0x8`）与 `extra_isize`（ro `0x40`）置位——这两个位缺失时 e2fsprogs 完全不看 inode body 里的属性，早期 `qemu_fs mkfs` 造的镜像就属于这种情况，写入时会自动补齐，主 superblock 与各块组备份一起刷新（备份 GDT 的计数仍是快照语义，`e2fsck -b` 报计数差属预期）。`i_extra_isize=0` 的旧 inode 没有 body 空间，属性一律落到外置块，哪怕只有一个字节也要占一个块。`i_blocks` 由 `recompute_i_blocks()` 统一重算（数据块 + extent 索引块 + 外置 xattr 块）：覆盖写、截断、属性收缩、删除都走同一条路径，不再用 ±8 累加。外置块的 `e_hash` 按 e2fsprogs 的 rotate-left 算法计算（名字 5 位、值按 32 位小端 16 位），`h_hash` 保持 0（块不共享，与 `debugfs` 一致）。
- **ext4 硬链接**：`link(src, dst)` 可新建，`i_links_count` 同步递增；多个目录项指向同一 inode 时 `stat().inode` 相同，`remove()` 只递减计数，最后一个链接消失才释放数据块。拒绝已存在的目标、目录（`hard links to directories are not supported`）与不存在的源。`Entry.nlink` 直接给出硬链接数（ext 读 `i_links_count`，NTFS 读 MFT 链接计数；FAT/EROFS/SquashFS 返回 `None`）。NTFS 同样具备这两项能力。FAT 上这两项都没有：`xattr: <kind> has no extended attributes (ext2/3/4, NTFS, APFS and SquashFS only)`、`link: hard links are not supported on <kind>`。
- **异常、字符串元数据与旧命名**：路径类失败使用标准 Python 异常（`FileNotFoundError`、`FileExistsError`、`IsADirectoryError`、`NotADirectoryError`），其余为 `RuntimeError`；`info()` 数值字段与 `Entry.mtime` 是字符串；`Entry.mode` 含类型位；`ls`/`list`、`remove`/`unlink`、`readlink`/`read_link` 三对名字并存；`Entry.inode` 只是低 32 位兼容视图，完整 inode 号看 `Entry.inode64`（CLI JSON 同名字段）。
- **发布物范围**：wheel 只有 `manylinux_2_34 x86_64`；sdist 不含 `tests/images/disk.qcow2` 等旧 fixture，`dual.img` 用例会 skip；本库不提供 `qemu-img check` 级别的完整性校验。
- 解析器对损坏镜像做边界检查（不 panic），但不提供 `qemu-img check` 级别的完整性校验；当前环境无 `qemu-img`，qcow2 写入靠独立解析器与 QEMU 源码语义对照验证。

## 许可

本项目整体按 **GPL-2.0-or-later** 分发（`LICENSE`），商用闭源集成前请先评估 GPL 义务。

- 从 QEMU 移植的文件保留原始许可证：qcow2/qcow/vmdk/vpc/bochs/cloop/dmg/parallels 为 MIT，vdi 为 GPL-2.0-or-later，qed/vhdx 为 LGPL-2.0-or-later；逐文件 SPDX 头与 `NOTICE` 列出来源和版权人。
- `src/fs/*`、`src/io.rs`、`src/partition.rs`、`src/py.rs`、`src/bin/*`、`python/qemu_fs/*` 为本项目原创，按 GPL-2.0-or-later 授权。
- ext4 块组位图初始化按磁盘格式独立实现（对照内核 `ext4_init_block_bitmap()` 语义），不是内核代码逐行移植。
- LGPL 部分的对应源码即本仓库。
