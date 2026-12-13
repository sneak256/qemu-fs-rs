// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only EROFS (Enhanced ROM File System) support.
//!
//! Follows `fs/erofs/erofs_fs.h` (Linux 6.1): a 128-byte superblock at offset
//! 1024, 32-byte compact or 64-byte extended inodes in the metadata area,
//! flat (plain or tail-inline) and chunk-based data layouts.  Compressed and
//! multi-device images are rejected instead of being misread.

use crate::io::*;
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

const NULL_ADDR: u32 = 0xFFFF_FFFF;
const CHUNK_FORMAT_BLKBITS_MASK: u16 = 0x1F;
const CHUNK_FORMAT_INDEXES: u16 = 0x20;

const S_IFMT: u16 = 0o170000;
const S_IFDIR: u16 = 0o040000;
const S_IFREG: u16 = 0o100000;
const S_IFLNK: u16 = 0o120000;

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
    nid: u64,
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
}

pub struct Erofs {
    dev: Arc<dyn BlockDevice>,
    pub block_size: u32,
    pub blocks: u32,
    pub meta_blkaddr: u32,
    pub root_nid: u64,
    pub build_time: u64,
    pub build_time_nsec: u32,
    pub volume_name: String,
    pub uuid: [u8; 16],
    pub feature_incompat: u32,
    pub feature_compat: u32,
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
        let unsupported = feature_incompat
            & (FEATURE_INCOMPAT_COMPR_CFGS
                | FEATURE_INCOMPAT_DEVICE_TABLE
                | FEATURE_INCOMPAT_ZTAILPACKING
                | FEATURE_INCOMPAT_FRAGMENTS
                | FEATURE_INCOMPAT_DEDUPE);
        if unsupported != 0 {
            return Err(Error::new(format!(
                "erofs: compressed or multi-device images are not supported (feature_incompat {feature_incompat:#x})"
            )));
        }
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&sb[0x30..0x40]);
        Ok(Erofs {
            dev,
            block_size,
            blocks: rd_le32(&sb, 0x24),
            meta_blkaddr: rd_le32(&sb, 0x28),
            root_nid: rd_le16(&sb, 0x0e) as u64,
            build_time: rd_le64(&sb, 0x18),
            build_time_nsec: rd_le32(&sb, 0x20),
            volume_name: String::from_utf8_lossy(cstr(&sb[0x40..0x50])).into_owned(),
            uuid,
            feature_incompat,
            feature_compat,
        })
    }

    fn block(&self) -> u64 {
        self.block_size as u64
    }

    fn read_inode(&self, nid: u64) -> Result<Inode> {
        // erofs_iloc(): meta_blkaddr block + nid * sizeof(compact inode)
        let meta_off = (self.meta_blkaddr as u64)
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
        if layout == INODE_COMPRESSED_FULL || layout == INODE_COMPRESSED_COMPACT {
            return Err(Error::new(format!(
                "erofs: nid {nid} is compressed; compressed erofs is not supported"
            )));
        }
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
        let (size, mtime) = if version == 0 {
            // erofs_read_inode(): compact inodes inherit the build time.
            (rd_le32(&raw, 0x08) as u64, self.build_time)
        } else {
            (rd_le64(&raw, 0x08), rd_le64(&raw, 0x20))
        };
        let dev_size = self.dev.size();
        // Chunk-based files may be sparse: their logical size can exceed the
        // image, with EROFS_NULL_ADDR chunks reading as zeroes.  Flat layouts
        // cannot address data outside the device, so keep the strict bound
        // there.
        if layout != INODE_CHUNK_BASED && size > dev_size {
            return Err(Error::new(format!(
                "erofs: nid {nid} size {size} exceeds device size {dev_size}"
            )));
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
        let mut ino = self.read_inode(self.root_nid)?;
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
            link_target: if t == "symlink" {
                Some(self.symlink_target(&ino)?)
            } else {
                None
            },
        })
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
            ("blocks".into(), self.blocks.to_string()),
            ("root_nid".into(), self.root_nid.to_string()),
            ("build_time".into(), self.build_time.to_string()),
            ("build_time_nsec".into(), self.build_time_nsec.to_string()),
            ("volume_name".into(), self.volume_name.clone()),
            ("feature_incompat".into(), format!("{:#x}", self.feature_incompat)),
            ("feature_compat".into(), format!("{:#x}", self.feature_compat)),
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
