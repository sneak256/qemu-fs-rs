# qemu-fs

把 QEMU 磁盘镜像（block 层）的各种格式解析逻辑移植成 **纯 Rust 库**，并附带 **Python 扩展**（PyO3）和命令行工具。不依赖 QEMU、qemu-img 或任何 C 库，可以直接在 Python 里打开 qcow2 / vmdk / vdi / vhd / vhdx 等镜像，浏览里面的分区和文件系统。

参考实现为 `qemu-src/`（`git clone --depth 1` 的 QEMU master），逐格式对照 `block/*.c` 移植，见 [docs/qemu-mapping.md](docs/qemu-mapping.md)。

## 特性

- **12 种镜像格式**：raw、qcow2(v2/v3，含压缩簇、扩展 L2、backing 链（`allow_backing=True` 显式开启）、快照元数据、可写：簇分配 + 引用计数 + COW)、qcow(v1)、vmdk(monolithicSparse / streamOptimized / flat)、vdi、vpc(VHD fixed/dynamic)、qed、bochs、cloop、dmg(UDIF)、parallels、vhdx
- **分区表**：MBR（含扩展分区链）、GPT（含类型名、分区名、GUID）
- **文件系统读**：FAT12/16/32、ext2/ext3/ext4（extent 树 + 三级间接块 + inline_data）、NTFS（MFT + runlist + 目录 B+ 树索引 + LZNT1 压缩流 + ADS + reparse point）、EROFS（flat/inline/chunk-based，compact/extended inode，LZ4 压缩 full/compact 索引、0padding 与无 0padding 镜像（含 legacy 超长 pcluster 截断），符号链接；LZMA/tail-packing/多设备镜像明确拒绝）
- **文件系统写**：FAT、ext4、NTFS 都能建文件、建目录、覆盖写、删除（NTFS 删除除外），可整目录 `import_tree` / `extract`，不需要 root、不需要 FUSE
- **自动探测**：与 QEMU `bdrv_probe` 相同的魔术字识别
- **Python 原生 API**：`open / probe / read / partitions / filesystem / ls / cat / walk`
- **CLI**：`qemu-fs info | probe | partitions | ls | cat | walk | fsinfo`
- 纯 Rust，单文件 `.so`/wheel，无运行时依赖

## 安装

```bash
# 从源码构建 wheel（需要 Rust 1.75+）
cd qemu-fs-rs
pip install maturin
maturin build --release -o dist
pip install dist/qemu_fs-0.9.3-cp38-abi3-manylinux_2_34_x86_64.whl

# 开发模式
maturin develop --release
```

## 快速开始

```python
import qemu_fs

# 自动识别格式
img = qemu_fs.open("disk.qcow2")
print(img.format, img.size)          # qcow2 42949672960
print(img.info()["details"])         # cluster_size / backing_file / snapshots ...

# 直接读虚拟磁盘上的字节
mbr = img.read(0, 512)               # 第一个扇区

# 分区表
for p in img.partitions():
    print(p.index, p.kind, p.start, p.length, p.label)

# 文件系统（自动挑第一个有文件系统的分区，找不到就用整盘）
fs = img.filesystem()                # 或 img.partitions()[0].filesystem()
print(fs.kind_name)                  # ext4 / fat32 / ntfs ...
for e in fs.ls("/etc"):
    print(e.name, e.size, e.is_dir)

print(fs.read_text("/etc/hostname"))
data = fs.read_file("/boot/vmlinuz")
tree = fs.walk("/", max_depth=2)

# 探测
print(qemu_fs.probe("unknown.img"))  # [{'format': 'qcow2', 'confidence': 100}]
```

`vmdk` 的分区/文件系统用法相同，因为每个镜像对象都实现了同一套 `BlockDevice` 接口：

```python
img = qemu_fs.open("vm.vmdk")
fs = img.filesystem(1)               # 指定第 1 个分区
print(fs.stat("/var/log/syslog").mtime)
```


### 0.4.2 写入路径修复

- ext4：遇到 `BLOCK_UNINIT` / `INODE_UNINIT` 块组时，按内核 `ext4_init_block_bitmap()` 现场重建位图（超级块 + GDT + 保留 GDT + 块位图 + inode 位图 + inode 表，尾部越界位全置 1），不再把元数据块当空闲块分配；`meta_bg` 卷直接拒写。
- ext4：`unlink` 先读 `i_links_count`，只有最后一个链接才释放数据块与 extent 树，硬链接不再提前释放共享块。
- ext4：覆盖写改为「先分配新链并写入数据 → 写 inode → 最后释放旧链」，磁盘满时旧文件保持完好。
- FAT：覆盖写同样改为先分配后释放，并把 LFN 判定放在卷标位检查之前（此前覆盖写找不到目录槽）。
- FAT12：子目录改为沿簇链读到 EOC（目录项 size 恒为 0，原实现只读 1 字节）。
- qcow2：`OFLAG_ZERO`（ZERO_PLAIN / ZERO_ALLOC）必须读零，不再回落到 backing 文件。

### 0.6.2 安全修复

- `extract` 不再信任宿主目标目录：每个目录和文件都用 `openat` + `O_NOFOLLOW` 创建/打开，遇到目标目录里预置的 symlink 直接报错，不再把文件写到链接指向的位置；目标目录本身是 symlink 也拒绝。
- `extract` 默认 `create_new`，已存在的普通文件不会被静默覆盖；需要替换时显式 `extract(dest, overwrite=True)`。镜像里的 symlink 默认拒绝；`allow_symlinks=True` 只接受相对、且按组件归一化后仍在目标根内的 target，绝对路径和 `..` 逃逸一律拒绝。
- qcow2 backing 默认不再自动打开。`qemu_fs.open(path, allow_backing=True)` / Rust `format::open_ext_opts(..., true)` / CLI `--allow-backing` 显式开启；开启后仍要求 backing 的 canonical path 位于镜像目录内，绝对路径、`../..` 和指向目录外的 symlink 都会被拒绝。默认关闭时读取未分配簇会报明确的 `backing loading disabled`，不会碰 backing 文件。

### 0.5.0（破坏性默认值变更）

- `FileDevice::open()` 默认只读；要写入必须 `FileDevice::open_with(path, true)` / Rust `format::open_ext(path, fmt, true)` / Python `qemu_fs.open(path, writable=True)`。显式写打开失败会直接报错，不再静默降级成只读。
- `Ext::open()` 不再自动回放日志；`open_with(OpenOptions { replay_journal, force })` 显式开启。回放失败直接返回错误（镜像可能已被部分修改），不再吞掉后返回只读盘。
- `Image.filesystem(replay=True)` 要求镜像以 `writable=True` 打开，否则报 `image opened read-only; pass writable=True`；CLI 的 `--replay-journal` / `--force-replay` 隐含可写。
- 回放前校验 jbd2 超级块与每个 descriptor/commit/revoke 块的 crc32c（按 tag 遍历，不会把数据块误当 commit 块）；校验失败默认拒绝，`force` 才继续。
- FAT：长名（200+ 字符）跨簇写入；目录扩展从结束标记处开始，避免写在 `0x00` 之后不可见；簇分配带游标，装满卷不再 O(n²)。
- 文件名统一在 `FsKind` 层校验：ext 按 255 字节，FAT/NTFS 按 255 个 UTF-16 code unit。

## 与内核源码的核对

解析与写路径均以 Debian bookworm 内核 `linux-6.1.176` 源码为准逐项核对，已据此修正：

- **ext4 inline_data 读取**：`fs/ext4/inline.c::ext4_read_inline_data()` —— 前 60 字节取自裸 `i_block`，超出部分是 `system.data` xattr；inode body 内的 `e_value_offs` 相对 `IFIRST(header)`（`raw_inode + 128 + i_extra_isize`），外部块相对块首，长度取 `e_value_size`。
- **ext4 inline → extent 转换**：`ext4_destroy_inline_data_nolock()` —— 删除 `system.data` xattr（值在 inode body 时重排条目与值区，在外部块时按 `h_refcount` 决定释放还是共享报错）、清 `i_block` 前 60 字节、置 `EXTENTS`、清 `INLINE_DATA`。转换后 `e2fsck -fn` 零报错。
- **ext4 脏卷判定**：`s_state` 的清卷位/错误位之外，`INCOMPAT_RECOVER (0x4)` 也强制视为需要日志回放，此类卷一律拒写。
- **FAT 长文件名**：`fs/fat/namei_vfat.c::vfat_build_slots()` —— LFN 槽逆序（最高序号在最低地址并置 0x40），仅在长度非 13 倍数时补一个 `0x0000` 再补 `0xFFFF`。
- **NTFS 索引**：`fs/ntfs3/index.c::indx_init()` —— INDX 头 `0x10` 是 VCN，`fixed-up` 偏移 `0x28`、槽数 `块/512+1`，`de_off` 8 字节对齐，`total = 块大小 - 0x18`；有 `$INDEX_ALLOCATION` 时根收缩成单个 `LAST|HAS_SUBNODES` 结束项。

## 写入

```python
import qemu_fs

fs = qemu_fs.open("disk.qcow2").filesystem()
print(fs.writable())            # True

fs.mkdir("/etc")
fs.write_text("/etc/hostname", "box\n")
fs.create("/boot.bin", b"\x00" * 100000)
fs.remove("/boot.bin")

fs.import_tree("./rootfs")      # 宿主目录 → 镜像，返回文件数
fs.extract("./out")             # 镜像 → 宿主目录（默认不覆盖、不跟随宿主 symlink、拒绝镜像 symlink）
fs.extract("./out", overwrite=True, allow_symlinks=True)  # 显式允许覆盖和安全的相对 symlink
```

不需要 root，也不需要 `/dev/fuse`：写入直接改块设备上的元数据（FAT 表与目录项、ext4 位图/extent/校验和、NTFS 的 MFT 记录与 `$Bitmap`），写完的镜像可以直接用 `fsck.fat` / `e2fsck` / `ntfsfix` 校验。


## API

| 对象 | 成员 | 说明 |
|---|---|---|
| 模块 | `open(path, format=None, *, writable=False, allow_backing=False)` | 返回 `Image`，`format="auto"` 为自动探测；qcow2 backing 需显式 `allow_backing=True` |
| | `probe(path)` | 返回候选格式及置信度 |
| | `supported_formats()` | 支持的格式名列表 |
| | `version()` / `__version__` | 版本 |
| `Image` | `.format` `.size` `.path` | 基本信息 |
| | `.info()` | 格式元数据 dict（含 `details`） |
| | `.read(offset, size)` | 读虚拟磁盘字节，越界补零 |
| | `.read_sector(n, count=1)` | 按 512 字节扇区读 |
| | `.partitions()` | `Partition` 列表 |
| | `.filesystem(partition=None)` | 打开文件系统 |
| | `.slice(offset, length)` | 子视图 |
| | `.read_all()` | 整体读取（≤1 GiB） |
| `Partition` | `.index` `.scheme` `.kind` `.label` `.start` `.length` `.bootable` `.uuid` | |
| | `.open()` `.filesystem()` | 作为独立设备打开 |
| `Filesystem` | `.kind_name` `.info()` `.ls(path)` `.list()` `.stat()` `.exists()` `.read_file()` `.read_text()` `.walk()` | |
| | `.streams(path)` `.read_stream(path, name)` `.read_link(path)` | NTFS 备用数据流 / 符号链接目标 |
| | `.writable()` | 能否原地写入（设备可写 + 卷状态允许） |
| | `.create(path, data=None)` `.mkdir(path)` `.write_file(path, bytes)` `.write_text(path, str)` | 创建与覆盖 |
| | `.remove(path)` / `.unlink(path)` | 删除（FAT/ext4；NTFS 删除会报错） |
| | `.import_tree(src_dir)` `.extract(dest_dir, *, overwrite=False, allow_symlinks=False)` | 宿主目录树 ↔ 镜像；默认不覆盖、不跟随 symlink、拒绝镜像 symlink |
| `Entry` | `.name` `.path` `.is_dir` `.is_symlink` `.size` `.mode` `.inode` `.mtime` `.link_target` `.to_dict()` | |

## 命令行

```bash
qemu-fs probe disk.qcow2
qemu-fs info disk.qcow2
qemu-fs info --allow-backing overlay.qcow2
qemu-fs partitions disk.img
qemu-fs ls disk.img:/etc
qemu-fs cat disk.img:/etc/hostname
qemu-fs walk disk.img:/ --depth 3
qemu-fs fsinfo disk.img
qemu-fs ls disk.img:/ --partition 2 --format qcow2
```

## 格式支持矩阵

| 格式 | 探测 | 元数据 | 读数据 | 压缩/特殊 | 说明 |
|---|---|---|---|---|---|
| raw | ✅ | — | ✅ | — | 直接映射 |
| qcow2 | ✅ | ✅ 版本/簇/特性/快照 | ✅ | zlib 压缩簇、扩展 L2、backing 链 | 外部 data-file、zstd、加密不支持 |
| qcow (v1) | ✅ | ✅ | ✅ | zlib 压缩簇 | |
| vmdk | ✅ | ✅ 描述符/flags | ✅ | streamOptimized 压缩 grain、zero-grain | 仅单文件，分离多 extent 不支持 |
| vdi | ✅ | ✅ | ✅ | dynamic/static | 差异盘不支持 |
| vpc (VHD) | ✅ | ✅ | ✅ | fixed/dynamic | 差异盘不支持 |
| vhdx | ✅ | ✅ | ✅ | 1 MiB / 32 MiB 块 | 差异盘、部分存在块按零返回 |
| qed | ✅ | ✅ | ✅ | zero cluster | 带 backing 不支持 |
| bochs | ✅ | ✅ | ✅ | growing + bitmap | |
| cloop | ✅ | ✅ | ✅ | zlib 块 | |
| dmg (UDIF) | ✅ | ✅ plist/blkx | ✅ | raw / zlib 块 | bzip2/lzfse 块不支持 |
| parallels | ✅ | ✅ | ✅ | v2/v3 头 | 差异盘不支持 |

分区/文件系统：MBR、GPT、FAT12/16/32、ext2/3/4、NTFS（LVM、exFAT、APFS 不在范围内）。

文件系统读写对照：

| 文件系统 | 读 | 建文件/目录 | 覆盖写 | 删除 | 备注 |
|---|---|---|---|---|---|
| FAT12/16/32 | ✅ | ✅ | ✅ | ✅ | 8.3 + LFN、FAT32 FSInfo 维护 |
| ext2/3/4 | ✅ | ✅ | ✅ | ✅ | 需 metadata_csum；extent 树写到 depth 5（每层 340 项，元数据块带校验和）；htree 索引目录写入时重建为线性目录；脏卷先做 jbd2 日志回放再写 |
| NTFS | ✅ | ✅ | ✅ | ❌ | 索引满时自动新建 INDX 块；删除需 B+ 树再平衡，未实现 |

## 架构

```
qemu-fs-rs/
├── src/
│   ├── io.rs            # BlockDevice trait、FileDevice、SubDevice、字节序工具
│   ├── format/          # 每个格式一个文件，逐个对照 QEMU block/*.c 移植
│   │   ├── qcow2.rs qcow1.rs vmdk.rs vdi.rs vpc.rs qed.rs
│   │   └── bochs.rs cloop.rs dmg.rs parallels.rs vhdx.rs mod.rs(probe/open)
│   ├── partition.rs     # MBR / GPT
│   ├── fs/              # fat.rs、ext.rs、mod.rs（自动探测 + 统一视图）
│   ├── py.rs            # PyO3 绑定
│   ├── bin/qemu-fs.rs   # CLI
│   └── lib.rs
├── tests/
│   ├── make_images.py   # 按规范生成 19 个测试镜像（含 mkfs.ext4 + debugfs 真实 ext4）
│   └── test_all.py      # 99 项端到端断言
├── examples/demo.py
└── docs/qemu-mapping.md # QEMU 源码 → Rust 模块对照
```

设计上每一层都是 `BlockDevice`，因此可以任意堆叠：`qcow2 → 分区 → ext4`、`vmdk → 分区 → FAT32`、`qcow2(overlay) → qcow2(base)`。

## 测试

```bash
python3 tests/make_images.py     # 生成测试镜像（ext4 用 mkfs.ext4 + debugfs；NTFS 需 mkntfs/ntfscp，缺失则跳过）
python3 tests/test_all.py        # 283 passed, 0 failed
```

测试覆盖：所有格式的数据读取（含压缩簇、扩展 L2、backing 链）、元数据字段、MBR/GPT 分区识别、FAT32 / ext4 / NTFS 的文件读取（含 70 KB 跨 extent 文件、300 KB 跨多段 runlist 文件、超过 `$INDEX_ROOT` 容量的 80 项目录索引）、三种文件系统的写入往返（建文件/目录、长文件名、512 KB 非驻留文件、覆盖、删除）、ext4 `inline_data` 读取与转普通 extent、400 项大目录、htree 索引目录、强碎片文件（140 KB/200 段）与脏卷日志回放的写入、NTFS 压缩流（存储型与真实 LZNT1 块）读取与 ADS 读取、错误路径。

写路径另外用外部工具做交叉验证：`fsck.fat -n`、`e2fsck -fn`、`ntfsls` / `ntfscat` / `ntfsfix` 均无报错。

## 已知限制

- **写入范围**：只写文件系统层，不实现镜像创建、快照切换、qcow2 refcount 维护（写 qcow2 内部文件系统时，镜像格式层只做线性映射）。
- **`extract` 按不可信输入处理目录项名和宿主目标**：镜像里的名字可能是 `..` 或带 `/`，这类条目会被拒绝；宿主目标目录里预置的 symlink 用 `O_NOFOLLOW` 拒绝，默认不覆盖已有文件，镜像 symlink 默认拒绝。`allow_symlinks=True` 仍要求 target 归一化后位于目标根内。
- **不提供挂载**：没有 `/dev/fuse` 特权就无法挂载成目录，改用 `extract` / `import_tree` 在宿主目录与镜像之间搬文件。
- **ext4 写入**：要求 `metadata_csum`（没有它的 `gdt_csum` 卷拒绝写）。extent 树按任意层构造（每层 340 项，直到根 4 个槽位够用，最多 depth 5；叶子与索引块尾都带 crc32c 校验、i_blocks 计入元数据块、重写时回收旧索引块），实测单目录 700 个文件、200 段的 140 KB 碎片文件均通过 `e2fsck`。`htree` 索引目录（`INDEX_FL`）写入时整目录按条目重排成线性目录并清掉索引标志（不维护 dx 哈希树），读出内容不变、`e2fsck` 干净。**日志回放已实现**：`s_state` 非 clean 或带 `INCOMPAT_RECOVER` 时，打开镜像会先按 `fs/jbd2/recovery.c` 做两遍扫描（先找出最后一个带 commit 的事务，再回放描述符块里的数据块），遵守 revoke 记录与 escaped 块（首 4 字节被替换成 0 的块要还原成 magic），支持 tag v1/v2/v3 三种格式与 64 位块号；回放后清空 journal（`s_start=0`、序列号前移、重算 jbd2 超级块 crc32c）、置 `s_state` clean 并清掉 `INCOMPAT_RECOVER`。校验和只做结构校验不拒收，避免误判内核写入的 v2/v3 日志。
- **NTFS 写入**：可以建文件/目录、覆盖写、在索引根满时新建 `$INDEX_ALLOCATION` 块；**不支持删除**（需要 B+ 树再平衡），也不写压缩/EFS/reparse 属性。
- **加密镜像**：qcow2 的 AES/LUKS 只识别并报错，不做解密。
- **差异盘**：vdi/vpc/vhdx/qed 的 child 盘需要父盘链，目前明确报错；qcow2 的 backing 链已支持（最多 8 层），但默认不打开，需要 `allow_backing=True`，且每个 backing 必须位于其镜像目录内。
- **vmdk**：只支持单文件（monolithicSparse、streamOptimized、flat），`twoGbMaxExtent*` 等分离型不支持。
- **文件系统**：ext4 的加密目录（`casefold`/`encrypt`）不支持；exFAT、HFS+、APFS 未实现。
- **NTFS 读**：MFT 记录（含 update-sequence fixup）、常驻/非驻留属性、runlist（多段碎片、稀疏段）、`$INDEX_ROOT` / `$INDEX_ALLOCATION` 目录索引、大小写不敏感查找、LZNT1 压缩流、命名数据流（ADS）、reparse point（符号链接/junction）。LZNT1 解码器按 `fs/ntfs3/lznt.c` 的 `decompress_chunk()` 实现（长度/偏移的 12 位按位置相关的 `s_max_off[]` 索引切分，不是固定 4/12），已用真实压缩块（1071 B 压 3000 B）验证。**EFS 加密流不解密**（需要用户私钥），会明确报错。
- 解析器对损坏镜像做边界检查（不 panic），但不像 QEMU 那样提供 `qemu-img check` 级别的完整性校验。

## 许可

QEMU 的 block 层代码为 GPL-2.0-or-later，本项目的格式解析逻辑是其 Rust 移植，因此同样以 **GPL-2.0-or-later** 发布。

## 许可证

本项目整体按 **GPL-2.0-or-later** 分发（`LICENSE`）。

- 从 QEMU 移植的文件保留其原始许可证：qcow2/qcow/vmdk/vpc/bochs/cloop/dmg/parallels 为 MIT，vdi 为 GPL-2.0-or-later，qed/vhdx 为 LGPL-2.0-or-later；逐文件 SPDX 头 + `NOTICE` 列出来源与版权人。
- `src/fs/*`、`src/io.rs`、`src/partition.rs`、`src/py.rs`、`src/bin/*` 为本项目原创，按 GPL-2.0-or-later 授权。
- ext4 块组位图初始化是按磁盘格式独立实现的（对照内核 `ext4_init_block_bitmap()` 的语义），不是内核代码的逐行移植。
- LGPL 部分的对应源码即本仓库。

### 0.5.1

- 修 `verify_journal_checksums()` 里 jbd2 超级块校验和清零位置：`s_checksum` 在 `0xFC..0x100`，之前误清零 1020..1024，导致合法 `csum_v3` 日志被全部判死（只能 `force` 回放）。
- 日志校验和类型只接受 0（无）与 1（crc32c）；其他类型在 `replay_journal()` 写盘前直接拒绝，不再被当作 crc32c 静默接受；`finish_recovery()` 也只对类型 1 重写校验和。
- 新增 `t_ext4_journal_valid_csum`：用真实 `csum_v3` 日志（超级块/descriptor/commit 校验和齐全）验证 `replay=True` 成功且数据落地；篡改 descriptor 一个字节后默认拒绝、`force=True` 可通过。

### 0.5.2

- `replay_journal()` 的 `csum_type` 检查移到 `start == 0` 早返回之前：`force=True` 遇到未知类型（如 3）时直接报错，不再进 `finish_recovery()` 改镜像。
- 重写 `t_ext4_journal_valid_csum` 的 fixture：单个 tag 指向 `/world.txt`、`flags = SAME_UUID|LAST_TAG`，数据在块 2、commit 在块 3；`/world.txt` 初始为 15 个 `X`，回放后必须是 `VALID-CSUM-REPL`（0.5.1 的用例没设 LAST_TAG，回放块数为 0，断言的是文件初始值，属假阳性）。校验和类型门禁补 `force=True` + `start=0` 断言：必须报 unsupported，且镜像 sha256 不变。

### 0.5.3

- 新增 `journal_csum_mode()`：`s_checksum_type` 与 `feature_incompat` 的 csum_v2/csum_v3 位必须一致，否则拒绝——`type 0` 但 feature 带 csum（原来会直接 `return Ok()` 跳过全部块级校验）、`type 1` 但两个 feature 位都没置、v2 与 v3 同时置位，三种组合都报错。`verify_journal_checksums()` 与 `replay_journal()`（含 `start == 0` 早返回与 `force=True` 路径）共用这套判定。
- `t_ext4_journal_csum_gate` 补两条：`type 0 + csum_v3 + 坏 descriptor csum` 默认拒绝且镜像 sha256 不变；`type 1 + feature 清空` 同样拒绝。

### 0.5.4

- 打包卫生：`_csum_journal_image()` 的临时输入改到系统临时目录并在写盘后删除，不再落进 `tests/images/`；已从 Git 索引移除 `tests/images/_jc_hello.txt`、`_jc_world.txt`，`.gitignore` 加 `/tests/images/_jc_*.txt`。单跑 `t_ext4_journal_valid_csum` 不会再把工作区弄脏，sdist 不再包含这两个文件。无运行时变化。

### 0.6.0

- 日志校验补到 tag 级：按 `jbd2_block_tag_csum_verify()` 复算 `crc32c(seed, seq)` 再叠整个数据块，`csum_v3` 比较 32 位、`csum_v2` 只比较低 16 位。数据块被改但 descriptor 块尾 csum 仍然正确时，现在会报 `journal data block N checksum mismatch in transaction S`，`force=True` 仍可覆盖。
- 测试：fixture 的 tag csum 改为内核公式（原来是对 tag 字节算的，只够骗过自己的校验器）；新增“只翻数据块一个字节、descriptor 不动 → 拒绝且镜像 sha256 不变”；新增 `csum_v2`（12 字节 tag、低 16 位）回放用例。
- `_csum_journal_image()` 的临时文件改用 `tempfile.TemporaryDirectory()`，写临时文件失败也不会漏目录。

### 0.6.1

- 修 panic：`s_maxlen` 来自日志超级块、块数来自 `i_size`，两者不一致时 `jb(blk)` 会切片越界。现在读完 jsb 校验 `i_size` 是块大小整数倍、`s_maxlen <= 块数`、`s_first` 在范围内、`s_start`（非 0 时）在范围内；所有日志块读取改走 `jb_at()`，越界返回 `journal block N outside journal inode` 错误。`replay=True` 与 `force=True` 都走同一套检查，不再 panic。
- `csum_v2` 的用例改成双 tag（14 字节步长：12 字节 tag + 2 字节增量），确认第二个 tag 从 +14 开始，而不是被单 tag fixture 掩盖步长错误。
- 测试辅助函数按日志 inode 的块表写块，不再假设日志区物理连续。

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

- EROFS now decodes LZ4-compressed files and directories for both `COMPRESSED_FULL` (layout 1) and `COMPRESSED_COMPACT` (layout 3) inodes. Compact indexes support the initial 4-byte region, `COMPACTED_2B` 16-entry bit packs and the trailing 4-byte entries; full layout uses the 8-byte per-lcluster indexes.
- The LZ4 block decoder is implemented in-crate (no new dependency) and decodes only the requested decompressed extent, so `LZ4_0PADDING` leading zero padding is skipped and trailing bytes cannot be mistaken for another token. Plain (`SHIFTED` / `INTERLACED`) tail pclusters are handled as well.
- Compressed pclusters are validated (index type, cluster range, block address and image bounds) before the output buffer is allocated; malformed compressed inodes therefore report a format error instead of first trying to materialize `i_size`.
- Verified against a real vivo OTA: every file in `odm.img` (11 files, including the 1,239,811-byte `precompiled_sepolicy`) and `product.img` (175 files, 397 MB) matches `fsck.erofs` byte for byte. New fixtures cover compact and legacy-full LZ4 images, including a 9,000-byte compressed file whose final PLAIN entry sits exactly at EOF.
- Still rejected explicitly: LZMA/other algorithms, big pclusters (`COMPR_CFGS`), tail-packing (`INLINE_PCLUSTER`), fragments/dedupe and multi-device images. `read_file()` still materializes the whole file and has no configurable size cap.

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
