// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only ext2/ext3/ext4 filesystem driver (extents + indirect blocks).

use crate::io::*;
use std::sync::Arc;

const EXT4_EXTENTS_FL: u32 = 0x0008_0000;
const S_IFMT: u16 = 0xf000;
const S_IFDIR: u16 = 0x4000;
const S_IFREG: u16 = 0x8000;
const S_IFLNK: u16 = 0xa000;

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub mode: u16,
    pub inode: u32,
    pub mtime: u32,
    /// `i_links_count`: 1 for a plain file, higher when hard linked.
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub link_target: Option<String>,
}

pub struct Ext {
    pub(crate) dev: Arc<dyn BlockDevice>,
    pub block_size: u32,
    pub inodes_count: u32,
    pub blocks_count: u64,
    pub first_data_block: u32,
    pub blocks_per_group: u32,
    pub inodes_per_group: u32,
    pub inode_size: u32,
    pub rev_level: u32,
    pub feature_compat: u32,
    pub feature_incompat: u32,
    pub feature_ro_compat: u32,
    pub volume_name: String,
    pub uuid: String,
    pub(crate) uuid_raw: [u8; 16],
    pub desc_size: u32,
    pub journal_inum: u32,
    pub(crate) desc_table_offset: u64,
    pub(crate) groups: u32,
    /// inline_data volumes keep small files inside the inode itself
    pub(crate) has_inline_data: bool,
    /// superblock asks for a journal replay after an unclean unmount
    pub(crate) needs_recovery: bool,
}

struct GroupDesc {
    inode_table: u64,
    #[allow(dead_code)]
    flags: u16,
}

/// Open options for ext2/3/4 volumes.
///
/// The default is strictly read-only: an unclean volume is *not* touched,
/// `writable()` stays false and every write is refused. Journal replay is
/// opt-in because it mutates the image.
#[derive(Clone, Copy, Debug, Default)]
pub struct OpenOptions {
    /// replay committed jbd2 transactions if the volume needs recovery
    pub replay_journal: bool,
    /// replay even when the journal checksums do not verify
    pub force: bool,
}


impl Ext {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Ext> {
        Self::open_with(dev, OpenOptions::default())
    }

    pub fn open_with(dev: Arc<dyn BlockDevice>, opts: OpenOptions) -> Result<Ext> {
        let sb = read_vec(&*dev, 1024, 1024)?;
        if rd_le16(&sb, 0x38) != 0xef53 {
            return Err(Error::new("ext: bad superblock magic"));
        }
        let inodes_count = rd_le32(&sb, 0x00);
        let blocks_count_lo = rd_le32(&sb, 0x04) as u64;
        let first_data_block = rd_le32(&sb, 0x14);
        let log_block_size = rd_le32(&sb, 0x18);
        if log_block_size > 6 {
            return Err(Error::new("ext: bad block size"));
        }
        let block_size = 1024u32 << log_block_size;
        let blocks_per_group = rd_le32(&sb, 0x20);
        let inodes_per_group = rd_le32(&sb, 0x28);
        let rev_level = rd_le32(&sb, 0x4c);
        let mut inode_size = rd_le16(&sb, 0x58) as u32;
        if rev_level == 0 {
            inode_size = 128;
        }
        // A crafted superblock can claim 0 (or a value larger than the block):
        // reading an inode then yields an empty slice and later field access
        // would panic instead of failing cleanly.
        if inode_size < 128 || inode_size > block_size || !inode_size.is_power_of_two() {
            return Err(Error::new(format!("ext: bad inode size {inode_size}")));
        }
        let feature_compat = rd_le32(&sb, 0x5c);
        let feature_incompat = rd_le32(&sb, 0x60);
        let feature_ro_compat = rd_le32(&sb, 0x64);
        let uuid = format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            sb[0x68], sb[0x69], sb[0x6a], sb[0x6b], sb[0x6c], sb[0x6d], sb[0x6e], sb[0x6f],
            sb[0x70], sb[0x71], sb[0x72], sb[0x73], sb[0x74], sb[0x75], sb[0x76], sb[0x77]
        );
        let mut uuid_raw = [0u8; 16];
        uuid_raw.copy_from_slice(&sb[0x68..0x78]);
        let vn_end = sb[0x78..0x88].iter().position(|&c| c == 0).unwrap_or(16);
        let volume_name = String::from_utf8_lossy(&sb[0x78..0x78 + vn_end]).to_string();
        let mut desc_size = 32u32;
        if feature_incompat & 0x80 != 0 {
            // 64bit
            desc_size = rd_le16(&sb, 0xfe) as u32;
            if desc_size < 64 {
                desc_size = 64;
            }
        }
        let journal_inum = rd_le32(&sb, 0xe0);
        let blocks_count = if feature_incompat & 0x80 != 0 {
            let hi = rd_le32(&sb, 0x150) as u64;
            blocks_count_lo | (hi << 32)
        } else {
            blocks_count_lo
        };
        let has_inline_data = feature_incompat & 0x8000 != 0;
        if blocks_per_group == 0 || inodes_per_group == 0 {
            return Err(Error::new("ext: bad group geometry"));
        }
        let state = rd_le16(&sb, 0x3a);
        // s_state bit 0 = cleanly unmounted, bit 1 = errors detected; anything
        // else means the journal still holds uncommitted transactions
        // kernel: EXT4_VALID_FS (bit0) clear or EXT4_ERROR_FS (bit1) set means the
        // log must be replayed; INCOMPAT_RECOVER (0x4) is set by mount until that
        // replay finishes, so it also forces recovery.
        let needs_recovery = (feature_compat & 0x4 != 0
            && (state & 0x0001 == 0 || state & 0x0002 != 0))
            || feature_incompat & 0x4 != 0;
        let groups = ((blocks_count + blocks_per_group as u64 - 1) / blocks_per_group as u64) as u32;
        let desc_table_offset = (first_data_block as u64 + 1) * block_size as u64;
        let _ = inodes_count;
        let mut ext = Ext {
            dev,
            block_size,
            inodes_count,
            blocks_count,
            first_data_block,
            blocks_per_group,
            inodes_per_group,
            inode_size,
            rev_level,
            feature_compat,
            feature_incompat,
            feature_ro_compat,
            volume_name,
            uuid,
            uuid_raw,
            desc_size,
            journal_inum,
            desc_table_offset,
            groups,
            has_inline_data,
            needs_recovery,
        };
        if ext.needs_recovery && opts.replay_journal && ext.dev.writable() {
            // offline jbd2 replay, same precondition as mount: the log holds
            // committed transactions that must land before we touch metadata.
            // Verify first: a corrupt log must not be allowed to scribble over
            // the filesystem unless the caller explicitly forces it.
            if !opts.force {
                ext.verify_journal_checksums()?;
            }
            match ext.replay_journal() {
                Ok(n) => {
                    ext.needs_recovery = false;
                    if std::env::var_os("EXT_DEBUG").is_some() {
                        eprintln!("[ext] journal replayed: {n} blocks");
                    }
                }
                Err(e) => {
                    // the caller asked for a replay; a half-written log must not
                    // be papered over with a read-only volume
                    return Err(Error::new(format!(
                        "ext: journal replay failed: {e} (image may have been partially updated)"
                    )));
                }
            }
        }
        Ok(ext)
    }

    fn group_desc(&self, group: u32) -> Result<GroupDesc> {
        if group >= self.groups {
            return Err(Error::new(format!("ext: group {group} out of range")));
        }
        let off = self.desc_table_offset + group as u64 * self.desc_size as u64;
        let b = read_vec(&*self.dev, off, self.desc_size as usize)?;
        let table_lo = rd_le32(&b, 8) as u64;
        let table_hi = if self.desc_size >= 64 {
            rd_le32(&b, 0x28) as u64
        } else {
            0
        };
        Ok(GroupDesc {
            inode_table: table_lo | (table_hi << 32),
            flags: rd_le16(&b, 0x12),
        })
    }

    pub(crate) fn inode_raw(&self, ino: u32) -> Result<Vec<u8>> {
        if ino == 0 || ino > self.inodes_count {
            return Err(Error::new(format!("ext: inode {ino} out of range")));
        }
        let group = (ino - 1) / self.inodes_per_group;
        let index = (ino - 1) % self.inodes_per_group;
        let gd = self.group_desc(group)?;
        let off = gd.inode_table * self.block_size as u64 + index as u64 * self.inode_size as u64;
        read_vec(&*self.dev, off, self.inode_size as usize)
    }

    pub(crate) fn block_map(&self, inode: &[u8], logical: u64) -> Result<Option<u64>> {
        let flags = rd_le32(inode, 32);
        if flags & EXT4_EXTENTS_FL != 0 {
            return self.extent_lookup(&inode[40..100], logical);
        }
        let ptrs: Vec<u32> = (0..15).map(|i| rd_le32(inode, 40 + i * 4)).collect();
        let per = self.block_size as u64 / 4;
        if logical < 12 {
            let p = ptrs[logical as usize];
            return Ok(if p == 0 { None } else { Some(p as u64) });
        }
        let mut l = logical - 12;
        if l < per {
            let p = ptrs[12];
            if p == 0 {
                return Ok(None);
            }
            let b = read_vec(&*self.dev, p as u64 * self.block_size as u64, self.block_size as usize)?;
            let v = rd_le32(&b, l as usize * 4);
            return Ok(if v == 0 { None } else { Some(v as u64) });
        }
        l -= per;
        if l < per * per {
            let p = ptrs[13];
            if p == 0 {
                return Ok(None);
            }
            let b = read_vec(&*self.dev, p as u64 * self.block_size as u64, self.block_size as usize)?;
            let mid = rd_le32(&b, (l / per) as usize * 4);
            if mid == 0 {
                return Ok(None);
            }
            let b2 = read_vec(&*self.dev, mid as u64 * self.block_size as u64, self.block_size as usize)?;
            let v = rd_le32(&b2, (l % per) as usize * 4);
            return Ok(if v == 0 { None } else { Some(v as u64) });
        }
        l -= per * per;
        let p = ptrs[14];
        if p == 0 {
            return Ok(None);
        }
        let b = read_vec(&*self.dev, p as u64 * self.block_size as u64, self.block_size as usize)?;
        let m1 = rd_le32(&b, (l / (per * per)) as usize * 4);
        if m1 == 0 {
            return Ok(None);
        }
        let b2 = read_vec(&*self.dev, m1 as u64 * self.block_size as u64, self.block_size as usize)?;
        let m2 = rd_le32(&b2, ((l / per) % per) as usize * 4);
        if m2 == 0 {
            return Ok(None);
        }
        let b3 = read_vec(&*self.dev, m2 as u64 * self.block_size as u64, self.block_size as usize)?;
        let v = rd_le32(&b3, (l % per) as usize * 4);
        Ok(if v == 0 { None } else { Some(v as u64) })
    }

    fn extent_lookup(&self, root: &[u8], logical: u64) -> Result<Option<u64>> {
        let mut node = root.to_vec();
        for _ in 0..8 {
            if node.len() < 12 || rd_le16(&node, 0) != 0xf30a {
                return Err(Error::new("ext: bad extent header"));
            }
            let entries = rd_le16(&node, 2) as usize;
            let depth = rd_le16(&node, 6);
            if depth == 0 {
                for i in 0..entries {
                    let o = 12 + i * 12;
                    if o + 12 > node.len() {
                        break;
                    }
                    let eb = rd_le32(&node, o) as u64;
                    let raw_len = rd_le16(&node, o + 4);
                    let len = (raw_len & 0x7fff) as u64;
                    let start = ((rd_le16(&node, o + 6) as u64) << 32) | rd_le32(&node, o + 8) as u64;
                    if logical >= eb && logical < eb + len {
                        return Ok(Some(start + (logical - eb)));
                    }
                }
                return Ok(None);
            }
            let mut next = 0u64;
            for i in 0..entries {
                // index entries are 12 bytes: ei_block, ei_leaf_lo, ei_leaf_hi, unused
                let o = 12 + i * 12;
                if o + 12 > node.len() {
                    break;
                }
                let eb = rd_le32(&node, o) as u64;
                if logical >= eb {
                    next = ((rd_le16(&node, o + 8) as u64) << 32) | rd_le32(&node, o + 4) as u64;
                } else {
                    break;
                }
            }
            if next == 0 {
                return Ok(None);
            }
            node = read_vec(&*self.dev, next * self.block_size as u64, self.block_size as usize)?;
        }
        Err(Error::new("ext: extent tree too deep"))
    }

    pub(crate) fn inode_data(&self, inode: &[u8]) -> Result<Vec<u8>> {
        let mode = rd_le16(inode, 0) & S_IFMT;
        let size = self.inode_size(inode);
        if size > (1 << 30) {
            return Err(Error::new(
                "ext: file is larger than 1 GiB; use read_range() instead of read_file()",
            ));
        }
        if mode == S_IFLNK && size <= 60 && rd_le32(inode, 28) == 0 {
            return Ok(inode[40..40 + size as usize].to_vec());
        }
        if rd_le32(inode, 32) & 0x1000_0000 != 0 {
            return self.inline_payload(inode, size);
        }
        let nblocks = (size + self.block_size as u64 - 1) / self.block_size as u64;
        let vol = self.volume_bytes();
        let mut out = Vec::with_capacity((size as usize).min(1 << 20));
        for b in 0..nblocks {
            if b * self.block_size as u64 >= vol {
                out.resize(out.len() + self.block_size as usize, 0);
                if out.len() as u64 >= size {
                    break;
                }
                continue;
            }
            match self.block_map(inode, b)? {
                Some(p) => {
                    let data = read_vec(&*self.dev, p * self.block_size as u64, self.block_size as usize)?;
                    out.extend_from_slice(&data);
                }
                None => out.resize(out.len() + self.block_size as usize, 0),
            }
            if out.len() as u64 >= size {
                break;
            }
        }
        out.truncate(size as usize);
        Ok(out)
    }

    /// Payload of an inline_data inode. As in the kernel (`ext4_read_inline_data`),
    /// the first 60 bytes live in raw i_block; anything beyond that is the
    /// "system.data" xattr, either in the inode body or in the i_file_acl block.
    fn inline_payload(&self, inode: &[u8], size: u64) -> Result<Vec<u8>> {
        let total = size as usize;
        let head = total.min(60);
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&inode[40..40 + head]);
        if total <= 60 {
            return Ok(out);
        }
        if let Some((off, len)) = self.find_system_data_ea(inode, true)? {
            let take = len.min(total - head).min(inode.len().saturating_sub(off));
            if take < total - head {
                return Err(Error::new("ext: inline data xattr is shorter than i_size"));
            }
            out.extend_from_slice(&inode[off..off + (total - head)]);
        } else if let Some((off, len)) = self.find_system_data_ea(inode, false)? {
            let acl = rd_le32(inode, 104) as u64;
            let blk = read_vec(&*self.dev, acl * self.block_size as u64, self.block_size as usize)?;
            let take = len.min(total - head).min(blk.len().saturating_sub(off));
            if take < total - head {
                return Err(Error::new("ext: inline data block is shorter than i_size"));
            }
            out.extend_from_slice(&blk[off..off + (total - head)]);
        } else {
            return Err(Error::new("ext: inline_data inode has no system.data xattr"));
        }
        out.truncate(total);
        Ok(out)
    }

    /// Locate the "system.data" extended attribute value. Returns the absolute
    /// offset of the value bytes plus its length.
    fn find_system_data_ea(&self, inode: &[u8], in_body: bool) -> Result<Option<(usize, usize)>> {
        let (entries, limit, value_base): (usize, usize, usize) = if in_body {
            let extra = rd_le16(inode, 128) as usize;
            if extra < 4 || 128 + extra + 4 > inode.len() {
                return Ok(None);
            }
            let hdr = 128 + extra;
            if rd_le32(inode, hdr) != 0xEA02_0000 {
                return Ok(None);
            }
            (hdr + 4, inode.len(), hdr + 4)
        } else {
            let acl = rd_le32(inode, 104) as u64;
            if acl == 0 {
                return Ok(None);
            }
            let blk = read_vec(&*self.dev, acl * self.block_size as u64, self.block_size as usize)?;
            if rd_le32(&blk, 0) != 0xEA02_0000 {
                return Ok(None);
            }
            return Ok(Self::scan_ea_entries(&blk, 32, blk.len(), 0));
        };
        Ok(Self::scan_ea_entries(inode, entries, limit, value_base))
    }

    fn scan_ea_entries(data: &[u8], mut pos: usize, limit: usize, value_base: usize) -> Option<(usize, usize)> {
        let limit = limit.min(data.len());
        while pos + 16 <= limit {
            let name_len = data[pos] as usize;
            let name_index = data[pos + 1];
            if name_len == 0 && name_index == 0 && rd_le32(data, pos) == 0 {
                break; // last entry
            }
            let value_offs = rd_le16(data, pos + 2) as usize;
            let value_inum = rd_le32(data, pos + 4);
            let value_size = rd_le32(data, pos + 8) as usize;
            let name_end = pos + 16 + name_len;
            if name_end > limit {
                break;
            }
            if name_index == 7 && &data[pos + 16..name_end] == b"data" && value_inum == 0 {
                let abs = value_base + value_offs;
                if abs + value_size <= limit {
                    return Some((abs, value_size));
                }
            }
            let step = (16 + name_len + 3) & !3usize;
            pos += step;
        }
        None
    }

    fn dir_entries(&self, inode: &[u8]) -> Result<Vec<(String, u32, u8)>> {
        let data = self.inode_data(inode)?;
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos + 8 <= data.len() {
            let ino = rd_le32(&data, pos);
            let rec_len = rd_le16(&data, pos + 4) as usize;
            let name_len = data[pos + 6] as usize;
            let ftype = data[pos + 7];
            if rec_len < 8 || pos + rec_len > data.len() {
                break;
            }
            if ino != 0 && name_len > 0 && pos + 8 + name_len <= data.len() {
                let name = String::from_utf8_lossy(&data[pos + 8..pos + 8 + name_len]).to_string();
                if name != "." && name != ".." {
                    out.push((name, ino, ftype));
                }
            }
            pos += rec_len;
        }
        Ok(out)
    }

    fn mk_entry(&self, name: &str, path: &str, ino: u32, ftype: u8) -> Result<Entry> {
        let raw = self.inode_raw(ino)?;
        let mode = rd_le16(&raw, 0);
        let size = rd_le32(&raw, 4) as u64 | ((rd_le32(&raw, 108) as u64) << 32);
        let is_dir = (mode & S_IFMT) == S_IFDIR || ftype == 2;
        let is_symlink = (mode & S_IFMT) == S_IFLNK || ftype == 7;
        let link_target = if is_symlink {
            self.inode_data(&raw)
                .ok()
                .map(|d| String::from_utf8_lossy(&d).to_string())
        } else {
            None
        };
        Ok(Entry {
            name: name.to_string(),
            path: path.to_string(),
            is_dir,
            is_symlink,
            size,
            mode,
            inode: ino,
            mtime: rd_le32(&raw, 16),
            nlink: rd_le16(&raw, 26) as u32,
            uid: rd_le16(&raw, 2) as u32 | ((rd_le16(&raw, 120) as u32) << 16),
            gid: rd_le16(&raw, 24) as u32 | ((rd_le16(&raw, 122) as u32) << 16),
            link_target,
        })
    }

    pub fn root_inode(&self) -> Result<u32> {
        Ok(2)
    }

    fn resolve(&self, path: &str) -> Result<u32> {
        let mut ino = 2u32;
        for part in path.split('/').filter(|s| !s.is_empty()) {
            let raw = self.inode_raw(ino)?;
            let entries = self.dir_entries(&raw)?;
            let found = entries
                .iter()
                .find(|(n, _, _)| n == part)
                .ok_or_else(|| Error::new(format!(
                    "ext4: {path}: not found (missing component {part:?})"
                )))?;
            ino = found.1;
        }
        Ok(ino)
    }

    pub fn list(&self, path: &str) -> Result<Vec<Entry>> {
        let ino = self.resolve(path)?;
        let raw = self.inode_raw(ino)?;
        if rd_le16(&raw, 0) & S_IFMT != S_IFDIR {
            return Err(Error::new(format!("ext4: {path} is not a directory")));
        }
        let base = if path == "/" { String::new() } else { path.trim_end_matches('/').to_string() };
        let mut out = Vec::new();
        for (name, child, ftype) in self.dir_entries(&raw)? {
            let p = format!("{base}/{name}");
            out.push(self.mk_entry(&name, &p, child, ftype)?);
        }
        Ok(out)
    }

    /// Logical size of an inode. It may exceed the volume (a legal sparse
    /// file); reads past the last volume block return zeros instead of being
    /// silently truncated, so `stat().size` and `read_range()` agree.
    pub(crate) fn inode_size(&self, inode: &[u8]) -> u64 {
        rd_le32(inode, 4) as u64 | ((rd_le32(inode, 108) as u64) << 32)
    }

    fn volume_bytes(&self) -> u64 {
        self.blocks_count.saturating_mul(self.block_size as u64)
    }

    /// Read `len` bytes at `offset` without materialising the whole file: only
    /// the blocks covering the requested range are fetched.
    pub(crate) fn inode_read_range(&self, inode: &[u8], offset: u64, len: usize) -> Result<Vec<u8>> {
        let mode = rd_le16(inode, 0) & S_IFMT;
        let size = self.inode_size(inode);
        if len == 0 || offset >= size {
            return Ok(Vec::new());
        }
        let n = ((size - offset) as usize).min(len);
        if mode == S_IFLNK && size <= 60 && rd_le32(inode, 28) == 0 {
            let start = 40 + offset as usize;
            return Ok(inode[start..start + n].to_vec());
        }
        if rd_le32(inode, 32) & 0x1000_0000 != 0 {
            let all = self.inline_payload(inode, size)?;
            let start = offset as usize;
            let end = (start + n).min(all.len());
            return Ok(all[start.min(end)..end].to_vec());
        }
        let bs = self.block_size as u64;
        let end = offset + n as u64;
        let vol = self.volume_bytes();
        let mut out = Vec::with_capacity(n);
        let mut pos = offset;
        while pos < end {
            let lb = pos / bs;
            let within = (pos % bs) as usize;
            let take = ((bs - within as u64).min(end - pos)) as usize;
            if pos >= vol {
                out.resize(out.len() + take, 0);
                pos += take as u64;
                continue;
            }
            match self.block_map(inode, lb)? {
                Some(p) => {
                    let data = read_vec(&*self.dev, p * bs + within as u64, take)?;
                    out.extend_from_slice(&data);
                }
                None => out.resize(out.len() + take, 0),
            }
            pos += take as u64;
        }
        out.truncate(n);
        Ok(out)
    }

    pub fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        let ino = self.resolve(path)?;
        let raw = self.inode_raw(ino)?;
        if rd_le16(&raw, 0) & S_IFMT == S_IFDIR {
            return Err(Error::new(format!("ext4: {path} is a directory")));
        }
        self.inode_read_range(&raw, offset, len)
    }

    pub fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        let ino = self.resolve(path)?;
        let raw = self.inode_raw(ino)?;
        if rd_le16(&raw, 0) & S_IFMT == S_IFDIR {
            return Err(Error::new(format!("ext4: {path} is a directory")));
        }
        self.inode_data(&raw)
    }

    pub fn stat(&self, path: &str) -> Result<Entry> {
        let ino = self.resolve(path)?;
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        let raw = self.inode_raw(ino)?;
        let mode = rd_le16(&raw, 0);
        let ftype = match mode & S_IFMT {
            S_IFDIR => 2,
            S_IFREG => 1,
            S_IFLNK => 7,
            _ => 0,
        };
        self.mk_entry(&name, path, ino, ftype)
    }

    pub fn info(&self) -> Vec<(String, String)> {
        let mut v = vec![
            ("type".into(), self.fs_type_name().to_string()),
            (
                "block_size".into(),
                self.block_size.to_string(),
            ),
            ("inode_size".into(), self.inode_size.to_string()),
            ("inodes_count".into(), self.inodes_count.to_string()),
            ("blocks_count".into(), self.blocks_count.to_string()),
            ("blocks_per_group".into(), self.blocks_per_group.to_string()),
            ("inodes_per_group".into(), self.inodes_per_group.to_string()),
            ("groups".into(), self.groups.to_string()),
            ("rev_level".into(), self.rev_level.to_string()),
            ("volume_name".into(), self.volume_name.clone()),
            ("uuid".into(), self.uuid.clone()),
            ("feature_compat".into(), format!("{:#x}", self.feature_compat)),
            ("feature_incompat".into(), format!("{:#x}", self.feature_incompat)),
            ("feature_ro_compat".into(), format!("{:#x}", self.feature_ro_compat)),
            ("has_extents".into(), (self.feature_incompat & 0x40 != 0).to_string()),
            ("is_64bit".into(), (self.feature_incompat & 0x80 != 0).to_string()),
            ("has_journal".into(), (self.feature_compat & 0x4 != 0).to_string()),
            ("has_inline_data".into(), self.has_inline_data.to_string()),
            ("journal_inode".into(), self.journal_inum.to_string()),
        ];
        if self.block_size > 0 {
            v.push((
                "volume_bytes".into(),
                (self.blocks_count * self.block_size as u64).to_string(),
            ));
        }
        v
    }

    fn fs_type_name(&self) -> &'static str {
        if self.feature_incompat & 0x40 != 0 || self.feature_incompat & 0x80 != 0 || self.feature_ro_compat & 0x8 != 0 {
            "ext4"
        } else if self.feature_compat & 0x4 != 0 {
            "ext3"
        } else {
            "ext2"
        }
    }
}
