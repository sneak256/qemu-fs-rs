// SPDX-License-Identifier: GPL-2.0-or-later
//! SquashFS 4.0 reader (gzip, xz, lz4, zstd, uncompressed).
//!
//! Metadata blocks are cached by absolute offset; file data is read block by
//! block, so a multi-GiB image never lands in memory. Fragment tails shared
//! between small files are decompressed on demand and only the needed slice
//! is copied out.

use crate::fs::UnifiedEntry;
use crate::io::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const MAGIC: u32 = 0x7371_7368; // "hsqs"
const META_MAX: usize = 8192;
const INVALID_FRAG: u32 = 0xffff_ffff;
const INVALID_XATTR: u32 = 0xffff_ffff;
const NO_TABLE: u64 = u64::MAX;
const XATTR_VALUE_OOL: u16 = 0x0100;
const MAX_XATTR_COUNT: u32 = 4096;
const MAX_XATTR_VALUE: usize = 16 << 20;
const BLOCK_UNCOMPRESSED: u32 = 0x0100_0000;
const BLOCK_SIZE_MASK: u32 = 0x00ff_ffff;

pub struct Squashfs {
    dev: Arc<dyn BlockDevice>,
    block_size: u32,
    compression: u16,
    inode_table: u64,
    dir_table: u64,
    root_ref: u64,
    #[allow(dead_code)]
    ids: Vec<u32>,
    frags: Vec<(u64, u32)>,
    xattr_table: u64,
    xattr_id_table: u64,
    xattr_count: u32,
    meta: Mutex<HashMap<u64, Arc<Vec<u8>>>>,
}

struct Inode {
    itype: u16,
    mode: u16,
    ino: u32,
    mtime: u32,
    size: u64,
    start: u64,
    frag: u32,
    frag_off: u32,
    blocks: Vec<u32>,
    /// Byte offset of block i relative to `start` (stored sizes accumulate).
    block_offsets: Vec<u64>,
    dir_start: u32,
    dir_off: u16,
    dir_size: u32,
    target: Option<Vec<u8>>,
    xattr: u32,
}

struct DirEnt {
    name: String,
    r: u64,
    inode: Inode,
}

impl Squashfs {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Self> {
        let sb = read_vec(&*dev, 0, 96)?;
        if rd_le32(&sb, 0) != MAGIC {
            return Err(Error::new("squashfs: bad magic"));
        }
        let inodes = rd_le32(&sb, 4);
        let block_size = rd_le32(&sb, 12);
        let frag_count = rd_le32(&sb, 16);
        let compression = rd_le16(&sb, 20);
        let no_ids = rd_le16(&sb, 26);
        let major = rd_le16(&sb, 28);
        let minor = rd_le16(&sb, 30);
        let root_ref = rd_le64(&sb, 32);
        let bytes_used = rd_le64(&sb, 40);
        let id_table = rd_le64(&sb, 48);
        let inode_table = rd_le64(&sb, 64);
        let xattr_id_table = rd_le64(&sb, 56);
        let dir_table = rd_le64(&sb, 72);
        let frag_table = rd_le64(&sb, 80);

        if major != 4 || minor != 0 {
            return Err(Error::new(format!(
                "squashfs: unsupported version {major}.{minor}"
            )));
        }
        if block_size < 4096 || block_size > (1 << 20) || !block_size.is_power_of_two() {
            return Err(Error::new(format!("squashfs: invalid block size {block_size}")));
        }
        if compression == 2 {
            return Err(Error::new("squashfs: legacy lzma compression is not supported"));
        }
        if compression == 3 {
            return Err(Error::new("squashfs: lzo compression is not supported"));
        }
        if !matches!(compression, 1 | 4 | 5 | 6) {
            return Err(Error::new(format!(
                "squashfs: unknown compression id {compression}"
            )));
        }
        if bytes_used > dev.size()
            || inode_table >= dev.size()
            || dir_table >= dev.size()
            || id_table == NO_TABLE
            || id_table >= dev.size()
        {
            return Err(Error::new("squashfs: tables point outside the image"));
        }
        // A corrupted fragment count would otherwise size a 16-byte-per-entry
        // vector (32 GiB at 2^31) before any table byte is read.
        if frag_count as u64 > (1 << 20) || frag_count as u64 * 16 > dev.size() {
            return Err(Error::new("squashfs: implausible fragment count"));
        }
        if inodes == 0 || no_ids == 0 {
            return Err(Error::new("squashfs: empty inode or id table"));
        }
        let s = Squashfs {
            dev,
            block_size,
            compression,
            inode_table,
            dir_table,
            root_ref,
            ids: Vec::new(),
            frags: Vec::new(),
            xattr_table: 0,
            xattr_id_table: 0,
            xattr_count: 0,
            meta: Mutex::new(HashMap::new()),
        };
        let ids = s.read_ids(id_table, no_ids)?;
        let frags = if frag_count == 0 || frag_table == NO_TABLE {
            Vec::new()
        } else {
            s.read_frags(frag_table, frag_count)?
        };
        let (xattr_table, xattr_count) = if xattr_id_table == NO_TABLE {
            (0, 0)
        } else {
            if xattr_id_table >= s.dev.size() {
                return Err(Error::new("squashfs: xattr id table points outside the image"));
            }
            let hdr = read_vec(&*s.dev, xattr_id_table, 16)?;
            let table = rd_le64(&hdr, 0);
            let count = rd_le32(&hdr, 8);
            if count > 1 << 20 {
                return Err(Error::new(format!(
                    "squashfs: implausible xattr id count {count}"
                )));
            }
            if count > 0 && (table == NO_TABLE || table >= s.dev.size()) {
                return Err(Error::new("squashfs: xattr table points outside the image"));
            }
            (table, count)
        };
        Ok(Squashfs {
            ids,
            frags,
            xattr_table,
            xattr_id_table,
            xattr_count,
            ..s
        })
    }

    pub fn kind(&self) -> &'static str {
        "squashfs"
    }

    pub fn info(&self) -> Vec<(String, String)> {
        let comp = match self.compression {
            1 => "gzip",
            2 => "lzma",
            3 => "lzo",
            4 => "xz",
            5 => "lz4",
            6 => "zstd",
            _ => "unknown",
        };
        vec![
            ("block_size".into(), self.block_size.to_string()),
            ("compression".into(), format!("{comp} ({})", self.compression)),
            ("fragments".into(), self.frags.len().to_string()),
            ("ids".into(), self.ids.len().to_string()),
            ("xattrs".into(), self.xattr_count.to_string()),
        ]
    }

    fn meta_block(&self, abs: u64) -> Result<Arc<Vec<u8>>> {
        if let Some(b) = self.meta.lock().unwrap().get(&abs) {
            return Ok(b.clone());
        }
        if abs + 2 > self.dev.size() {
            return Err(Error::new("squashfs: metadata block outside the image"));
        }
        let hdr = read_vec(&*self.dev, abs, 2)?;
        let h = rd_le16(&hdr, 0);
        let n = (h & 0x7fff) as usize;
        if n == 0 || n > META_MAX {
            return Err(Error::new(format!("squashfs: bad metadata length {n}")));
        }
        let raw = read_vec(&*self.dev, abs + 2, n)?;
        let data = if h & 0x8000 != 0 {
            raw
        } else {
            decompress(self.compression, &raw, META_MAX)?
        };
        if data.is_empty() || data.len() > META_MAX {
            return Err(Error::new("squashfs: bad metadata block size"));
        }
        let arc = Arc::new(data);
        let mut cache = self.meta.lock().unwrap();
        if cache.len() > 4096 {
            cache.clear();
        }
        cache.insert(abs, arc.clone());
        Ok(arc)
    }

    fn next_meta(&self, abs: u64) -> Result<u64> {
        let hdr = read_vec(&*self.dev, abs, 2)?;
        Ok(abs + 2 + (rd_le16(&hdr, 0) & 0x7fff) as u64)
    }

    /// Read `len` bytes at decompressed offset `off` of the metadata stream
    /// starting at `base + block` (block is a byte offset, as stored in refs).
    fn meta_read(&self, base: u64, block: u64, off: usize, len: usize) -> Result<Vec<u8>> {
        if len > (64 << 20) {
            return Err(Error::new("squashfs: metadata read too large"));
        }
        let mut out = Vec::with_capacity(len.min(1 << 16));
        let mut abs = base
            .checked_add(block)
            .ok_or_else(|| Error::new("squashfs: bad metadata offset"))?;
        let mut skip = off;
        while out.len() < len {
            let blk = self.meta_block(abs)?;
            if skip >= blk.len() {
                skip -= blk.len();
            } else {
                let take = (blk.len() - skip).min(len - out.len());
                out.extend_from_slice(&blk[skip..skip + take]);
                skip = 0;
            }
            if out.len() >= len || blk.len() < META_MAX {
                break;
            }
            abs = self.next_meta(abs)?;
        }
        if out.len() < len {
            return Err(Error::new("squashfs: truncated metadata stream"));
        }
        Ok(out)
    }

    fn parse_inode(&self, r: u64) -> Result<Inode> {
        let block = r >> 16;
        let off = (r & 0xffff) as usize;
        let hdr = self.meta_read(self.inode_table, block, off, 16)?;
        let itype = rd_le16(&hdr, 0);
        let mode = rd_le16(&hdr, 2);
        let mtime = rd_le32(&hdr, 8);
        let ino = rd_le32(&hdr, 12);
        let mut i = Inode {
            itype,
            mode,
            ino,
            mtime,
            size: 0,
            start: 0,
            frag: INVALID_FRAG,
            frag_off: 0,
            blocks: Vec::new(),
            block_offsets: Vec::new(),
            dir_start: 0,
            dir_off: 0,
            dir_size: 0,
            target: None,
            xattr: INVALID_XATTR,
        };
        match itype {
            1 => {
                let b = self.meta_read(self.inode_table, block, off + 16, 16)?;
                i.dir_start = rd_le32(&b, 0);
                i.sys_dir_size(rd_le16(&b, 8) as u32, rd_le16(&b, 10));
            }
            8 => {
                let b = self.meta_read(self.inode_table, block, off + 16, 24)?;
                i.dir_start = rd_le32(&b, 8);
                i.xattr = rd_le32(&b, 20);
                i.sys_dir_size(rd_le32(&b, 4), rd_le16(&b, 18));
            }
            2 => {
                let b = self.meta_read(self.inode_table, block, off + 16, 16)?;
                i.start = rd_le32(&b, 0) as u64;
                i.frag = rd_le32(&b, 4);
                i.frag_off = rd_le32(&b, 8);
                i.size = rd_le32(&b, 12) as u64;
                self.read_block_list(&mut i, block, off + 32)?;
            }
            9 => {
                let b = self.meta_read(self.inode_table, block, off + 16, 40)?;
                i.start = rd_le64(&b, 0);
                i.size = rd_le64(&b, 8);
                i.frag = rd_le32(&b, 28);
                i.frag_off = rd_le32(&b, 32);
                i.xattr = rd_le32(&b, 36);
                self.read_block_list(&mut i, block, off + 56)?;
            }
            3 | 10 => {
                let b = self.meta_read(self.inode_table, block, off + 16, 8)?;
                let tsize = rd_le32(&b, 4) as usize;
                if tsize == 0 || tsize > 4096 {
                    return Err(Error::new(format!("squashfs: bad symlink length {tsize}")));
                }
                let t = self.meta_read(self.inode_table, block, off + 24, tsize)?;
                i.size = tsize as u64;
                i.target = Some(t);
                if itype == 10 {
                    let x = self.meta_read(self.inode_table, block, off + 24 + tsize, 4)?;
                    i.xattr = rd_le32(&x, 0);
                }
            }
            4 | 5 | 6 | 7 => {}
            11 | 12 => {
                let b = self.meta_read(self.inode_table, block, off + 16, 12)?;
                i.xattr = rd_le32(&b, 8);
            }
            13 | 14 => {
                let b = self.meta_read(self.inode_table, block, off + 16, 8)?;
                i.xattr = rd_le32(&b, 4);
            }
            other => {
                return Err(Error::new(format!(
                    "squashfs: unsupported inode type {other}"
                )))
            }
        }
        Ok(i)
    }

    fn read_block_list(&self, i: &mut Inode, block: u64, data_off: usize) -> Result<()> {
        let bs = self.block_size as u64;
        let n = if i.size == 0 {
            0
        } else if i.frag == INVALID_FRAG {
            ((i.size + bs - 1) / bs) as usize
        } else {
            (i.size / bs) as usize
        };
        if n > (16 << 20) / 4 {
            return Err(Error::new("squashfs: block list too large"));
        }
        if n == 0 {
            return Ok(());
        }
        let raw = self.meta_read(self.inode_table, block, data_off, n * 4)?;
        let mut off = 0u64;
        i.blocks = Vec::with_capacity(n);
        i.block_offsets = Vec::with_capacity(n);
        for k in 0..n {
            let s = rd_le32(&raw, k * 4);
            i.blocks.push(s);
            i.block_offsets.push(off);
            off += (s & BLOCK_SIZE_MASK) as u64;
        }
        Ok(())
    }

    fn read_dir(&self, r: u64) -> Result<Vec<DirEnt>> {
        let d = self.parse_inode(r)?;
        if !d.is_dir() {
            return Err(Error::new("squashfs: inode is not a directory"));
        }
        if d.size == 0 {
            return Ok(Vec::new());
        }
        // 64 MiB: a 6000-entry rootfs directory is ~1.2 MiB; anything larger
        // is almost certainly a corrupted size field.
        if d.size > 64 << 20 {
            return Err(Error::new("squashfs: directory listing too large (64 MiB limit)"));
        }
        let raw = self.meta_read(
            self.dir_table,
            d.dir_start as u64,
            d.dir_off as usize,
            d.size as usize,
        )?;
        let mut out = Vec::new();
        let mut p = 0usize;
        while p + 12 <= raw.len() {
            let count = rd_le32(&raw, p) as usize;
            let start_block = rd_le32(&raw, p + 4);
            p += 12;
            for _ in 0..=count {
                if p + 8 > raw.len() {
                    return Err(Error::new("squashfs: truncated directory entry"));
                }
                let off = rd_le16(&raw, p) as u64;
                let typ = rd_le16(&raw, p + 4);
                let nsz = rd_le16(&raw, p + 6) as usize + 1;
                p += 8;
                if p + nsz > raw.len() || nsz > 256 {
                    return Err(Error::new("squashfs: bad directory name length"));
                }
                let name = String::from_utf8_lossy(&raw[p..p + nsz]).into_owned();
                p += nsz;
                let r = ((start_block as u64) << 16) | off;
                let inode = self.parse_inode(r)?;
                if inode.itype != typ {
                    // Type in the dirent is a hint; trust the inode itself.
                }
                out.push(DirEnt { name, r, inode });
            }
        }
        Ok(out)
    }

    fn walk(&self, path: &str) -> Result<(u64, Inode)> {
        let mut r = self.root_ref;
        let mut inode = self.parse_inode(r)?;
        for part in path.split('/').filter(|s| !s.is_empty() && *s != ".") {
            if part == ".." {
                return Err(Error::new("squashfs: '..' must be resolved by the caller"));
            }
            if !inode.is_dir() {
                return Err(Error::new(format!("{path}: not a directory")));
            }
            let ents = self.read_dir(r)?;
            let e = ents
                .into_iter()
                .find(|e| e.name == part)
                .ok_or_else(|| Error::new(format!("{path}: no such file or directory")))?;
            r = e.r;
            inode = e.inode;
        }
        Ok((r, inode))
    }

    pub fn list(&self, path: &str) -> Result<Vec<UnifiedEntry>> {
        let (r, inode) = self.walk(path)?;
        if !inode.is_dir() {
            return Err(Error::new(format!("{path}: not a directory")));
        }
        let base = if path == "/" {
            String::new()
        } else {
            path.trim_end_matches('/').to_string()
        };
        Ok(self
            .read_dir(r)?
            .into_iter()
            .map(|e| {
                let mut u = unified(&e.inode);
                u.name = e.name.clone();
                u.path = format!("{base}/{}", e.name);
                u
            })
            .collect())
    }

    pub fn stat_entry(&self, path: &str) -> Result<UnifiedEntry> {
        let (_, inode) = self.walk(path)?;
        let mut u = unified(&inode);
        u.name = if path == "/" {
            String::new()
        } else {
            path.rsplit('/').next().unwrap_or(path).to_string()
        };
        u.path = path.to_string();
        Ok(u)
    }

    pub fn read_range(&self, path: &str, offset: u64, length: usize) -> Result<Vec<u8>> {
        let (_, inode) = self.walk(path)?;
        if matches!(inode.itype, 3 | 10) {
            return Err(Error::new(format!("{path}: is a symbolic link")));
        }
        if !matches!(inode.itype, 2 | 9) {
            return Err(Error::new(format!("{path}: not a regular file")));
        }
        if offset >= inode.size || length == 0 {
            return Ok(Vec::new());
        }
        let want = ((inode.size - offset) as usize).min(length);
        let bs = self.block_size as usize;
        let full = inode.blocks.len();
        let mut out = Vec::with_capacity(want);
        let mut pos = offset as usize;
        let end = pos + want;
        while pos < end {
            let idx = pos / bs;
            let within = pos % bs;
            let take = (bs - within).min(end - pos);
            let block = if idx < full {
                self.read_data_block(&inode, idx, bs)?
            } else {
                self.read_fragment(&inode, bs)?
            };
            if within < block.len() {
                let avail = (block.len() - within).min(take);
                out.extend_from_slice(&block[within..within + avail]);
                out.resize(out.len() + (take - avail), 0);
            } else {
                out.resize(out.len() + take, 0);
            }
            pos += take;
        }
        Ok(out)
    }

    fn read_data_block(&self, inode: &Inode, idx: usize, bs: usize) -> Result<Vec<u8>> {
        let s = inode.blocks[idx];
        if s == 0 {
            return Ok(vec![0u8; bs]);
        }
        let n = (s & BLOCK_SIZE_MASK) as usize;
        if n == 0 {
            return Ok(vec![0u8; bs]);
        }
        let raw = read_vec(&*self.dev, inode.start + inode.block_offsets[idx], n)?;
        if s & BLOCK_UNCOMPRESSED != 0 {
            Ok(raw)
        } else {
            decompress(self.compression, &raw, bs)
        }
    }

    fn read_fragment(&self, inode: &Inode, bs: usize) -> Result<Vec<u8>> {
        if inode.frag == INVALID_FRAG || inode.frag as usize >= self.frags.len() {
            return Ok(Vec::new());
        }
        let (start, size) = self.frags[inode.frag as usize];
        let n = (size & BLOCK_SIZE_MASK) as usize;
        if n == 0 {
            return Ok(Vec::new());
        }
        let raw = read_vec(&*self.dev, start, n)?;
        let data = if size & BLOCK_UNCOMPRESSED != 0 {
            raw
        } else {
            decompress(self.compression, &raw, bs)?
        };
        let off = inode.frag_off as usize;
        if off >= data.len() {
            return Ok(Vec::new());
        }
        Ok(data[off..].to_vec())
    }

    fn xattr_id(&self, index: u32) -> Result<(u64, u32, u32)> {
        if self.xattr_table == 0 || index >= self.xattr_count {
            return Err(Error::new(format!(
                "squashfs: xattr index {index} out of range (have {})",
                self.xattr_count
            )));
        }
        let entries_per_block = META_MAX / 16;
        let block_idx = index as usize / entries_per_block;
        let in_block = (index as usize % entries_per_block) * 16;
        let ptr_off = self.xattr_id_table + 16 + (block_idx as u64) * 8;
        let ptr = read_vec(&*self.dev, ptr_off, 8)?;
        let block_abs = rd_le64(&ptr, 0);
        let (blk, _) = self.raw_meta(block_abs)?;
        if in_block + 16 > blk.len() {
            return Err(Error::new("squashfs: truncated xattr id entry"));
        }
        let e = &blk[in_block..in_block + 16];
        let count = rd_le32(e, 8);
        let size = rd_le32(e, 12);
        if count as usize > MAX_XATTR_COUNT as usize || size as usize > MAX_XATTR_VALUE * 4 {
            return Err(Error::new("squashfs: implausible xattr list size"));
        }
        Ok((rd_le64(e, 0), count, size))
    }

    fn parse_xattr_entries(&self, r: u64, count: u32) -> Result<Vec<(String, Vec<u8>)>> {
        let mut cur = MetaCursor::new(self, self.xattr_table, r >> 16, (r & 0xffff) as usize)?;
        let mut out = Vec::new();
        for _ in 0..count {
            let h = cur.read(4)?;
            let typ = rd_le16(&h, 0);
            let nlen = rd_le16(&h, 2) as usize;
            if nlen == 0 || nlen > 1024 {
                return Err(Error::new("squashfs: bad xattr name length"));
            }
            let name = cur.read(nlen)?;
            let val = if typ & XATTR_VALUE_OOL != 0 {
                let hdr = cur.read(4)?;
                let vsize = rd_le32(&hdr, 0) as usize;
                if vsize != 8 {
                    return Err(Error::new("squashfs: bad out-of-line xattr reference"));
                }
                let refb = cur.read(8)?;
                let or = rd_le64(&refb, 0);
                let hdr = self.meta_read(self.xattr_table, or >> 16, (or & 0xffff) as usize, 4)?;
                let vsize = rd_le32(&hdr, 0) as usize;
                if vsize > MAX_XATTR_VALUE {
                    return Err(Error::new("squashfs: xattr value too large"));
                }
                self.meta_read(self.xattr_table, or >> 16, (or & 0xffff) as usize + 4, vsize)?
            } else {
                let hdr = cur.read(4)?;
                let vsize = rd_le32(&hdr, 0) as usize;
                if vsize > MAX_XATTR_VALUE {
                    return Err(Error::new("squashfs: xattr value too large"));
                }
                cur.read(vsize)?
            };
            let prefix = match typ & 0xff {
                0 => "user.",
                1 => "trusted.",
                2 => "security.",
                _ => continue,
            };
            let mut full = String::from(prefix);
            full.push_str(&String::from_utf8_lossy(&name));
            out.push((full, val));
        }
        Ok(out)
    }

    fn xattrs_for_inode(&self, inode: &Inode) -> Result<Vec<(String, Vec<u8>)>> {
        if inode.xattr == INVALID_XATTR || self.xattr_table == 0 {
            return Ok(Vec::new());
        }
        let (r, count, _size) = self.xattr_id(inode.xattr)?;
        if count == 0 {
            return Ok(Vec::new());
        }
        self.parse_xattr_entries(r, count)
    }

    pub fn list_xattr(&self, path: &str) -> Result<Vec<String>> {
        let (_, inode) = self.walk(path)?;
        Ok(self
            .xattrs_for_inode(&inode)?
            .into_iter()
            .map(|(n, _)| n)
            .collect())
    }

    pub fn get_xattr(&self, path: &str, name: &str) -> Result<Vec<u8>> {
        let (_, inode) = self.walk(path)?;
        for (n, v) in self.xattrs_for_inode(&inode)? {
            if n == name {
                return Ok(v);
            }
        }
        Err(Error::new(format!(
            "squashfs: xattr {name:?} not found on {path}"
        )))
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        let (_, inode) = self.walk(path)?;
        let size = inode.size as usize;
        self.read_range(path, 0, size.max(1))
    }

    fn read_ids(&self, table: u64, count: u16) -> Result<Vec<u32>> {
        let nptr = (count as usize + 2047) / 2048;
        let raw = read_vec(&*self.dev, table, nptr * 8)?;
        let mut ids = Vec::with_capacity(count as usize);
        for k in 0..nptr {
            let mut abs = rd_le64(&raw, k * 8);
            while ids.len() < count as usize {
                let (blk, next) = self.raw_meta(abs)?;
                for c in blk.chunks_exact(4) {
                    if ids.len() >= count as usize {
                        break;
                    }
                    ids.push(rd_le32(c, 0));
                }
                if blk.len() < META_MAX {
                    break;
                }
                abs = next;
            }
        }
        if ids.len() != count as usize {
            return Err(Error::new("squashfs: truncated id table"));
        }
        Ok(ids)
    }

    fn read_frags(&self, table: u64, count: u32) -> Result<Vec<(u64, u32)>> {
        let nptr = (count as usize + 511) / 512;
        let raw = read_vec(&*self.dev, table, nptr * 8)?;
        let mut out = Vec::with_capacity((count as usize).min(4096));
        for k in 0..nptr {
            let mut abs = rd_le64(&raw, k * 8);
            while out.len() < count as usize {
                let (blk, next) = self.raw_meta(abs)?;
                for e in blk.chunks_exact(16) {
                    if out.len() >= count as usize {
                        break;
                    }
                    out.push((rd_le64(e, 0), rd_le32(e, 8)));
                }
                if blk.len() < META_MAX {
                    break;
                }
                abs = next;
            }
        }
        if out.len() != count as usize {
            return Err(Error::new("squashfs: truncated fragment table"));
        }
        Ok(out)
    }

    fn raw_meta(&self, abs: u64) -> Result<(Vec<u8>, u64)> {
        let hdr = read_vec(&*self.dev, abs, 2)?;
        let h = rd_le16(&hdr, 0);
        let n = (h & 0x7fff) as usize;
        if n == 0 || n > META_MAX {
            return Err(Error::new("squashfs: bad table metadata block"));
        }
        let body = read_vec(&*self.dev, abs + 2, n)?;
        let blk = if h & 0x8000 != 0 {
            body
        } else {
            decompress(self.compression, &body, META_MAX)?
        };
        Ok((blk, abs + 2 + n as u64))
    }
}

impl Inode {
    fn is_dir(&self) -> bool {
        matches!(self.itype, 1 | 8)
    }

    /// Directory `file_size` counts three phantom bytes (`.` and `..`);
    /// the real stream length is `file_size - 3`.
    fn sys_dir_size(&mut self, file_size: u32, offset: u16) {
        self.dir_off = offset;
        self.size = file_size.saturating_sub(3) as u64;
        self.dir_size = file_size;
    }
}

fn unified(i: &Inode) -> UnifiedEntry {
    let type_bits = match i.itype {
        1 | 8 => 0o040000,
        3 | 10 => 0o120000,
        4 | 11 => 0o060000,
        5 | 12 => 0o020000,
        6 | 13 => 0o010000,
        7 | 14 => 0o140000,
        _ => 0o100000,
    };
    UnifiedEntry {
        name: String::new(),
        path: String::new(),
        is_dir: i.is_dir(),
        is_symlink: matches!(i.itype, 3 | 10),
        size: i.size,
        mode: type_bits | (i.mode & 0o7777),
        inode: i.ino,
        inode64: i.ino as u64,
        mtime: i.mtime as u64,
        link_target: i
            .target
            .as_ref()
            .map(|t| String::from_utf8_lossy(t).into_owned()),
        nlink: None,
    }
}

struct MetaCursor<'a> {
    s: &'a Squashfs,
    abs: u64,
    off: usize,
}

impl<'a> MetaCursor<'a> {
    fn new(s: &'a Squashfs, base: u64, block: u64, off: usize) -> Result<Self> {
        let abs = base
            .checked_add(block)
            .ok_or_else(|| Error::new("squashfs: bad metadata offset"))?;
        if abs >= s.dev.size() {
            return Err(Error::new("squashfs: metadata cursor outside the image"));
        }
        Ok(MetaCursor { s, abs, off })
    }

    fn read(&mut self, mut len: usize) -> Result<Vec<u8>> {
        if len > MAX_XATTR_VALUE {
            return Err(Error::new("squashfs: metadata read too large"));
        }
        let mut out = Vec::with_capacity(len.min(1 << 16));
        while len > 0 {
            let blk = self.s.meta_block(self.abs)?;
            if self.off >= blk.len() {
                if blk.len() < META_MAX {
                    return Err(Error::new("squashfs: truncated metadata stream"));
                }
                self.off -= blk.len();
                self.abs = self.s.next_meta(self.abs)?;
                continue;
            }
            let take = (blk.len() - self.off).min(len);
            out.extend_from_slice(&blk[self.off..self.off + take]);
            self.off += take;
            len -= take;
            if self.off >= blk.len() {
                if len > 0 {
                    self.abs = self.s.next_meta(self.abs)?;
                    self.off = 0;
                }
            }
        }
        Ok(out)
    }
}

fn decompress(kind: u16, src: &[u8], expected: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    if expected == 0 || expected > (1 << 20) {
        return Err(Error::new("squashfs: bad decompression size"));
    }
    let cap = (1 << 20) + 1u64;
    match kind {
        1 => {
            let mut out = Vec::with_capacity(expected.min(1 << 16));
            flate2::read::ZlibDecoder::new(src)
                .take(cap)
                .read_to_end(&mut out)?;
            if out.len() > 1 << 20 {
                return Err(Error::new("squashfs: gzip block too large"));
            }
            Ok(out)
        }
        4 => {
            let mut out = Vec::with_capacity(expected.min(1 << 16));
            xz2::read::XzDecoder::new(src).take(cap).read_to_end(&mut out)?;
            if out.len() > 1 << 20 {
                return Err(Error::new("squashfs: xz block too large"));
            }
            Ok(out)
        }
        5 => {
            let mut out = vec![0u8; expected];
            match lz4_flex::block::decompress_into(src, &mut out) {
                Ok(n) => {
                    out.truncate(n);
                    Ok(out)
                }
                Err(e) => Err(Error::new(format!("squashfs: lz4: {e}"))),
            }
        }
        6 => zstd::bulk::decompress(src, expected)
            .map_err(|e| Error::new(format!("squashfs: zstd: {e}"))),
        2 => Err(Error::new("squashfs: legacy lzma compression is not supported")),
        3 => Err(Error::new("squashfs: lzo compression is not supported")),
        other => Err(Error::new(format!("squashfs: unknown compression id {other}"))),
    }
}