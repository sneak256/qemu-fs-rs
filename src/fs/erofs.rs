// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only EROFS (Enhanced ROM File System) support.
//!
//! Follows `fs/erofs/erofs_fs.h` (Linux 6.1): a 128-byte superblock at offset
//! 1024, 32-byte compact or 64-byte extended inodes in the metadata area,
//! flat (plain or tail-inline), chunk-based and LZ4-compressed (full/compact
//! index) data layouts.  Multi-device images are rejected instead of being
//! misread.

use crate::io::*;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

const EROFS_MAGIC: u32 = 0xE0F5_E1E2;
const SUPER_OFFSET: u64 = 1024;
const SUPER_SIZE: usize = 128;

const FEATURE_COMPAT_SB_CHKSUM: u32 = 0x1;
const FEATURE_INCOMPAT_LZ4_0PADDING: u32 = 0x1;
const FEATURE_INCOMPAT_COMPR_CFGS: u32 = 0x2;
const FEATURE_INCOMPAT_CHUNKED_FILE: u32 = 0x4;
const FEATURE_INCOMPAT_DEVICE_TABLE: u32 = 0x8;
const FEATURE_INCOMPAT_ZTAILPACKING: u32 = 0x10;
const FEATURE_INCOMPAT_FRAGMENTS: u32 = 0x20;
const FEATURE_INCOMPAT_DEDUPE: u32 = 0x20;
/// EROFS_ALL_FEATURE_INCOMPAT from fs/erofs/erofs_fs.h.
const FEATURE_INCOMPAT_ALL: u32 = FEATURE_INCOMPAT_LZ4_0PADDING
    | FEATURE_INCOMPAT_COMPR_CFGS
    | FEATURE_INCOMPAT_CHUNKED_FILE
    | FEATURE_INCOMPAT_DEVICE_TABLE
    | FEATURE_INCOMPAT_ZTAILPACKING
    | FEATURE_INCOMPAT_FRAGMENTS
    | FEATURE_INCOMPAT_DEDUPE;

const INODE_FLAT_PLAIN: u32 = 0;
const INODE_COMPRESSED_FULL: u32 = 1;
const INODE_FLAT_INLINE: u32 = 2;
const INODE_COMPRESSED_COMPACT: u32 = 3;
const INODE_CHUNK_BASED: u32 = 4;

const Z_ADVISE_COMPACTED_2B: u16 = 0x1;
const Z_ADVISE_BIG_PCLUSTER_1: u16 = 0x2;
const Z_ADVISE_BIG_PCLUSTER_2: u16 = 0x4;
const Z_ADVISE_INLINE_PCLUSTER: u16 = 0x8;
const Z_ADVISE_INTERLACED_PCLUSTER: u16 = 0x10;
const Z_ADVISE_FRAGMENT_PCLUSTER: u16 = 0x20;
const Z_LI_D0_CBLKCNT: u16 = 0x0800;
const Z_LI_PARTIAL_REF: u16 = 0x8000;
const Z_LCLUSTER_TYPE_PLAIN: u8 = 0;
const Z_LCLUSTER_TYPE_NONHEAD: u8 = 2;
const Z_LCLUSTER_TYPE_HEAD2: u8 = 3;
const Z_COMPRESSION_LZ4: u8 = 0;

const NULL_ADDR: u32 = 0xFFFF_FFFF;
const CHUNK_FORMAT_BLKBITS_MASK: u16 = 0x1F;
const CHUNK_FORMAT_INDEXES: u16 = 0x20;

const S_IFMT: u16 = 0o170000;
const S_IFDIR: u16 = 0o040000;
const S_IFREG: u16 = 0o100000;
const S_IFLNK: u16 = 0o120000;

#[derive(Clone, Copy)]
struct ZEntry {
    typ: u8,
    clusterofs: u16,
    pblk: u32,
}

#[derive(Clone, Copy)]
struct ZExtent {
    start: u64,
    end: u64,
    pblk: u32,
    typ: u8,
    clusterofs: u16,
}

#[derive(Clone)]
pub struct ErofsEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub mode: u16,
    /// 32-bit view only; use the internal 64-bit nid for lookup.  Entries
    /// whose nids differ by 2^32 can share this value.
    pub inode: u32,
    pub mtime: u64,
    pub link_target: Option<String>,
    /// Full 64-bit node id; `inode` above is only the public 32-bit view.
    pub(crate) nid: u64,
    pub(crate) uid: u32,
    pub(crate) gid: u32,
    pub(crate) mtime_nsec: u32,
}

struct Inode {
    nid: u64,
    mode: u16,
    size: u64,
    layout: u32,
    xattr_isize: usize,
    inode_isize: usize,
    inode_off: u64,
    raw_blkaddr: u32,
    chunkformat: u16,
    chunkbits: u32,
    mtime: u64,
    uid: u32,
    gid: u32,
    mtime_nsec: u32,
    z_advise: u16,
    z_algorithm: [u8; 2],
    z_clusterbits: u32,
    z_index_off: u64,
    /// Compact index (layout 3) vs. full 8-byte index (layout 1).
    z_compact: bool,
}

pub struct Erofs {
    pub(crate) dev: Arc<dyn BlockDevice>,
    pub block_size: u32,
    pub blocks: AtomicU32,
    pub meta_blkaddr: AtomicU32,
    pub root_nid: AtomicU64,
    pub build_time: AtomicU64,
    pub build_time_nsec: AtomicU32,
    pub volume_name: String,
    pub uuid: [u8; 16],
    pub feature_incompat: AtomicU32,
    pub feature_compat: AtomicU32,
    pub(crate) zero_padding: AtomicBool,
}

impl Erofs {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Erofs> {
        let sb = read_vec(&*dev, SUPER_OFFSET, SUPER_SIZE)?;
        let magic = rd_le32(&sb, 0);
        if magic != EROFS_MAGIC {
            return Err(Error::new(format!(
                "erofs: bad superblock magic {magic:08x} at 1024"
            )));
        }
        let blkszbits = sb[0x0c];
        if !(9..=16).contains(&blkszbits) {
            return Err(Error::new(format!("erofs: unsupported blkszbits {blkszbits}")));
        }
        if sb[0x5a] != 0 {
            return Err(Error::new(format!(
                "erofs: unsupported dirblkbits {}",
                sb[0x5a]
            )));
        }
        let block_size = 1u32 << blkszbits;
        let feature_compat = rd_le32(&sb, 0x08);
        let feature_incompat = rd_le32(&sb, 0x50);
        if feature_compat & FEATURE_COMPAT_SB_CHKSUM != 0 {
            // erofs_superblock_csum_verify(): crc32c(~0) over the rest of the
            // block that holds the superblock, with s_checksum zeroed.
            let len = if block_size as usize > SUPER_OFFSET as usize {
                block_size as usize - SUPER_OFFSET as usize
            } else {
                block_size as usize
            };
            let mut buf = read_vec(&*dev, SUPER_OFFSET, len)?;
            let stored = rd_le32(&buf, 0x04);
            buf[0x04..0x08].fill(0);
            let got = crate::fs::ext_write::crc32c(!0u32, &buf);
            if got != stored {
                return Err(Error::new(format!(
                    "erofs: superblock checksum mismatch (stored {stored:08x}, computed {got:08x})"
                )));
            }
        }
        if feature_incompat & !FEATURE_INCOMPAT_ALL != 0 {
            return Err(Error::new(format!(
                "erofs: unknown feature_incompat bits set ({feature_incompat:#x}); \
                 known mask is {FEATURE_INCOMPAT_ALL:#x}"
            )));
        }
        // Big pcluster (COMPR_CFGS), tail-packing and fragments still have
        // unsupported pieces; the plain LZ4 (0padding) case is handled below.
        let unsupported = feature_incompat
            & (FEATURE_INCOMPAT_COMPR_CFGS
                | FEATURE_INCOMPAT_DEVICE_TABLE
                | FEATURE_INCOMPAT_ZTAILPACKING
                | FEATURE_INCOMPAT_FRAGMENTS
                | FEATURE_INCOMPAT_DEDUPE);
        if unsupported != 0 {
            return Err(Error::new(format!(
                "erofs: unsupported feature_incompat {feature_incompat:#x}"
            )));
        }
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&sb[0x30..0x40]);
        Ok(Erofs {
            dev,
            block_size,
            blocks: AtomicU32::new(rd_le32(&sb, 0x24)),
            meta_blkaddr: AtomicU32::new(rd_le32(&sb, 0x28)),
            root_nid: AtomicU64::new(rd_le16(&sb, 0x0e) as u64),
            build_time: AtomicU64::new(rd_le64(&sb, 0x18)),
            build_time_nsec: AtomicU32::new(rd_le32(&sb, 0x20)),
            volume_name: String::from_utf8_lossy(cstr(&sb[0x40..0x50])).into_owned(),
            uuid,
            feature_incompat: AtomicU32::new(feature_incompat),
            feature_compat: AtomicU32::new(feature_compat),
            zero_padding: AtomicBool::new(feature_incompat & FEATURE_INCOMPAT_LZ4_0PADDING != 0),
        })
    }

    fn block(&self) -> u64 {
        self.block_size as u64
    }

    fn read_inode(&self, nid: u64) -> Result<Inode> {
        // erofs_iloc(): meta_blkaddr block + nid * sizeof(compact inode)
        let meta_off = (self.meta_blkaddr.load(Ordering::Relaxed) as u64)
            .checked_mul(self.block())
            .ok_or_else(|| Error::new(format!("erofs: nid {nid} overflows the metadata area")))?;
        let off = meta_off
            .checked_add(
                nid.checked_mul(32)
                    .ok_or_else(|| Error::new(format!("erofs: nid {nid} overflows the metadata area")))?,
            )
            .ok_or_else(|| Error::new(format!("erofs: nid {nid} overflows the metadata area")))?;
        let mut hdr = [0u8; 2];
        self.dev.read_at(&mut hdr, off)?;
        let format = u16::from_le_bytes(hdr);
        if format & !0x1f != 0 {
            return Err(Error::new(format!(
                "erofs: unsupported i_format {format:#x} for nid {nid}"
            )));
        }
        let version = format & 0x1;
        let layout = ((format >> 1) & 0x7) as u32;
        if layout > INODE_CHUNK_BASED {
            return Err(Error::new(format!(
                "erofs: unsupported data layout {layout} for nid {nid}"
            )));
        }
        let inode_isize = if version == 0 { 32 } else { 64 };
        let raw = read_vec(&*self.dev, off, inode_isize)?;
        let xattr_icount = rd_le16(&raw, 0x02) as usize;
        let xattr_isize = if xattr_icount == 0 {
            0
        } else {
            // erofs_xattr_ibody_size(): header 12 + (n - 1) * 4
            12 + 4 * (xattr_icount - 1)
        };
        let mode = rd_le16(&raw, 0x04);
        let (size, mtime, mtime_nsec) = if version == 0 {
            // erofs_read_inode(): compact inodes inherit the build time.
            (
                rd_le32(&raw, 0x08) as u64,
                self.build_time.load(Ordering::Relaxed),
                0,
            )
        } else {
            (rd_le64(&raw, 0x08), rd_le64(&raw, 0x20), rd_le32(&raw, 0x28))
        };
        let (uid, gid) = if version == 0 {
            (rd_le16(&raw, 0x18) as u32, rd_le16(&raw, 0x1a) as u32)
        } else {
            (rd_le32(&raw, 0x18), rd_le32(&raw, 0x1c))
        };
        let dev_size = self.dev.size();
        // Chunk-based and compressed files may be logically larger than the
        // image: EROFS_NULL_ADDR chunks are holes and compressed pclusters are
        // addressed by their own index.  Only flat layouts must fit.
        if layout != INODE_CHUNK_BASED
            && layout != INODE_COMPRESSED_FULL
            && layout != INODE_COMPRESSED_COMPACT
            && size > dev_size
        {
            return Err(Error::new(format!(
                "erofs: nid {nid} size {size} exceeds device size {dev_size}"
            )));
        }
        let mut z_advise = 0u16;
        let mut z_algorithm = [0u8; 2];
        let mut z_clusterbits = self.block_size.trailing_zeros();
        let mut z_index_off = 0u64;
        let z_compact = layout == INODE_COMPRESSED_COMPACT;
        if layout == INODE_COMPRESSED_FULL || z_compact {
            // struct z_erofs_map_header sits at ALIGN(inode_end, 8).
            let map_off = off
                .checked_add(inode_isize as u64)
                .and_then(|v| v.checked_add(xattr_isize as u64))
                .and_then(|v| v.checked_add(7))
                .map(|v| v & !7u64)
                .ok_or_else(|| Error::new(format!("erofs: nid {nid} map header offset overflows")))?;
            let hdr = read_vec(&*self.dev, map_off, 8)?;
            z_advise = rd_le16(&hdr, 4);
            z_algorithm[0] = hdr[6] & 0x0f;
            z_algorithm[1] = hdr[6] >> 4;
            let h_clusterbits = hdr[7];
            if h_clusterbits & 0x80 != 0 {
                return Err(Error::new(format!(
                    "erofs: nid {nid} is stored in the packed fragment inode; not supported"
                )));
            }
            z_clusterbits = self
                .block_size
                .trailing_zeros()
                .checked_add((h_clusterbits & 0x7) as u32)
                .ok_or_else(|| Error::new(format!("erofs: nid {nid} cluster bits overflow")))?;
            if z_compact && z_clusterbits > 14 {
                return Err(Error::new(format!(
                    "erofs: nid {nid} compact index uses {z_clusterbits}-bit clusters"
                )));
            }
            // unpack_compacted_index() only accepts 2-byte packs with 4 KiB
            // clusters; anything else would be parsed as the wrong layout.
            if z_compact && z_clusterbits != 12 && z_advise & Z_ADVISE_COMPACTED_2B != 0 {
                return Err(Error::new(format!(
                    "erofs: nid {nid} uses 2-byte compact indexes with {z_clusterbits}-bit \
                     clusters; only 4 KiB clusters are supported"
                )));
            }
            if z_clusterbits > 16 {
                return Err(Error::new(format!(
                    "erofs: nid {nid} uses unsupported {z_clusterbits}-bit clusters"
                )));
            }
            if z_algorithm[0] > 3 || z_algorithm[1] > 3 {
                return Err(Error::new(format!(
                    "erofs: nid {nid} uses unknown compression algorithm {:?}",
                    z_algorithm
                )));
            }
            if z_advise
                & (Z_ADVISE_INLINE_PCLUSTER
                    | Z_ADVISE_FRAGMENT_PCLUSTER
                    | Z_ADVISE_BIG_PCLUSTER_1
                    | Z_ADVISE_BIG_PCLUSTER_2)
                != 0
            {
                return Err(Error::new(format!(
                    "erofs: nid {nid} uses tail-packing/fragments/big-pcluster; not supported"
                )));
            }
            // Full: ALIGN(end,8) header + 8-byte reserved gap, then 8-byte
            // indexes.  Compact: header immediately followed by the packed
            // index stream.
            z_index_off = if z_compact {
                map_off.checked_add(8).ok_or_else(|| {
                    Error::new(format!("erofs: nid {nid} compact index offset overflows"))
                })?
            } else {
                map_off.checked_add(16).ok_or_else(|| {
                    Error::new(format!("erofs: nid {nid} full index offset overflows"))
                })?
            };
        }
        let raw_blkaddr = rd_le32(&raw, 0x10);
        let chunkformat = rd_le16(&raw, 0x10);
        let chunkbits = if layout == INODE_CHUNK_BASED {
            if chunkformat & !(CHUNK_FORMAT_BLKBITS_MASK | CHUNK_FORMAT_INDEXES) != 0 {
                return Err(Error::new(format!(
                    "erofs: unsupported chunk format {chunkformat:#x} for nid {nid}"
                )));
            }
            self.block_size.trailing_zeros()
                + (chunkformat & CHUNK_FORMAT_BLKBITS_MASK) as u32
        } else {
            0
        };
        Ok(Inode {
            nid,
            mode,
            size,
            layout,
            xattr_isize,
            inode_isize,
            inode_off: off,
            raw_blkaddr,
            chunkformat,
            chunkbits,
            mtime,
            uid,
            gid,
            mtime_nsec,
            z_advise,
            z_algorithm,
            z_clusterbits,
            z_index_off,
            z_compact,
        })
    }

    fn kind_of(ino: &Inode) -> &'static str {
        match ino.mode & S_IFMT {
            S_IFDIR => "dir",
            S_IFREG => "file",
            S_IFLNK => "symlink",
            _ => "other",
        }
    }

    fn inline_off(&self, ino: &Inode) -> Result<u64> {
        ino.inode_off
            .checked_add(ino.inode_isize as u64)
            .and_then(|v| v.checked_add(ino.xattr_isize as u64))
            .ok_or_else(|| Error::new(format!("erofs: nid {} inline offset overflows", ino.nid)))
    }

    fn alloc_zeroed(&self, len: usize, nid: u64) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        out.try_reserve_exact(len).map_err(|_| {
            Error::new(format!(
                "erofs: cannot allocate {len} bytes for nid {nid}"
            ))
        })?;
        out.resize(len, 0);
        Ok(out)
    }

    fn chunk_blkaddr(
        &self,
        table_off: u64,
        unit: u64,
        chunk: u64,
        nid: u64,
    ) -> Result<u32> {
        let off = table_off
            .checked_add(unit.checked_mul(chunk).ok_or_else(|| {
                Error::new(format!("erofs: nid {nid} chunk index offset overflows"))
            })?)
            .ok_or_else(|| {
                Error::new(format!("erofs: nid {nid} chunk index offset overflows"))
            })?;
        let ent = read_vec(&*self.dev, off, unit as usize)?;
        if unit == 8 {
            let device_id = rd_le16(&ent, 2);
            if device_id != 0 {
                return Err(Error::new(format!(
                    "erofs: nid {nid} chunk {chunk} uses device {device_id}; multi-device erofs is not supported"
                )));
            }
        }
        Ok(if unit == 8 { rd_le32(&ent, 4) } else { rd_le32(&ent, 0) })
    }

    /// Position of a compact-index entry.  Mirrors
    /// `compacted_load_cluster_from_disk()`: an initial 4-byte region, then
    /// 2-byte entries (with COMPACTED_2B), then 4-byte entries.
    fn z_compact_pos(
        &self,
        ino: &Inode,
        lcn: u64,
        totalidx: u64,
    ) -> Result<(u64, u32)> {
        let ebase = ino.z_index_off;
        let mut c4 = (32 - (ebase % 32) as u32) / 4;
        if c4 == 8 {
            c4 = 0;
        }
        let c4 = c4 as u64;
        let c2 = if ino.z_advise & Z_ADVISE_COMPACTED_2B != 0 && c4 < totalidx {
            ((totalidx - c4) / 16) * 16
        } else {
            0
        };
        if lcn < c4 {
            return Ok((
                ebase
                    .checked_add(lcn.checked_mul(4).ok_or_else(|| {
                        Error::new(format!("erofs: nid {} compact index overflows", ino.nid))
                    })?)
                    .ok_or_else(|| {
                        Error::new(format!("erofs: nid {} compact index overflows", ino.nid))
                    })?,
                2,
            ));
        }
        let l = lcn - c4;
        let base4 = ebase
            .checked_add(c4.checked_mul(4).ok_or_else(|| {
                Error::new(format!("erofs: nid {} compact index overflows", ino.nid))
            })?)
            .ok_or_else(|| {
                Error::new(format!("erofs: nid {} compact index overflows", ino.nid))
            })?;
        if l < c2 {
            let off = base4
                .checked_add(l.checked_mul(2).ok_or_else(|| {
                    Error::new(format!("erofs: nid {} compact index overflows", ino.nid))
                })?)
                .ok_or_else(|| {
                    Error::new(format!("erofs: nid {} compact index overflows", ino.nid))
                })?;
            return Ok((off, 1));
        }
        let off = base4
            .checked_add(c2.checked_mul(2).ok_or_else(|| {
                Error::new(format!("erofs: nid {} compact index overflows", ino.nid))
            })?)
            .and_then(|v| {
                l.checked_sub(c2)
                    .and_then(|x| x.checked_mul(4))
                    .and_then(|x| v.checked_add(x))
            })
            .ok_or_else(|| Error::new(format!("erofs: nid {} compact index overflows", ino.nid)))?;
        Ok((off, 2))
    }

    fn z_compact_value(
        &self,
        pack_start: u64,
        shift: u32,
        idx: u32,
        clusterbits: u32,
    ) -> Result<(u16, u8)> {
        let encodebits = if shift == 1 { 14u32 } else { 16u32 };
        let bit = encodebits
            .checked_mul(idx)
            .ok_or_else(|| Error::new("erofs: compact index bit offset overflows".to_string()))?;
        let byte = pack_start
            .checked_add((bit / 8) as u64)
            .ok_or_else(|| Error::new("erofs: compact index offset overflows".to_string()))?;
        let raw = read_vec(&*self.dev, byte, 4)?;
        let v = rd_le32(&raw, 0) >> (bit & 7);
        let mask = (1u32 << clusterbits) - 1;
        let lo = (v & mask) as u16;
        let typ = ((v >> clusterbits) & 3) as u8;
        Ok((lo, typ))
    }

    fn z_entry(&self, ino: &Inode, lcn: u64, total: u64, totalidx: u64) -> Result<ZEntry> {
        if lcn >= total {
            return Err(Error::new(format!(
                "erofs: nid {} logical cluster {lcn} is out of range",
                ino.nid
            )));
        }
        if !ino.z_compact {
            let off = ino
                .z_index_off
                .checked_add(lcn.checked_mul(8).ok_or_else(|| {
                    Error::new(format!("erofs: nid {} index offset overflows", ino.nid))
                })?)
                .ok_or_else(|| {
                    Error::new(format!("erofs: nid {} index offset overflows", ino.nid))
                })?;
            let ent = read_vec(&*self.dev, off, 8)?;
            let advise = rd_le16(&ent, 0);
            let typ = (advise & 3) as u8;
            let clusterofs = rd_le16(&ent, 2);
            if typ == Z_LCLUSTER_TYPE_NONHEAD {
                let delta0 = rd_le16(&ent, 4);
                if delta0 & Z_LI_D0_CBLKCNT != 0 {
                    return Err(Error::new(format!(
                        "erofs: nid {} non-head uses a big pcluster; not supported",
                        ino.nid
                    )));
                }
                return Ok(ZEntry {
                    typ,
                    clusterofs: if ino.z_clusterbits >= 16 {
                        u16::MAX
                    } else {
                        1u16 << ino.z_clusterbits
                    },
                    pblk: 0,
                });
            }
            if advise & Z_LI_PARTIAL_REF != 0 {
                return Err(Error::new(format!(
                    "erofs: nid {} partial-reference pcluster; not supported",
                    ino.nid
                )));
            }
            if clusterofs as u32 >= 1u32 << ino.z_clusterbits {
                return Err(Error::new(format!(
                    "erofs: nid {} has clusterofs {clusterofs} beyond its cluster",
                    ino.nid
                )));
            }
            return Ok(ZEntry {
                typ,
                clusterofs,
                pblk: rd_le32(&ent, 4),
            });
        }

        let (pos, shift) = self.z_compact_pos(ino, lcn, totalidx)?;
        let pack_size = if shift == 1 { 32u64 } else { 8u64 };
        let vcnt = if shift == 1 { 16u32 } else { 2u32 };
        if shift == 1 && ino.z_clusterbits != 12 {
            return Err(Error::new(format!(
                "erofs: nid {} compact 2-byte indexes need 4 KiB clusters",
                ino.nid
            )));
        }
        let pack_start = pos & !(pack_size - 1);
        let idx = ((pos - pack_start) / (1u64 << shift)) as u32;
        if idx >= vcnt {
            return Err(Error::new(format!(
                "erofs: nid {} compact index position is inconsistent",
                ino.nid
            )));
        }
        let (lo, typ) = self.z_compact_value(pack_start, shift, idx, ino.z_clusterbits)?;
        if typ == Z_LCLUSTER_TYPE_NONHEAD {
            if lo & Z_LI_D0_CBLKCNT != 0 {
                return Err(Error::new(format!(
                    "erofs: nid {} non-head uses a big pcluster; not supported",
                    ino.nid
                )));
            }
            return Ok(ZEntry {
                typ,
                clusterofs: if ino.z_clusterbits >= 16 {
                    u16::MAX
                } else {
                    1u16 << ino.z_clusterbits
                },
                pblk: 0,
            });
        }
        if lo as u32 >= 1u32 << ino.z_clusterbits {
            return Err(Error::new(format!(
                "erofs: nid {} has clusterofs {lo} beyond its cluster",
                ino.nid
            )));
        }
        // The pack trailer is the pblk of the first HEAD in the pack minus
        // one; nblk walks the preceding HEADs (kernel starts it at 1).
        let base = {
            let trailer_off = pack_start
                .checked_add(pack_size - 4)
                .ok_or_else(|| {
                    Error::new(format!("erofs: nid {} compact index overflows", ino.nid))
                })?;
            let trailer = read_vec(&*self.dev, trailer_off, 4)?;
            rd_le32(&trailer, 0)
        };
        let mut nblk = 1u32;
        for j in 0..idx {
            let (_, t) = self.z_compact_value(pack_start, shift, j, ino.z_clusterbits)?;
            if t != Z_LCLUSTER_TYPE_NONHEAD {
                nblk = nblk.checked_add(1).ok_or_else(|| {
                    Error::new(format!("erofs: nid {} pblk overflows", ino.nid))
                })?;
            }
        }
        Ok(ZEntry {
            typ,
            clusterofs: lo,
            pblk: base.checked_add(nblk).ok_or_else(|| {
                Error::new(format!("erofs: nid {} pblk overflows", ino.nid))
            })?,
        })
    }

    /// LZ4 block decoder.  `strict_end` mirrors the kernel's choice between
    /// `LZ4_decompress_safe()` (zero padding, stream ends exactly) and
    /// `LZ4_decompress_safe_partial()` (no zero padding, a legacy pcluster may
    /// carry extra data behind the stream).
    fn z_lz4_decompress(src: &[u8], dst: &mut [u8], strict_end: bool) -> Result<()> {
        if src.is_empty() {
            return Err(Error::new("erofs: empty lz4 pcluster".to_string()));
        }
        let mut ip = 0usize;
        let mut op = 0usize;
        while ip < src.len() {
            let token = src[ip];
            ip += 1;
            let mut lit = (token >> 4) as usize;
            if lit == 15 {
                loop {
                    if ip >= src.len() {
                        return Err(Error::new("erofs: truncated lz4 literal length".to_string()));
                    }
                    let b = src[ip];
                    ip += 1;
                    lit = lit.checked_add(b as usize).ok_or_else(|| {
                        Error::new("erofs: lz4 literal length overflows".to_string())
                    })?;
                    if b != 255 {
                        break;
                    }
                }
            }
            if ip.checked_add(lit).map_or(true, |e| e > src.len()) {
                return Err(Error::new("erofs: lz4 literals out of bounds".to_string()));
            }
            if op.checked_add(lit).map_or(true, |e| e > dst.len()) {
                if strict_end {
                    return Err(Error::new("erofs: lz4 literals out of bounds".to_string()));
                }
                // Legacy producers could put compressed data for more than
                // one extent into a single pcluster.  safe-partial decoding
                // keeps writing until the output is full and drops the rest.
                let n = dst.len() - op;
                dst[op..].copy_from_slice(&src[ip..ip + n]);
                op = dst.len();
                break;
            }
            dst[op..op + lit].copy_from_slice(&src[ip..ip + lit]);
            ip += lit;
            op += lit;
            if op == dst.len() {
                // The extent is complete.  Without zero padding the pcluster
                // may hold leftover bytes; parsing them as another token would
                // read a zero offset and fail on a legal stream that ends with
                // a literal run.
                if strict_end && ip < src.len() {
                    return Err(Error::new(
                        "erofs: lz4 stream continues past the decoded extent".to_string(),
                    ));
                }
                break;
            }
            if ip == src.len() {
                break;
            }
            if ip + 2 > src.len() {
                return Err(Error::new("erofs: truncated lz4 match offset".to_string()));
            }
            let offset = rd_le16(src, ip) as usize;
            ip += 2;
            if offset == 0 || offset > op {
                return Err(Error::new("erofs: invalid lz4 match offset".to_string()));
            }
            let mut mlen = (token & 0x0f) as usize;
            if mlen == 15 {
                loop {
                    if ip >= src.len() {
                        return Err(Error::new("erofs: truncated lz4 match length".to_string()));
                    }
                    let b = src[ip];
                    ip += 1;
                    mlen = mlen.checked_add(b as usize).ok_or_else(|| {
                        Error::new("erofs: lz4 match length overflows".to_string())
                    })?;
                    if b != 255 {
                        break;
                    }
                }
            }
            mlen = mlen
                .checked_add(4)
                .ok_or_else(|| Error::new("erofs: lz4 match length overflows".to_string()))?;
            if op.checked_add(mlen).map_or(true, |e| e > dst.len()) {
                if strict_end {
                    return Err(Error::new("erofs: lz4 match exceeds output".to_string()));
                }
                // Same legacy over-run as above, now with a match token.
                while op < dst.len() {
                    dst[op] = dst[op - offset];
                    op += 1;
                }
                break;
            }
            for _ in 0..mlen {
                dst[op] = dst[op - offset];
                op += 1;
            }
            if op == dst.len() {
                if strict_end && ip < src.len() {
                    return Err(Error::new(
                        "erofs: lz4 stream continues past the decoded extent".to_string(),
                    ));
                }
                break;
            }
        }
        if op != dst.len() {
            return Err(Error::new(format!(
                "erofs: lz4 produced {op} bytes, expected {}",
                dst.len()
            )));
        }
        Ok(())
    }

    fn read_compressed(&self, ino: &Inode) -> Result<Vec<u8>> {
        let size = usize::try_from(ino.size)
            .map_err(|_| Error::new(format!("erofs: nid {} is too large", ino.nid)))?;
        let bs = self.block();
        let cluster_size = 1u64 << ino.z_clusterbits;
        let total = ino.size.div_ceil(cluster_size);
        // erofs_iblks(): compact index packing counts blocks, not clusters.
        let totalidx = ino.size.div_ceil(bs);
        if total > usize::MAX as u64 {
            return Err(Error::new(format!(
                "erofs: nid {} has too many logical clusters",
                ino.nid
            )));
        }
        // Walk and validate every pcluster before allocating the output, so a
        // malformed compressed inode cannot force a huge allocation first.
        let mut extents: Vec<ZExtent> = Vec::new();
        // Only reserve a bounded amount up front: a malformed i_size must not
        // translate into a huge allocation before any index entry is checked.
        extents
            .try_reserve_exact((total as usize).min(4096))
            .map_err(|_| {
            Error::new(format!(
                "erofs: cannot allocate {} pcluster entries for nid {}",
                total, ino.nid
            ))
        })?;
        let mut lcn = 0u64;
        let mut seen_head = false;
        let mut covered = 0u64;
        while lcn < total {
            let ent = self.z_entry(ino, lcn, total, totalidx)?;
            if ent.typ == Z_LCLUSTER_TYPE_NONHEAD {
                lcn += 1;
                continue;
            }
            seen_head = true;
            // Find the next HEAD; it terminates this pcluster's decompressed
            // run.  Non-head entries are covered by the current HEAD.
            let mut next = lcn + 1;
            let mut next_head = None;
            while next < total {
                let e = self.z_entry(ino, next, total, totalidx)?;
                if e.typ != Z_LCLUSTER_TYPE_NONHEAD {
                    next_head = Some(e);
                    break;
                }
                next += 1;
            }
            let start = lcn
                .checked_mul(cluster_size)
                .and_then(|v| v.checked_add(ent.clusterofs as u64))
                .ok_or_else(|| {
                    Error::new(format!("erofs: nid {} pcluster start overflows", ino.nid))
                })?;
            let end = if let Some(nh) = next_head {
                next.checked_mul(cluster_size)
                    .and_then(|v| v.checked_add(nh.clusterofs as u64))
                    .ok_or_else(|| {
                        Error::new(format!("erofs: nid {} pcluster end overflows", ino.nid))
                    })?
            } else {
                ino.size
            };
            let end = end.min(ino.size);
            if start >= end {
                // A trailing HEAD/PLAIN entry can sit exactly at EOF (its
                // bytes are already covered by the preceding pcluster), e.g.
                // mkfs.erofs emits this for some partial last clusters.
                lcn = next;
                if next_head.is_none() {
                    break;
                }
                continue;
            }
            if start != covered {
                return Err(Error::new(format!(
                    "erofs: nid {} compressed extents do not cover the file ({}..{}, expected {})",
                    ino.nid, start, end, covered
                )));
            }
            let alg = if ent.typ == Z_LCLUSTER_TYPE_HEAD2 {
                ino.z_algorithm[1]
            } else {
                ino.z_algorithm[0]
            };
            if ent.typ != Z_LCLUSTER_TYPE_PLAIN && alg != Z_COMPRESSION_LZ4 {
                return Err(Error::new(format!(
                    "erofs: nid {} uses unsupported compression algorithm {alg}",
                    ino.nid
                )));
            }
            let plen = cluster_size;
            let off = (ent.pblk as u64)
                .checked_mul(bs)
                .ok_or_else(|| Error::new(format!("erofs: nid {} pblk overflows", ino.nid)))?;
            if off.checked_add(plen).map_or(true, |e| e > self.dev.size()) {
                return Err(Error::new(format!(
                    "erofs: nid {} pcluster points outside the image",
                    ino.nid
                )));
            }
            extents.push(ZExtent {
                start,
                end,
                pblk: ent.pblk,
                typ: ent.typ,
                clusterofs: ent.clusterofs,
            });
            covered = end;
            lcn = next;
            if next_head.is_none() {
                break;
            }
        }
        if covered != ino.size {
            return Err(Error::new(format!(
                "erofs: nid {} compressed extents end at {}, file size {}",
                ino.nid, covered, ino.size
            )));
        }
        if !seen_head && ino.size != 0 {
            return Err(Error::new(format!(
                "erofs: nid {} has no compressed HEAD entry",
                ino.nid
            )));
        }
        let mut out = self.alloc_zeroed(size, ino.nid)?;
        for ent in extents {
            let src = read_vec(
                &*self.dev,
                ent.pblk as u64 * bs,
                cluster_size as usize,
            )?;
            let dst = &mut out[ent.start as usize..ent.end as usize];
            if ent.typ == Z_LCLUSTER_TYPE_PLAIN {
                self.z_plain_transform(&src, dst, ent.clusterofs as usize, ino)?;
            } else {
                let zp = self.zero_padding.load(Ordering::Relaxed);
                let src = if zp {
                    match src.iter().position(|&b| b != 0) {
                        Some(p) => &src[p..],
                        None => {
                            return Err(Error::new(format!(
                                "erofs: nid {} lz4 pcluster is all zero padding",
                                ino.nid
                            )))
                        }
                    }
                } else {
                    &src[..]
                };
                Self::z_lz4_decompress(src, dst, zp)?;
            }
        }
        Ok(out)
    }

    fn z_plain_transform(
        &self,
        src: &[u8],
        dst: &mut [u8],
        clusterofs: usize,
        ino: &Inode,
    ) -> Result<()> {
        if dst.len() > src.len() {
            return Err(Error::new(format!(
                "erofs: nid {} plain pcluster is too short",
                ino.nid
            )));
        }
        if ino.z_advise & Z_ADVISE_INTERLACED_PCLUSTER == 0 {
            dst.copy_from_slice(&src[..dst.len()]);
            return Ok(());
        }
        // z_erofs_transform_plain(): the first chunk comes from
        // clusterofs within the page, the remainder wraps to page start.
        let bs = self.block_size as usize;
        if dst.len() > 2 * bs {
            return Err(Error::new(format!(
                "erofs: nid {} interlaced pcluster is too large",
                ino.nid
            )));
        }
        for (i, b) in dst.iter_mut().enumerate() {
            *b = src[(clusterofs + i) % bs];
        }
        Ok(())
    }

    fn read_data(&self, ino: &Inode, pos: u64, len: usize) -> Result<Vec<u8>> {
        let end = pos.saturating_add(len as u64).min(ino.size);
        if ino.size == 0 || pos >= end {
            return Ok(Vec::new());
        }
        match ino.layout {
            INODE_FLAT_PLAIN | INODE_FLAT_INLINE => {
                let bs = self.block();
                let nblocks = ino.size.div_ceil(bs);
                let tail_disk = ino.layout == INODE_FLAT_INLINE;
                let disk_blocks = if tail_disk { nblocks - 1 } else { nblocks };
                let disk_bytes = disk_blocks.checked_mul(bs).ok_or_else(|| {
                    Error::new(format!("erofs: nid {} data size overflows", ino.nid))
                })?;
                if disk_blocks > 0 {
                    if ino.raw_blkaddr == NULL_ADDR {
                        return Err(Error::new(format!(
                            "erofs: nid {} has a null data block address",
                            ino.nid
                        )));
                    }
                    let data_end = (ino.raw_blkaddr as u64)
                        .checked_mul(bs)
                        .and_then(|v| v.checked_add(disk_bytes))
                        .ok_or_else(|| {
                            Error::new(format!("erofs: nid {} data blocks overflow", ino.nid))
                        })?;
                    if data_end > self.dev.size() {
                        return Err(Error::new(format!(
                            "erofs: nid {} data blocks exceed the image",
                            ino.nid
                        )));
                    }
                }
                // Validate the inline tail before allocating the output, so a
                // bogus i_size cannot trigger a huge allocation first.
                let inline_off = self.inline_off(ino)?;
                let inline_len = if tail_disk && ino.size > disk_bytes {
                    ino.size - disk_bytes
                } else {
                    0
                };
                if inline_len != 0 {
                    // erofs_map_blocks_flatmode(): the tail must stay inside the
                    // block that holds the inode; otherwise it would read the
                    // next block's bytes as file data.
                    if (inline_off % bs) + inline_len > bs {
                        return Err(Error::new(format!(
                            "erofs: inline data cross block boundary @ nid {}",
                            ino.nid
                        )));
                    }
                    if inline_off
                        .checked_add(inline_len)
                        .map_or(true, |e| e > self.dev.size())
                    {
                        return Err(Error::new(format!(
                            "erofs: inline data outside the image @ nid {}",
                            ino.nid
                        )));
                    }
                }
                let total = usize::try_from(end - pos)
                    .map_err(|_| Error::new(format!("erofs: nid {} is too large", ino.nid)))?;
                let mut out = self.alloc_zeroed(total, ino.nid)?;
                if pos < disk_bytes {
                    let n = (end.min(disk_bytes) - pos) as usize;
                    let data_off = (ino.raw_blkaddr as u64)
                        .checked_mul(bs)
                        .and_then(|v| v.checked_add(pos))
                        .ok_or_else(|| {
                            Error::new(format!("erofs: nid {} data offset overflows", ino.nid))
                        })?;
                    self.dev.read_at(&mut out[..n], data_off)?;
                }
                if end > disk_bytes {
                    let from = pos.max(disk_bytes);
                    let tail_len = usize::try_from(inline_len)
                        .map_err(|_| Error::new(format!("erofs: nid {} is too large", ino.nid)))?;
                    let mut tail = self.alloc_zeroed(tail_len, ino.nid)?;
                    self.dev.read_at(&mut tail, inline_off)?;
                    let dst_off = (from - pos) as usize;
                    let src_off = (from - disk_bytes) as usize;
                    let n = (end - from) as usize;
                    out[dst_off..dst_off + n].copy_from_slice(&tail[src_off..src_off + n]);
                }
                Ok(out)
            }
            INODE_COMPRESSED_FULL | INODE_COMPRESSED_COMPACT => {
                let data = self.read_compressed(ino)?;
                let from = usize::try_from(pos)
                    .map_err(|_| Error::new(format!("erofs: nid {} is too large", ino.nid)))?;
                let to = usize::try_from(end)
                    .map_err(|_| Error::new(format!("erofs: nid {} is too large", ino.nid)))?;
                Ok(data[from..to].to_vec())
            }
            INODE_CHUNK_BASED => {
                let bs = self.block();
                let chunk_size = 1u64 << ino.chunkbits;
                let unit = if ino.chunkformat & CHUNK_FORMAT_INDEXES != 0 {
                    8u64
                } else {
                    4u64
                };
                // indexes start at ALIGN(inode + xattr, unit) in the metadata area
                let inline_off = self.inline_off(ino)?;
                let table_off = inline_off
                    .checked_add(unit - 1)
                    .map(|v| v / unit * unit)
                    .ok_or_else(|| {
                        Error::new(format!("erofs: nid {} chunk table offset overflows", ino.nid))
                    })?;
                let nchunks = ino.size.div_ceil(chunk_size);
                let table_len = unit.checked_mul(nchunks).ok_or_else(|| {
                    Error::new(format!("erofs: nid {} chunk index table overflows", ino.nid))
                })?;
                if table_off
                    .checked_add(table_len)
                    .map_or(true, |e| e > self.dev.size())
                {
                    return Err(Error::new(format!(
                        "erofs: nid {} chunk index table exceeds the image",
                        ino.nid
                    )));
                }
                let first = pos / chunk_size;
                let last = end.div_ceil(chunk_size);
                // Validate every table entry (device id, block address and data
                // range) before allocating the output, so a malformed image
                // cannot force a huge allocation first.
                let mut chunk = first;
                while chunk < last {
                    let blkaddr = self.chunk_blkaddr(table_off, unit, chunk, ino.nid)?;
                    if blkaddr != NULL_ADDR {
                        let start = chunk.checked_mul(chunk_size).ok_or_else(|| {
                            Error::new(format!("erofs: nid {} chunk offset overflows", ino.nid))
                        })?;
                        let chunk_end = start.checked_add(chunk_size).ok_or_else(|| {
                            Error::new(format!("erofs: nid {} chunk end overflows", ino.nid))
                        })?;
                        let from = pos.max(start);
                        let to = end.min(chunk_end);
                        let n = (to - from) as u64;
                        let off = (blkaddr as u64)
                            .checked_mul(bs)
                            .and_then(|v| v.checked_add(from - start))
                            .ok_or_else(|| {
                                Error::new(format!(
                                    "erofs: nid {} chunk {chunk} offset overflows",
                                    ino.nid
                                ))
                            })?;
                        if off.checked_add(n).map_or(true, |e| e > self.dev.size()) {
                            return Err(Error::new(format!(
                                "erofs: nid {} chunk {chunk} points outside the image",
                                ino.nid
                            )));
                        }
                    }
                    chunk += 1;
                }
                let total = usize::try_from(end - pos)
                    .map_err(|_| Error::new(format!("erofs: nid {} is too large", ino.nid)))?;
                let mut out = self.alloc_zeroed(total, ino.nid)?;
                let mut chunk = first;
                while chunk < last {
                    let blkaddr = self.chunk_blkaddr(table_off, unit, chunk, ino.nid)?;
                    if blkaddr != NULL_ADDR {
                        let start = chunk.checked_mul(chunk_size).ok_or_else(|| {
                            Error::new(format!("erofs: nid {} chunk offset overflows", ino.nid))
                        })?;
                        let chunk_end = start.checked_add(chunk_size).ok_or_else(|| {
                            Error::new(format!("erofs: nid {} chunk end overflows", ino.nid))
                        })?;
                        let from = pos.max(start);
                        let to = end.min(chunk_end);
                        let n = (to - from) as usize;
                        let off = (blkaddr as u64)
                            .checked_mul(bs)
                            .and_then(|v| v.checked_add(from - start))
                            .ok_or_else(|| {
                                Error::new(format!(
                                    "erofs: nid {} chunk {chunk} offset overflows",
                                    ino.nid
                                ))
                            })?;
                        let dst = (from - pos) as usize;
                        self.dev.read_at(&mut out[dst..dst + n], off)?;
                    }
                    chunk += 1;
                }
                Ok(out)
            }
            other => Err(Error::new(format!(
                "erofs: unsupported data layout {other} for nid {}",
                ino.nid
            ))),
        }
    }

    fn read_all(&self, ino: &Inode) -> Result<Vec<u8>> {
        if ino.layout == INODE_COMPRESSED_FULL || ino.layout == INODE_COMPRESSED_COMPACT {
            return self.read_compressed(ino);
        }
        if ino.layout != INODE_CHUNK_BASED && ino.size > self.dev.size() {
            return Err(Error::new(format!(
                "erofs: nid {} size {} exceeds device size {}",
                ino.nid,
                ino.size,
                self.dev.size()
            )));
        }
        let size = usize::try_from(ino.size)
            .map_err(|_| Error::new(format!("erofs: nid {} is too large", ino.nid)))?;
        self.read_data(ino, 0, size)
    }

    fn symlink_target(&self, ino: &Inode) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.read_all(ino)?).into_owned())
    }

    fn entries_of(&self, dir: &Inode, path: &str) -> Result<Vec<ErofsEntry>> {
        if dir.mode & S_IFMT != S_IFDIR {
            return Err(Error::new(format!("erofs: {path} is not a directory")));
        }
        let bs = self.block_size as usize;
        let data = self.read_all(dir)?;
        let mut out = Vec::new();
        let mut base = 0usize;
        while base < data.len() {
            let blk = &data[base..(base + bs).min(data.len())];
            if blk.len() < 12 {
                break;
            }
            let nameoff = rd_le16(blk, 8) as usize;
            if nameoff == 0 || nameoff % 12 != 0 || nameoff > blk.len() {
                return Err(Error::new(format!(
                    "erofs: bogus dirent block in {path} (nameoff {nameoff})"
                )));
            }
            let count = nameoff / 12;
            for i in 0..count {
                let de = &blk[i * 12..i * 12 + 12];
                let nid = rd_le64(de, 0);
                let noff = rd_le16(de, 8) as usize;
                let name_end = if i + 1 < count {
                    rd_le16(blk, (i + 1) * 12 + 8) as usize
                } else {
                    let mut n = noff;
                    while n < blk.len() && blk[n] != 0 {
                        n += 1;
                    }
                    n
                };
                if noff < nameoff || name_end <= noff || name_end > blk.len() {
                    return Err(Error::new(format!("erofs: bogus dirent name in {path}")));
                }
                let name = String::from_utf8_lossy(&blk[noff..name_end]).into_owned();
                if name == "." || name == ".." {
                    continue;
                }
                let child = self.read_inode(nid)?;
                let t = Self::kind_of(&child);
                let is_symlink = t == "symlink";
                out.push(ErofsEntry {
                    path: join_path(path, &name),
                    name,
                    is_dir: t == "dir",
                    is_symlink,
                    size: child.size,
                    mode: child.mode,
                    inode: nid as u32,
                    mtime: child.mtime,
                    nid,
                    uid: child.uid,
                    gid: child.gid,
                    mtime_nsec: child.mtime_nsec,
                    link_target: if is_symlink {
                        Some(self.symlink_target(&child)?)
                    } else {
                        None
                    },
                });
            }
            base += bs;
        }
        Ok(out)
    }

    fn resolve(&self, path: &str) -> Result<Inode> {
        let mut ino = self.read_inode(self.root_nid.load(Ordering::Relaxed))?;
        for part in path.split('/').filter(|s| !s.is_empty()) {
            let ents = self.entries_of(&ino, path)?;
            let e = ents
                .iter()
                .find(|e| e.name == part)
                .ok_or_else(|| Error::new(format!("erofs: not found: {path}")))?;
            ino = self.read_inode(e.nid)?;
        }
        Ok(ino)
    }

    pub(crate) fn nid_has_xattr(&self, nid: u64) -> Result<bool> {
        Ok(self.read_inode(nid)?.xattr_isize != 0)
    }

    pub fn list(&self, path: &str) -> Result<Vec<ErofsEntry>> {
        let ino = self.resolve(path)?;
        self.entries_of(&ino, path)
    }

    pub fn stat(&self, path: &str) -> Result<ErofsEntry> {
        let ino = self.resolve(path)?;
        let t = Self::kind_of(&ino);
        Ok(ErofsEntry {
            name: path.rsplit('/').next().unwrap_or(path).to_string(),
            path: path.to_string(),
            is_dir: t == "dir",
            is_symlink: t == "symlink",
            size: ino.size,
            mode: ino.mode,
            inode: ino.nid as u32,
            mtime: ino.mtime,
            nid: ino.nid,
            uid: ino.uid,
            gid: ino.gid,
            mtime_nsec: ino.mtime_nsec,
            link_target: if t == "symlink" {
                Some(self.symlink_target(&ino)?)
            } else {
                None
            },
        })
    }

    /// Range read for uncompressed layouts; compressed inodes decode the whole
    /// file because compression units are not independently seekable.
    pub fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        let ino = self.resolve(path)?;
        if ino.mode & S_IFMT == S_IFDIR {
            return Err(Error::new(format!("erofs: {path} is a directory")));
        }
        if len == 0 || offset >= ino.size {
            return Ok(Vec::new());
        }
        if ino.layout == INODE_COMPRESSED_FULL || ino.layout == INODE_COMPRESSED_COMPACT {
            let all = self.read_compressed(&ino)?;
            let start = (offset as usize).min(all.len());
            let end = (start + len).min(all.len());
            return Ok(all[start..end].to_vec());
        }
        self.read_data(&ino, offset, len)
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        let ino = self.resolve(path)?;
        if ino.mode & S_IFMT == S_IFDIR {
            return Err(Error::new(format!("erofs: {path} is a directory")));
        }
        self.read_all(&ino)
    }

    pub fn info(&self) -> Vec<(String, String)> {
        vec![
            ("type".into(), "erofs".into()),
            ("block_size".into(), self.block_size.to_string()),
            ("blocks".into(), self.blocks.load(Ordering::Relaxed).to_string()),
            ("root_nid".into(), self.root_nid.load(Ordering::Relaxed).to_string()),
            ("build_time".into(), self.build_time.load(Ordering::Relaxed).to_string()),
            ("build_time_nsec".into(), self.build_time_nsec.load(Ordering::Relaxed).to_string()),
            ("volume_name".into(), self.volume_name.clone()),
            ("feature_incompat".into(), format!("{:#x}", self.feature_incompat.load(Ordering::Relaxed))),
            ("feature_compat".into(), format!("{:#x}", self.feature_compat.load(Ordering::Relaxed))),
        ]
    }
}

fn cstr(b: &[u8]) -> &[u8] {
    match b.iter().position(|&c| c == 0) {
        Some(n) => &b[..n],
        None => b,
    }
}


fn join_path(base: &str, name: &str) -> String {
    if base == "/" || base.is_empty() {
        format!("/{name}")
    } else {
        format!("{}/{}", base.trim_end_matches('/'), name)
    }
}
