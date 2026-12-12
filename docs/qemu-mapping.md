# QEMU 源码 → Rust 模块 对照

参考树：`../qemu-src`（`git clone --depth 1 https://github.com/qemu/qemu`，master）。

## 镜像格式

| QEMU 源码 | Rust 模块 | 移植的内容 | 未移植 |
|---|---|---|---|
| `block/qcow2.c`、`qcow2-cluster.c`、`qcow2-snapshot.c`、`qcow2.h` | `src/format/qcow2.rs` | 头部 v2/v3、L1/L2 寻址、标准/扩展 L2 条目、zlib 压缩簇描述符（`csize_shift/csize_mask/cluster_offset_mask`）、backing 文件名、快照表与名称、header extensions | 写/COW/refcount、zstd、外部 data-file、AES/LUKS 解密 |
| `block/qcow.c` | `src/format/qcow1.rs` | v1 头（cluster_bits/l2_bits）、L1/L2、`coffset/csize` 压缩簇、backing 文件名 | 写、加密 |
| `block/vmdk.c` | `src/format/vmdk.rs` | SparseExtentHeader、grain directory（含 `VMDK4_GD_AT_END` 与 RGD）、GT/GTE 寻址、zero-grain、streamOptimized grain（LBA+size+zlib）、descriptor 解析 | 多 extent 分离文件、SEsparse、写 |
| `block/vdi.c` | `src/format/vdi.rs` | VdiHeader、bmap（`0xffffffff` 未分配）、block_size、dynamic/static、UUID | 写、差异盘 |
| `block/vpc.c` | `src/format/vpc.rs` | VHDFooter（512B）、dynamic header、BAT + bitmap 前缀、fixed/dynamic | 差异盘、CHS 回退、写 |
| `block/qed.c`、`qed-cluster.c`、`qed-table.c`、`qed.h` | `src/format/qed.rs` | QEDHeader、L1/L2 表、`offset==1` 零簇语义、table_size/cluster_size 推导 | backing、写 |
| `block/bochs.c` | `src/format/bochs.rs` | bochs_header（v1/v2 disk 字段偏移不同）、catalog、extent bitmap、`seek_to_sector` | 写 |
| `block/cloop.c` | `src/format/cloop.rs` | 128 字节文本头、be32 block_size/n_blocks、be64 偏移表、zlib 块 | 写 |
| `block/dmg.c` | `src/format/dmg.rs` | koly 尾块、plist XML 扫描、`mish` 块表、raw/zlib/zero/ignore 块 | bzip2/lzfse 块、ADC/DCLZ |
| `block/parallels.c`、`parallels.h`、`parallels-ext.c` | `src/format/parallels.rs` | ParallelsHeader（`WithoutFreeSpace`/`WithouFreSpacExt`）、BAT、tracks 簇寻址、data_off | ext 扩展头、写 |
| `block/vhdx.c`、`vhdx.h` | `src/format/vhdx.rs` | 文件标识、region table、metadata 表项（File Parameters / Virtual Disk Size / Logical Sector Size）、BAT 位域与块状态 | 日志重放、差异盘、部分存在块的 sector bitmap |
| `block/raw-format.c` | `src/io.rs`（`FileDevice`） | 直接映射、EOF 补零 | 写、resize |

## 探测优先级

`block.c:bdrv_probe` 按驱动 `bdrv_probe` 返回的置信度选择格式。本库的 `format::probe` 用同样的魔术字集合，顺序为：qcow2/qcow → vhdx → luks → vdi → vpc（头/尾） → dmg（尾） → vmdk（头/描述符） → qed → bochs → cloop → parallels → raw（兜底）。

## 关键布局对照

| 结构 | QEMU 定义 | Rust 常量/字段 |
|---|---|---|
| qcow2 头 | `QCowHeader`（`block/qcow2.h`） | `Qcow2::open` 中按 0/4/8/16/20/24/32/36/40/48/56/60/64/72… 偏移读取 |
| qcow2 压缩簇 | `qcow2_parse_compressed_l2_entry` | `Qcow2::decompress`：`nb_csectors=((e>>csize_shift)&csize_mask)+1`，`csize=nb_csectors*512-(coffset&511)` |
| qcow2 扩展 L2 | `docs/interop/qcow2.rst` "Extended L2 Entries" | 第一个 u64 为普通条目，第二个 u64 低 32 位分配位图、高 32 位零位图 |
| qcow2 特性位 | `QCOW2_INCOMPAT_*` | `INCOMPAT_NAMES` / `COMPAT_NAMES` / `AUTOCLEAR_NAMES` |
| qcow1 压缩簇 | `decompress_cluster` | `entry >> (63-cluster_bits)` 取 csize |
| VHD footer | `VHDFooter`（`block/vpc.c`） | `Vpc::open`：creator 0/features 8/version 12/data_offset 16/type 60/uuid 68 |
| VHD 动态头 | `VHDDynDiskHeader` | magic 0 / table_offset 16 / max_entries 28 / block_size 32 |
| QED 头 | `QEDHeader`（`block/qed.h`） | magic 0 / cluster_size 4 / table_size 8 / header_size 12 / features 16 / l1_off 40 / size 48 / backing 56 |
| VHDX region | `VHDXRegionTableHeader` | `REGION_SIGN` + 32 字节表项 |
| VHDX BAT | `VHDXBatEntry` | `state=(e>>20)&7`，`file_offset=(e&0xfffff)<<20` |
| bochs 头 | `struct bochs_header` | v1 disk@84，v2 disk@88 |
| parallels 头 | `ParallelsHeader`（`block/parallels.h`） | 16 字节 magic、tracks@28、bat@32、data_off@48 |
| DMG koly | `dmg.c` | plist offset `koly+0xd8`，length `koly+0xe0` |

## 本库额外的部分（QEMU 没有对应实现）

| 模块 | 说明 |
|---|---|
| `src/partition.rs` | MBR/GPT 解析，对齐 UEFI 规范与 Linux 分区类型 GUID |
| `src/fs/fat.rs` | FAT12/16/32 只读驱动（目录项、LFN、簇链） |
| `src/fs/ext.rs` | ext2/3/4 只读驱动（superblock、group desc、inode、extent 树、间接块） |

QEMU 侧只有 `block/vvfat.c`（FAT 的写时模拟，用于给 guest 暴露宿主机目录），不解析真实 FAT 卷；ext 系列则由 guest 内核负责，所以这两块按公开规范实现。


## 超出 QEMU 的部分

QEMU 的 `block/` 只负责镜像格式，分区与文件系统解析不在其中，本库额外实现了：

| 模块 | 参考 |
| --- | --- |
| `src/partition.rs` | UEFI GPT 规范、MBR 扩展分区链 |
| `src/fs/fat.rs` | Microsoft FAT12/16/32 规范 |
| `src/fs/ext.rs` | ext4 磁盘布局（extent 树、三级间接块） |
| `src/fs/ntfs.rs` | NTFS 卷结构：boot sector、MFT 记录与 USA fixup、属性/runlist、`$INDEX_ROOT` / `$INDEX_ALLOCATION` 目录索引、LZNT1 压缩流、ADS、reparse point |
| `src/fs/ext_write.rs` | ext4 写入：块/inode 位图、extent 分配、目录块、全部元数据 CRC32C 校验和（对照 e2fsprogs `lib/ext2fs/csum.c`） |
| `src/io.rs`（`CachedDevice`） | 64 KiB × 256 的 LRU 块缓存，写时按块失效 |

文件系统层的写路径不在 QEMU 的 `block/` 里（QEMU 不写 guest 文件系统），这里按 fsck/e2fsprogs/ntfs-3g 的行为实现，并用这些工具做交叉校验。
