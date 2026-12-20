// SPDX-License-Identifier: GPL-2.0-or-later
//! ext2/3/4 write support: create files and directories, rewrite contents,
//! unlink. Metadata checksums (crc32c) are maintained so that `e2fsck -fn`
//! stays clean. Writes go straight to the image (no journal transaction).

use super::ext::Ext;
use crate::io::*;

const S_IFDIR: u16 = 0x4000;
const S_IFREG: u16 = 0x8000;
const S_IFLNK: u16 = 0xa000;
const S_IFMT: u16 = 0xf000;
const XATTR_MAGIC: u32 = 0xEA02_0000;
const EXT4_EXTENTS_FL: u32 = 0x0008_0000;
const INCOMPAT_64BIT: u32 = 0x80;
const RO_COMPAT_GDT_CSUM: u32 = 0x10;
const RO_COMPAT_METADATA_CSUM: u32 = 0x400;

pub(crate) fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82f6_3b78
            } else {
                crc >> 1
            };
        }
    }
    crc
}

fn wr32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn now() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

enum DirChange<'a> {
    Insert(&'a str, u32, u8),
    Remove(&'a str),
}

impl Ext {
    fn metadata_csum(&self) -> bool {
        self.feature_ro_compat & RO_COMPAT_METADATA_CSUM != 0
    }

    fn tail_size(&self) -> usize {
        if self.metadata_csum() {
            12
        } else {
            0
        }
    }

    fn csum_seed(&self) -> u32 {
        crc32c(!0u32, &self.uuid_raw)
    }

    pub fn writable(&self) -> bool {
        self.check_writable().is_ok()
    }

    /// The one and only write gate: `writable()` is just this check.
    fn check_writable(&self) -> Result<()> {
        if !self.dev.writable() {
            return Err(Error::new("ext: image is read-only"));
        }
        if self.needs_recovery {
            return Err(Error::new(
                "ext: journal needs recovery (unclean unmount); open with replay_journal to replay it",
            ));
        }
        if self.feature_incompat & 0x10 != 0 {
            return Err(Error::new("ext: meta_bg volumes are not supported for writing"));
        }
        if self.feature_ro_compat & 0x200 != 0 {
            return Err(Error::new("ext: bigalloc volumes are not supported for writing"));
        }
        if self.feature_ro_compat & RO_COMPAT_GDT_CSUM != 0 && !self.metadata_csum() {
            return Err(Error::new(
                "ext: writing to uninit_bg/gdt_csum volumes without metadata_csum is not supported",
            ));
        }
        Ok(())
    }

    /// Remove the "system.data" xattr that holds the tail of an inline payload.
    /// Values are repacked from the end of the inode body, exactly like
    /// `ext4_xattr_set_entry()` does when it deletes an inode-body entry.
    fn drop_inline_xattr(&self, inode: &mut [u8]) -> Result<()> {
        let isz = self.inode_size as usize;
        // 1) external xattr block (i_file_acl) holding the value
        let acl = rd_le32(inode, 104) as u64;
        if acl != 0 {
            let blk = self.read_block(acl)?;
            let refcount = rd_le32(&blk, 4);
            if refcount > 1 {
                return Err(Error::new(
                    "ext: inline data shares an xattr block with other inodes; refusing to convert (run e2fsck first)",
                ));
            }
            // The block is normally owned by this inode alone, but it may also
            // carry unrelated attributes (e.g. security.selinux). Those must
            // not be dropped with the inline-data entry, so refuse instead of
            // freeing the whole block behind the caller's back.
            let others = Self::xattr_block_entries(&blk)?
                .into_iter()
                .filter(|(index, name, _)| !(*index == 7 && name.as_slice() == b"data"))
                .count();
            if others > 0 {
                return Err(Error::new(
                    "ext: inline data shares an xattr block with other attributes; refusing to convert and drop them",
                ));
            }
            self.free_blocks(&[acl])?;
            inode[104..108].fill(0);
        }
        // 2) inode-body xattr area
        let extra = rd_le16(inode, 128) as usize;
        if extra < 4 || 128 + extra + 4 > isz {
            return Ok(());
        }
        let hdr = 128 + extra;
        if rd_le32(inode, hdr) != 0xEA02_0000 {
            return Ok(());
        }
        let first = hdr + 4;
        let mut kept: Vec<(u8, Vec<u8>, Vec<u8>)> = Vec::new();
        let mut pos = first;
        while pos + 16 <= isz {
            let name_len = inode[pos] as usize;
            let name_index = inode[pos + 1];
            if name_len == 0 && name_index == 0 && rd_le32(inode, pos) == 0 {
                break;
            }
            if pos + 16 + name_len > isz {
                return Err(Error::new("ext: malformed inode xattr entry"));
            }
            let value_offs = rd_le16(inode, pos + 2) as usize;
            let value_inum = rd_le32(inode, pos + 4);
            let value_size = rd_le32(inode, pos + 8) as usize;
            if value_inum != 0 {
                return Err(Error::new(
                    "ext: xattr value stored in a separate inode is not supported",
                ));
            }
            let name = inode[pos + 16..pos + 16 + name_len].to_vec();
            let abs = first + value_offs;
            let value = if value_size > 0 && abs + value_size <= isz {
                inode[abs..abs + value_size].to_vec()
            } else {
                Vec::new()
            };
            if !(name_index == 7 && name == b"data") {
                kept.push((name_index, name, value));
            }
            pos += (16 + name_len + 3) & !3;
        }
        // repack entries + values from scratch
        inode[first..isz].fill(0);
        if kept.is_empty() {
            inode[hdr..hdr + 4].fill(0);
            return Ok(());
        }
        let mut cur = isz;
        let mut p = first;
        for (name_index, name, value) in &kept {
            // e2fsprogs/kernel place values with EXT4_XATTR_SIZE(), i.e. the
            // size rounded up to 4; without the rounding e_value_offs lands on
            // a 2-byte boundary and e2fsck reports an allocation collision.
            let size = (value.len() + 3) & !3;
            cur = cur.checked_sub(size).ok_or_else(|| Error::new("ext: xattrs do not fit in the inode"))?;
            let offs = cur - first;
            inode[p] = name.len() as u8;
            inode[p + 1] = *name_index;
            inode[p + 2..p + 4].copy_from_slice(&(offs as u16).to_le_bytes());
            inode[p + 4..p + 8].fill(0);
            inode[p + 8..p + 12].copy_from_slice(&(value.len() as u32).to_le_bytes());
            inode[p + 12..p + 16].fill(0);
            inode[p + 16..p + 16 + name.len()].copy_from_slice(name);
            inode[cur..cur + value.len()].copy_from_slice(value);
            p += (16 + name.len() + 3) & !3;
            if p > cur {
                return Err(Error::new("ext: xattrs do not fit in the inode"));
            }
        }
        // 4-byte zero terminator is already there thanks to the fill above
        Ok(())
    }

    /// Parse the entries of an external xattr block (32-byte header).
    fn xattr_block_entries(blk: &[u8]) -> Result<Vec<(u8, Vec<u8>, Vec<u8>)>> {
        const HDR: usize = 32;
        let mut out = Vec::new();
        let first = HDR;
        let mut pos = first;
        while pos + 16 <= blk.len() {
            let name_len = blk[pos] as usize;
            let name_index = blk[pos + 1];
            if name_len == 0 && name_index == 0 && rd_le32(blk, pos) == 0 {
                break;
            }
            if pos + 16 + name_len > blk.len() {
                return Err(Error::new("ext: malformed xattr block entry"));
            }
            let value_offs = rd_le16(blk, pos + 2) as usize;
            let value_inum = rd_le32(blk, pos + 4);
            let value_size = rd_le32(blk, pos + 8) as usize;
            if value_inum != 0 {
                return Err(Error::new(
                    "ext: xattr value stored in a separate inode is not supported",
                ));
            }
            let name = blk[pos + 16..pos + 16 + name_len].to_vec();
            let abs = first + value_offs;
            let value = if value_size > 0 && abs + value_size <= blk.len() {
                blk[abs..abs + value_size].to_vec()
            } else {
                Vec::new()
            };
            out.push((name_index, name, value));
            pos += (16 + name_len + 3) & !3;
        }
        Ok(out)
    }

    fn block_off(&self, b: u64) -> u64 {
        b * self.block_size as u64
    }

    fn read_block(&self, b: u64) -> Result<Vec<u8>> {
        read_vec(&*self.dev, self.block_off(b), self.block_size as usize)
    }

    fn write_block(&self, b: u64, data: &[u8]) -> Result<()> {
        if data.len() != self.block_size as usize {
            return Err(Error::new("ext: bad block write size"));
        }
        self.dev.write_at(data, self.block_off(b))
    }

    fn read_sb(&self) -> Result<Vec<u8>> {
        read_vec(&*self.dev, 1024, 1024)
    }

    fn save_sb(&self, sb: &mut [u8]) -> Result<()> {
        if self.metadata_csum() {
            let c = crc32c(!0u32, &sb[..0x3fc]);
            sb[0x3fc..0x400].copy_from_slice(&c.to_le_bytes());
        }
        self.dev.write_at(&sb[..1024], 1024)
    }

    fn gd_off(&self, g: u32) -> u64 {
        self.desc_table_offset + g as u64 * self.desc_size as u64
    }

    fn read_gd(&self, g: u32) -> Result<Vec<u8>> {
        read_vec(&*self.dev, self.gd_off(g), self.desc_size as usize)
    }

    fn save_gd(&self, g: u32, gd: &mut [u8]) -> Result<()> {
        if self.metadata_csum() {
            // e2fsprogs: crc32c(seed, group) then the whole descriptor with
            // bg_checksum zeroed.
            gd[0x1e..0x20].copy_from_slice(&[0, 0]);
            let mut c = crc32c(self.csum_seed(), &g.to_le_bytes());
            c = crc32c(c, &gd[..self.desc_size as usize]);
            gd[0x1e..0x20].copy_from_slice(&((c & 0xffff) as u16).to_le_bytes());
        }
        self.dev.write_at(gd, self.gd_off(g))
    }

    fn gd_u32(&self, gd: &[u8], lo: usize, hi: usize) -> u64 {
        let mut v = rd_le32(gd, lo) as u64;
        if self.desc_size >= 64 && hi + 4 <= gd.len() {
            v |= (rd_le32(gd, hi) as u64) << 32;
        }
        v
    }

    #[allow(dead_code)]
    fn gd_set32(&self, gd: &mut [u8], lo: usize, hi: usize, v: u64) {
        gd[lo..lo + 4].copy_from_slice(&(v as u32).to_le_bytes());
        if self.desc_size >= 64 && hi + 4 <= gd.len() {
            gd[hi..hi + 4].copy_from_slice(&((v >> 32) as u32).to_le_bytes());
        }
    }

    fn gd_free_blocks(&self, gd: &[u8]) -> u64 {
        let lo = rd_le16(gd, 0x0c) as u64;
        let hi = if self.desc_size >= 64 { rd_le16(gd, 0x2c) as u64 } else { 0 };
        lo | (hi << 16)
    }

    fn gd_set_free_blocks(&self, gd: &mut [u8], v: u64) {
        gd[0x0c..0x0e].copy_from_slice(&(v as u16).to_le_bytes());
        if self.desc_size >= 64 {
            gd[0x2c..0x2e].copy_from_slice(&((v >> 16) as u16).to_le_bytes());
        }
    }

    fn gd_free_inodes(&self, gd: &[u8]) -> u64 {
        let lo = rd_le16(gd, 0x0e) as u64;
        let hi = if self.desc_size >= 64 { rd_le16(gd, 0x2e) as u64 } else { 0 };
        lo | (hi << 16)
    }

    fn gd_set_free_inodes(&self, gd: &mut [u8], v: u64) {
        gd[0x0e..0x10].copy_from_slice(&(v as u16).to_le_bytes());
        if self.desc_size >= 64 {
            gd[0x2e..0x30].copy_from_slice(&((v >> 16) as u16).to_le_bytes());
        }
    }

    fn gd_itable_unused(&self, gd: &[u8]) -> u64 {
        let lo = rd_le16(gd, 0x1c) as u64;
        let hi = if self.desc_size >= 64 { rd_le16(gd, 0x32) as u64 } else { 0 };
        lo | (hi << 16)
    }

    fn gd_set_itable_unused(&self, gd: &mut [u8], v: u64) {
        gd[0x1c..0x1e].copy_from_slice(&(v as u16).to_le_bytes());
        if self.desc_size >= 64 {
            gd[0x32..0x34].copy_from_slice(&((v >> 16) as u16).to_le_bytes());
        }
    }

    fn gd_used_dirs(&self, gd: &[u8]) -> u64 {
        let lo = rd_le16(gd, 0x10) as u64;
        let hi = if self.desc_size >= 64 { rd_le16(gd, 0x30) as u64 } else { 0 };
        lo | (hi << 16)
    }

    fn gd_set_used_dirs(&self, gd: &mut [u8], v: u64) {
        gd[0x10..0x12].copy_from_slice(&(v as u16).to_le_bytes());
        if self.desc_size >= 64 {
            gd[0x30..0x32].copy_from_slice(&((v >> 16) as u16).to_le_bytes());
        }
    }

    fn sb_set_free_blocks(&self, sb: &mut [u8], v: u64) {
        sb[0x0c..0x10].copy_from_slice(&(v as u32).to_le_bytes());
        if self.feature_incompat & INCOMPAT_64BIT != 0 {
            sb[0x158..0x15c].copy_from_slice(&((v >> 32) as u32).to_le_bytes());
        }
    }

    fn sb_free_blocks(&self, sb: &[u8]) -> u64 {
        let mut v = rd_le32(sb, 0x0c) as u64;
        if self.feature_incompat & INCOMPAT_64BIT != 0 {
            v |= (rd_le32(sb, 0x158) as u64) << 32;
        }
        v
    }

    fn sb_free_inodes(&self, sb: &[u8]) -> u64 {
        rd_le32(sb, 0x10) as u64
    }

    fn sb_set_free_inodes(&self, sb: &mut [u8], v: u64) {
        sb[0x10..0x14].copy_from_slice(&(v as u32).to_le_bytes());
    }

    fn read_bitmap(&self, blk: u64, bytes: usize) -> Result<Vec<u8>> {
        read_vec(&*self.dev, self.block_off(blk), bytes)
    }

    fn save_block_bitmap(&self, g: u32, gd: &mut [u8], bmp: &[u8]) -> Result<()> {
        let blk = self.gd_u32(gd, 0x00, 0x20);
        self.dev.write_at(bmp, self.block_off(blk))?;
        if self.metadata_csum() {
            let c = crc32c(self.csum_seed(), bmp);
            gd[0x18..0x1a].copy_from_slice(&((c & 0xffff) as u16).to_le_bytes());
            if self.desc_size >= 64 {
                gd[0x38..0x3a].copy_from_slice(&((c >> 16) as u16).to_le_bytes());
            }
        }
        self.save_gd(g, gd)
    }

    fn save_inode_bitmap(&self, g: u32, gd: &mut [u8], bmp: &[u8]) -> Result<()> {
        let blk = self.gd_u32(gd, 0x04, 0x24);
        self.dev.write_at(bmp, self.block_off(blk))?;
        if self.metadata_csum() {
            let c = crc32c(self.csum_seed(), bmp);
            gd[0x1a..0x1c].copy_from_slice(&((c & 0xffff) as u16).to_le_bytes());
            if self.desc_size >= 64 {
                gd[0x3a..0x3c].copy_from_slice(&((c >> 16) as u16).to_le_bytes());
            }
        }
        self.save_gd(g, gd)
    }


    fn gd_flags(&self, gd: &[u8]) -> u16 {
        rd_le16(gd, 0x12)
    }

    fn gd_set_flags(&self, gd: &mut [u8], v: u16) {
        gd[0x12..0x14].copy_from_slice(&v.to_le_bytes());
    }

    /// sparse_super: group 0, 1 and powers of 3/5/7 carry a superblock copy
    fn has_super(&self, g: u32) -> bool {
        if self.feature_ro_compat & 0x1 == 0 {
            return true;
        }
        fn pow(mut n: u32, b: u32) -> bool {
            while n % b == 0 {
                n /= b;
            }
            n == 1
        }
        g == 0 || g == 1 || pow(g, 3) || pow(g, 5) || pow(g, 7)
    }

    fn gdt_blocks(&self) -> u64 {
        let bytes = self.groups as u64 * self.desc_size as u64;
        (bytes + self.block_size as u64 - 1) / self.block_size as u64
    }

    /// ext4_init_block_bitmap(): a BLOCK_UNINIT group has no valid on-disk block
    /// bitmap, so build it from the group's own metadata layout before use.
    fn init_block_bitmap(&self, g: u32, gd: &mut [u8]) -> Result<Vec<u8>> {
        let bs = self.block_size as usize;
        let mut bmp = vec![0u8; bs];
        let start = self.group_start(g);
        let nblocks = self.group_blocks(g);
        let mut meta: Vec<u64> = Vec::new();
        if self.has_super(g) {
            let gdt = self.gdt_blocks();
            meta.push(start);
            for i in 1..=gdt {
                meta.push(start + i);
            }
            let sb = self.read_sb()?;
            let reserved = rd_le16(&sb, 0xce) as u64;
            for i in 0..reserved {
                meta.push(start + 1 + gdt + i);
            }
        }
        meta.push(self.gd_u32(gd, 0x00, 0x20));
        meta.push(self.gd_u32(gd, 0x04, 0x24));
        let itable = self.gd_u32(gd, 0x08, 0x28);
        let per_block = bs / self.inode_size as usize;
        let itable_blocks = ((self.inodes_per_group as u64 + per_block as u64 - 1) / per_block as u64).max(1);
        for i in 0..itable_blocks {
            meta.push(itable + i);
        }
        let mut used = 0u64;
        for b in meta {
            if b >= start && b < start + nblocks {
                let i = (b - start) as usize;
                if bmp[i / 8] & (1 << (i % 8)) == 0 {
                    bmp[i / 8] |= 1 << (i % 8);
                    used += 1;
                }
            }
        }
        for i in nblocks as usize..bs * 8 {
            bmp[i / 8] |= 1 << (i % 8);
        }
        self.gd_set_free_blocks(gd, nblocks.saturating_sub(used));
        let flags = self.gd_flags(gd) & !0x2;
        self.gd_set_flags(gd, flags);
        self.save_block_bitmap(g, gd, &bmp)?;
        Ok(bmp)
    }

    /// ext4_init_inode_bitmap(): same idea for INODE_UNINIT groups.
    fn init_inode_bitmap(&self, g: u32, gd: &mut [u8]) -> Result<Vec<u8>> {
        let ipg = self.inodes_per_group as usize;
        let bytes = ((ipg + 7) / 8).max(1);
        let mut bmp = vec![0u8; bytes];
        if g == 0 {
            let sb = self.read_sb()?;
            let first_ino = (rd_le16(&sb, 0x54) as usize).max(1);
            for i in 0..first_ino.min(ipg) {
                bmp[i / 8] |= 1 << (i % 8);
            }
        }
        for i in ipg..bytes * 8 {
            bmp[i / 8] |= 1 << (i % 8);
        }
        let used: u64 = bmp.iter().map(|b| b.count_ones() as u64).sum();
        self.gd_set_free_inodes(gd, ipg as u64 - used);
        self.gd_set_itable_unused(gd, ipg as u64 - used);
        let flags = self.gd_flags(gd) & !0x1;
        self.gd_set_flags(gd, flags);
        self.save_inode_bitmap(g, gd, &bmp)?;
        Ok(bmp)
    }

    fn block_bitmap_for(&self, g: u32, gd: &mut [u8]) -> Result<Vec<u8>> {
        if self.gd_flags(gd) & 0x2 != 0 {
            self.init_block_bitmap(g, gd)
        } else {
            self.read_bitmap(self.gd_u32(gd, 0x00, 0x20), self.block_size as usize)
        }
    }

    fn inode_bitmap_for(&self, g: u32, gd: &mut [u8]) -> Result<Vec<u8>> {
        let bytes = ((self.inodes_per_group as usize + 7) / 8).max(1);
        if self.gd_flags(gd) & 0x1 != 0 {
            self.init_inode_bitmap(g, gd)
        } else {
            self.read_bitmap(self.gd_u32(gd, 0x04, 0x24), bytes)
        }
    }

    fn group_start(&self, g: u32) -> u64 {
        self.first_data_block as u64 + g as u64 * self.blocks_per_group as u64
    }

    fn group_blocks(&self, g: u32) -> u64 {
        let start = self.group_start(g);
        self.blocks_count.saturating_sub(start).min(self.blocks_per_group as u64)
    }

    fn alloc_blocks(&self, count: u64) -> Result<Vec<u64>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut sb = self.read_sb()?;
        let mut got: Vec<u64> = Vec::new();
        let mut free_total = self.sb_free_blocks(&sb);
        for g in 0..self.groups {
            if got.len() as u64 >= count {
                break;
            }
            let mut gd = self.read_gd(g)?;
            let nblocks = self.group_blocks(g);
            let mut bmp = self.block_bitmap_for(g, &mut gd)?;
            let mut changed = false;
            let mut free_here = self.gd_free_blocks(&gd);
            let mut i = 0u64;
            while i < nblocks && (got.len() as u64) < count {
                let bit = i as usize;
                let byte = bit / 8;
                if byte >= bmp.len() {
                    break;
                }
                if bmp[byte] & (1 << (bit % 8)) == 0 {
                    // grow a run of free bits
                    let start = i;
                    let mut run = 0u64;
                    while i < nblocks && got.len() as u64 + run < count {
                        let b = (i / 8) as usize;
                        if b >= bmp.len() || bmp[b] & (1 << (i % 8)) != 0 {
                            break;
                        }
                        run += 1;
                        i += 1;
                    }
                    if run == 0 {
                        i += 1;
                        continue;
                    }
                    for k in 0..run {
                        let bb = ((start + k) / 8) as usize;
                        bmp[bb] |= 1 << ((start + k) % 8);
                        got.push(self.group_start(g) + start + k);
                    }
                    free_here = free_here.saturating_sub(run);
                    free_total = free_total.saturating_sub(run);
                    changed = true;
                } else {
                    i += 1;
                }
            }
            if changed {
                self.gd_set_free_blocks(&mut gd, free_here);
                self.save_block_bitmap(g, &mut gd, &bmp)?;
            }
        }
        if got.len() as u64 != count {
            // roll back: the bitmap already marks these as used, so leaving them
            // behind would leak blocks that no inode points at
            if !got.is_empty() {
                // the superblock was never decremented on this path, so the
                // rollback must leave it alone or the free count doubles
                self.free_blocks_opts(&got, false)?;
            }
            return Err(Error::new(format!(
                "ext: not enough free blocks (wanted {count}, got {})",
                got.len()
            )));
        }
        if std::env::var_os("EXT_DEBUG").is_some() {
            eprintln!("[ext] alloc {:?} -> {:?}", count, got);
        }
        // zero the freshly allocated blocks
        let zeros = vec![0u8; self.block_size as usize];
        for b in &got {
            if let Err(e) = self.write_block(*b, &zeros) {
                let _ = self.free_blocks_opts(&got, false);
                return Err(e);
            }
        }
        self.sb_set_free_blocks(&mut sb, free_total);
        self.save_sb(&mut sb)?;
        Ok(got)
    }

    fn free_blocks(&self, blocks: &[u64]) -> Result<()> {
        self.free_blocks_opts(blocks, true)
    }

    /// Release `blocks` back to the bitmaps.
    ///
    /// `update_sb` must be false when undoing an allocation that never reached
    /// `sb_set_free_blocks`: the superblock still holds the pre-allocation
    /// count, so adding to it would count the blocks twice.
    fn free_blocks_opts(&self, blocks: &[u64], update_sb: bool) -> Result<()> {
        if blocks.is_empty() {
            return Ok(());
        }
        if std::env::var_os("EXT_DEBUG").is_some() {
            eprintln!("[ext] free {:?}", blocks);
        }
        let mut sb = self.read_sb()?;
        let mut free_total = self.sb_free_blocks(&sb);
        let mut per_group: std::collections::BTreeMap<u32, Vec<u64>> = Default::default();
        for b in blocks {
            if *b < self.first_data_block as u64 || *b >= self.blocks_count {
                continue;
            }
            let g = ((*b - self.first_data_block as u64) / self.blocks_per_group as u64) as u32;
            per_group.entry(g).or_default().push(*b);
        }
        for (g, list) in per_group {
            let mut gd = self.read_gd(g)?;
            let mut bmp = self.block_bitmap_for(g, &mut gd)?;
            let mut free_here = self.gd_free_blocks(&gd);
            for b in &list {
                let idx = (b - self.group_start(g)) as usize;
                let byte = idx / 8;
                if byte < bmp.len() && bmp[byte] & (1 << (idx % 8)) != 0 {
                    bmp[byte] &= !(1 << (idx % 8));
                    free_here += 1;
                    free_total += 1;
                }
            }
            self.gd_set_free_blocks(&mut gd, free_here);
            self.save_block_bitmap(g, &mut gd, &bmp)?;
        }
        if update_sb {
            self.sb_set_free_blocks(&mut sb, free_total);
            self.save_sb(&mut sb)?;
        }
        Ok(())
    }

    fn alloc_inode(&self, is_dir: bool) -> Result<u32> {
        let mut sb = self.read_sb()?;
        let mut free_total = self.sb_free_inodes(&sb);
        for g in 0..self.groups {
            let mut gd = self.read_gd(g)?;
            if std::env::var_os("EXT_DEBUG").is_some() {
                eprintln!("[ext] inode alloc group {} gd_free={}", g, self.gd_free_inodes(&gd));
            }
            let mut bmp = self.inode_bitmap_for(g, &mut gd)?;
            for bit in 0..self.inodes_per_group as usize {
                let byte = bit / 8;
                if byte >= bmp.len() {
                    break;
                }
                if bmp[byte] & (1 << (bit % 8)) == 0 {
                    let ino = g * self.inodes_per_group + bit as u32 + 1;
                    if ino > self.inodes_count {
                        break;
                    }
                    bmp[byte] |= 1 << (bit % 8);
                    let mut free_here = self.gd_free_inodes(&gd);
                    free_here = free_here.saturating_sub(1);
                    self.gd_set_free_inodes(&mut gd, free_here);
                    if is_dir {
                        let d = self.gd_used_dirs(&gd) + 1;
                        self.gd_set_used_dirs(&mut gd, d);
                    }
                    // keep the "unused inode table tail" hint in range
                    let unused = (self.inodes_per_group as u64) - (bit as u64 + 1);
                    if unused < self.gd_itable_unused(&gd) {
                        self.gd_set_itable_unused(&mut gd, unused);
                    }
                    self.save_inode_bitmap(g, &mut gd, &bmp)?;
                    free_total = free_total.saturating_sub(1);
                    self.sb_set_free_inodes(&mut sb, free_total);
                    self.save_sb(&mut sb)?;
                    // wipe the inode
                    let zero = vec![0u8; self.inode_size as usize];
                    self.write_inode_raw(ino, &zero)?;
                    return Ok(ino);
                }
            }
        }
        Err(Error::new("ext: no free inodes"))
    }

    fn free_inode(&self, ino: u32) -> Result<()> {
        let mut sb = self.read_sb()?;
        let g = (ino - 1) / self.inodes_per_group;
        let bit = ((ino - 1) % self.inodes_per_group) as usize;
        let mut gd = self.read_gd(g)?;
        let mut bmp = self.inode_bitmap_for(g, &mut gd)?;
        let byte = bit / 8;
        if byte < bmp.len() {
            bmp[byte] &= !(1 << (bit % 8));
        }
        let mut free_here = self.gd_free_inodes(&gd) + 1;
        let is_dir = self.inode_raw(ino).map(|r| rd_le16(&r, 0) & S_IFDIR as u16 != 0).unwrap_or(false);
        if is_dir {
            let d = self.gd_used_dirs(&gd).saturating_sub(1);
            self.gd_set_used_dirs(&mut gd, d);
        }
        self.gd_set_free_inodes(&mut gd, free_here);
        let _ = &mut free_here;
        self.save_inode_bitmap(g, &mut gd, &bmp)?;
        let ft = self.sb_free_inodes(&sb) + 1;
        self.sb_set_free_inodes(&mut sb, ft);
        self.save_sb(&mut sb)?;
        Ok(())
    }

    fn inode_off(&self, ino: u32) -> Result<u64> {
        let g = (ino - 1) / self.inodes_per_group;
        let idx = (ino - 1) % self.inodes_per_group;
        let gd = self.read_gd(g)?;
        let table = self.gd_u32(&gd, 0x08, 0x28);
        Ok(self.block_off(table) + idx as u64 * self.inode_size as u64)
    }

    fn write_inode_raw(&self, ino: u32, raw: &[u8]) -> Result<()> {
        self.dev.write_at(raw, self.inode_off(ino)?)
    }

    pub(crate) fn write_inode(&self, ino: u32, inode: &mut [u8]) -> Result<()> {
        if self.metadata_csum() {
            inode[0x7c] = 0;
            inode[0x7d] = 0;
            if inode.len() >= 0x80 {
                inode[0x7e] = 0;
                inode[0x7f] = 0;
            }
            // e2fsprogs: crc32c(seed, ino) -> crc32c(·, generation) -> whole inode
            // with both checksum fields zeroed.
            let has_hi = inode.len() > 128 && rd_le16(inode, 0x80) as usize >= 4;
            inode[0x7c..0x7e].copy_from_slice(&[0, 0]);
            if has_hi {
                inode[0x82..0x84].copy_from_slice(&[0, 0]);
            }
            let mut c = crc32c(self.csum_seed(), &ino.to_le_bytes());
            c = crc32c(c, &inode[100..104]);
            c = crc32c(c, inode);
            inode[0x7c..0x7e].copy_from_slice(&((c & 0xffff) as u16).to_le_bytes());
            if has_hi {
                inode[0x82..0x84].copy_from_slice(&((c >> 16) as u16).to_le_bytes());
            }
        }
        self.write_inode_raw(ino, inode)
    }

    fn inode_blocks(&self, inode: &[u8]) -> Result<Vec<u64>> {
        let mut out = Vec::new();
        let flags = rd_le32(inode, 32);
        if flags & EXT4_EXTENTS_FL != 0 {
            let mut stack = vec![inode[40..100].to_vec()];
            let mut guard = 0;
            while let Some(node) = stack.pop() {
                guard += 1;
                if guard > 10_000 || node.len() < 12 {
                    break;
                }
                let entries = rd_le16(&node, 2) as usize;
                let depth = rd_le16(&node, 6);
                for i in 0..entries {
                    if depth == 0 {
                        let o = 12 + i * 12;
                        if o + 12 > node.len() {
                            break;
                        }
                        let len = (rd_le16(&node, o + 4) & 0x7fff) as u64;
                        let start = ((rd_le16(&node, o + 6) as u64) << 32) | rd_le32(&node, o + 8) as u64;
                        for k in 0..len {
                            out.push(start + k);
                        }
                    } else {
                        let o = 12 + i * 12;
                        if o + 12 > node.len() {
                            break;
                        }
                        let child = ((rd_le16(&node, o + 8) as u64) << 32) | rd_le32(&node, o + 4) as u64;
                        stack.push(self.read_block(child)?);
                    }
                }
            }
            return Ok(out);
        }
        // a fast symlink keeps its target inside i_block, so those 60 bytes are
        // not block pointers and must never be handed to free_blocks()
        let mode = rd_le16(inode, 0);
        let size = rd_le32(inode, 4) as u64;
        if mode & 0o120000 != 0 && size < 60 {
            return Ok(out);
        }
        let ptrs: Vec<u32> = (0..15).map(|i| rd_le32(inode, 40 + i * 4)).collect();
        for p in ptrs.iter().take(12) {
            if *p != 0 {
                out.push(*p as u64);
            }
        }
        let per = self.block_size as u64 / 4;
        let read_ptrs = |blk: u64, n: u64| -> Result<Vec<u64>> {
            let b = self.read_block(blk)?;
            Ok((0..n as usize).map(|i| rd_le32(&b, i * 4) as u64).filter(|v| *v != 0).collect())
        };
        if ptrs[12] != 0 {
            out.extend(read_ptrs(ptrs[12] as u64, per)?);
        }
        if ptrs[13] != 0 {
            for mid in read_ptrs(ptrs[13] as u64, per)? {
                out.extend(read_ptrs(mid, per)?);
            }
        }
        if ptrs[14] != 0 {
            for m1 in read_ptrs(ptrs[14] as u64, per)? {
                for m2 in read_ptrs(m1, per)? {
                    out.extend(read_ptrs(m2, per)?);
                }
            }
        }
        Ok(out)
    }

    /// `i_blocks` is not an incremental counter: it is the total of data
    /// blocks, extent-tree index blocks and the external xattr block. Paths
    /// that rewrite it must recompute instead of adding/subtracting, or an
    /// inode with `i_file_acl != 0` drifts away from what e2fsck expects.
    fn recompute_i_blocks(&self, inode: &mut [u8]) -> Result<()> {
        let sectors = self.block_size as u64 / 512;
        let mut total = 0u64;
        if rd_le32(inode, 32) & 0x1000_0000 == 0 {
            total += self.inode_blocks(inode)?.len() as u64 * sectors;
            total += self.extent_meta_blocks(inode)?.len() as u64 * sectors;
        }
        if rd_le32(inode, 104) != 0 {
            total += sectors;
        }
        inode[28..32].copy_from_slice(&(total as u32).to_le_bytes());
        Ok(())
    }

    /// `runs` are (logical block, physical block, length); logical holes are
    /// represented by gaps between the logical starts of adjacent runs.
    ///
    /// Returns the extent-tree metadata blocks newly allocated here so callers
    /// can release them if a later step (such as writing the inode) fails.
    fn set_extents(
        &self,
        ino: u32,
        inode: &mut [u8],
        runs: &[(u64, u64, u64)],
        size: u64,
        blocks512: u64,
    ) -> Result<Vec<u64>> {
        let bs = self.block_size as usize;
        let per = (bs - 12) / 12;
        // `ee_len` stores initialized extents as 1..=32768; larger values are
        // interpreted by ext4 as unwritten extents and corrupt the file. Keep
        // one canonical normalized run list for both inline and indexed roots.
        let mut norm: Vec<(u64, u64, u64)> = Vec::with_capacity(runs.len());
        for &(logical, phys, len) in runs {
            if len != 0 {
                push_extent_run(&mut norm, logical, phys, len);
            }
        }
        let runs = norm.as_slice();
        let mut meta = 0u64;
        let mut new_meta: Vec<u64> = Vec::new();
        fn chunks_len(runs: &[(u64, u64, u64)], per: usize) -> usize {
            (runs.len() + per - 1) / per
        }
        let built = (|| -> Result<()> {
            for b in inode[40..100].iter_mut() {
                *b = 0;
            }
            inode[40..42].copy_from_slice(&0xf30au16.to_le_bytes());
            if runs.len() <= 4 {
                inode[42..44].copy_from_slice(&(runs.len() as u16).to_le_bytes());
                inode[44..46].copy_from_slice(&4u16.to_le_bytes());
                inode[46..48].copy_from_slice(&0u16.to_le_bytes());
                for (i, (logical, start, len)) in runs.iter().enumerate() {
                    let o = 52 + i * 12;
                    inode[o..o + 4].copy_from_slice(&(*logical as u32).to_le_bytes());
                    inode[o + 4..o + 6].copy_from_slice(&(*len as u16).to_le_bytes());
                    inode[o + 6..o + 8].copy_from_slice(&((*start >> 32) as u16).to_le_bytes());
                    inode[o + 8..o + 12].copy_from_slice(&(*start as u32).to_le_bytes());
                }
            } else {
                // Leaves carry up to `per` extents; the root holds 4 index entries, so
                // 4 leaves can hang straight off it (depth 1). Beyond that one index
                // block is inserted (depth 2). eh_depth = depth of the subtree below.
                let chunks: Vec<&[(u64, u64, u64)]> = runs.chunks(per).collect();
                let leaf_blocks = self.alloc_blocks(chunks.len() as u64)?;
                new_meta.extend_from_slice(&leaf_blocks);
                let mut leaves: Vec<(u32, u64)> = Vec::new();
                for (li, chunk) in chunks.iter().enumerate() {
                    let mut blk = vec![0u8; bs];
                    blk[0..2].copy_from_slice(&0xf30au16.to_le_bytes());
                    blk[2..4].copy_from_slice(&(chunk.len() as u16).to_le_bytes());
                    blk[4..6].copy_from_slice(&(per as u16).to_le_bytes());
                    blk[6..8].copy_from_slice(&0u16.to_le_bytes());
                    let first = chunk[0].0;
                    for (i, (logical, start, len)) in chunk.iter().enumerate() {
                        let o = 12 + i * 12;
                        blk[o..o + 4].copy_from_slice(&(*logical as u32).to_le_bytes());
                        blk[o + 4..o + 6].copy_from_slice(&(*len as u16).to_le_bytes());
                        blk[o + 6..o + 8].copy_from_slice(&((*start >> 32) as u16).to_le_bytes());
                        blk[o + 8..o + 12].copy_from_slice(&(*start as u32).to_le_bytes());
                    }
                    self.csum_ext_block(ino, rd_le32(inode, 100), &mut blk);
                    self.write_block(leaf_blocks[li], &blk)?;
                    leaves.push((first as u32, leaf_blocks[li]));
                }
                let mut ptrs: Vec<(u32, u64)> = leaves;
                let mut depth = 1u16;
                // keep adding index levels until the root's 4 slots suffice
                while ptrs.len() > 4 {
                    if depth >= 5 {
                        return Err(Error::new("ext: file is too fragmented for an extent tree"));
                    }
                    let groups: Vec<&[(u32, u64)]> = ptrs.chunks(per).collect();
                    let blocks = self.alloc_blocks(groups.len() as u64)?;
                    new_meta.extend_from_slice(&blocks);
                    let mut tops: Vec<(u32, u64)> = Vec::new();
                    for (gi, group) in groups.iter().enumerate() {
                        let mut blk = vec![0u8; bs];
                        blk[0..2].copy_from_slice(&0xf30au16.to_le_bytes());
                        blk[2..4].copy_from_slice(&(group.len() as u16).to_le_bytes());
                        blk[4..6].copy_from_slice(&(per as u16).to_le_bytes());
                        blk[6..8].copy_from_slice(&depth.to_le_bytes());
                        for (i, (first, child)) in group.iter().enumerate() {
                            let o = 12 + i * 12;
                            blk[o..o + 4].copy_from_slice(&first.to_le_bytes());
                            blk[o + 4..o + 8].copy_from_slice(&(*child as u32).to_le_bytes());
                            blk[o + 8..o + 10].copy_from_slice(&((*child >> 32) as u16).to_le_bytes());
                        }
                        self.csum_ext_block(ino, rd_le32(inode, 100), &mut blk);
                        self.write_block(blocks[gi], &blk)?;
                        tops.push((group[0].0, blocks[gi]));
                    }
                    meta += groups.len() as u64;
                    ptrs = tops;
                    depth += 1;
                }
                inode[42..44].copy_from_slice(&(ptrs.len() as u16).to_le_bytes());
                inode[44..46].copy_from_slice(&4u16.to_le_bytes());
                inode[46..48].copy_from_slice(&(depth as u16).to_le_bytes());
                for (i, (first, child)) in ptrs.iter().enumerate() {
                    let o = 52 + i * 12;
                    inode[o..o + 4].copy_from_slice(&first.to_le_bytes());
                    inode[o + 4..o + 8].copy_from_slice(&(*child as u32).to_le_bytes());
                    inode[o + 8..o + 10].copy_from_slice(&((*child >> 32) as u16).to_le_bytes());
                }
                meta += chunks_len(&runs, per) as u64;
            }
            inode[32..36].copy_from_slice(&EXT4_EXTENTS_FL.to_le_bytes());
            inode[4..8].copy_from_slice(&(size as u32).to_le_bytes());
            inode[108..112].copy_from_slice(&((size >> 32) as u32).to_le_bytes());
            let acl_sectors = if rd_le32(inode, 104) != 0 { bs as u64 / 512 } else { 0 };
            let total = blocks512 + meta * (bs as u64 / 512) + acl_sectors;
            inode[28..32].copy_from_slice(&(total as u32).to_le_bytes());
            Ok(())
        })();
        match built {
            Ok(()) => Ok(new_meta),
            Err(e) => {
                if !new_meta.is_empty() {
                    let _ = self.free_blocks(&new_meta);
                }
                Err(e)
            }
        }
    }

    /// metadata_csum: every extent tree block carries a crc32c tail keyed by
    /// (uuid seed, inode number, inode generation) — same seed as the inode.
    fn csum_ext_block(&self, ino: u32, gen: u32, blk: &mut [u8]) {
        if !self.metadata_csum() || blk.len() < 16 {
            return;
        }
        let n = blk.len();
        let mut c = crc32c(self.csum_seed(), &ino.to_le_bytes());
        c = crc32c(c, &gen.to_le_bytes());
        let c = crc32c(c, &blk[..n - 4]);
        blk[n - 4..].copy_from_slice(&c.to_le_bytes());
    }

    /// index / leaf blocks of the extent tree (i_blocks counts them, so freeing
    /// only the data blocks leaks them)
    fn extent_meta_blocks(&self, inode: &[u8]) -> Result<Vec<u64>> {
        let mut out = Vec::new();
        if rd_le32(inode, 32) & EXT4_EXTENTS_FL == 0 {
            return Ok(out);
        }
        let mut stack = vec![inode[40..100].to_vec()];
        let mut guard = 0;
        while let Some(node) = stack.pop() {
            guard += 1;
            if guard > 4096 || node.len() < 12 {
                break;
            }
            let entries = rd_le16(&node, 2) as usize;
            if rd_le16(&node, 6) == 0 {
                continue;
            }
            for i in 0..entries {
                let o = 12 + i * 12;
                if o + 12 > node.len() {
                    break;
                }
                let child = ((rd_le16(&node, o + 8) as u64) << 32) | rd_le32(&node, o + 4) as u64;
                if child != 0 {
                    out.push(child);
                    stack.push(self.read_block(child)?);
                }
            }
        }
        Ok(out)
    }

    fn write_data(&self, ino: u32, inode: &mut [u8], data: &[u8]) -> Result<()> {
        let inline = rd_le32(inode, 32) & 0x1000_0000 != 0;
        // Allocate the new mapping first and only release the old one after the
        // inode has been written: a full volume must not leave a dangling inode.
        let (old, meta_old) = if inline {
            (Vec::new(), Vec::new())
        } else {
            (self.inode_blocks(inode)?, self.extent_meta_blocks(inode)?)
        };
        let nblocks = (data.len() as u64 + self.block_size as u64 - 1) / self.block_size as u64;
        let blocks = self.alloc_blocks(nblocks)?;
        let mut runs: Vec<(u64, u64, u64)> = Vec::new(); // (logical, physical, len)
        let mut logical = 0u64;
        for b in &blocks {
            push_extent_run(&mut runs, logical, *b, 1);
            logical += 1;
        }
        for (i, b) in blocks.iter().enumerate() {
            let start = i * self.block_size as usize;
            let end = (start + self.block_size as usize).min(data.len());
            let mut buf = vec![0u8; self.block_size as usize];
            if start < data.len() {
                buf[..end - start].copy_from_slice(&data[start..end]);
            }
            self.write_block(*b, &buf)?;
        }
        let t = now();
        inode[8..12].copy_from_slice(&t.to_le_bytes());
        inode[12..16].copy_from_slice(&t.to_le_bytes());
        inode[16..20].copy_from_slice(&t.to_le_bytes());
        let sectors = (nblocks * self.block_size as u64) / 512;
        let mut new_meta: Vec<u64> = Vec::new();
        let built = (|| -> Result<()> {
            new_meta = self.set_extents(ino, inode, &runs, data.len() as u64, sectors)?;
            if inline {
                // the extent root is already in i_block; drop the xattr payload
                self.drop_inline_xattr(inode)?;
                let flags = (rd_le32(inode, 32) & !0x1000_0000) | EXT4_EXTENTS_FL;
                inode[32..36].copy_from_slice(&flags.to_le_bytes());
                self.recompute_i_blocks(inode)?;
            }
            Ok(())
        })();
        if let Err(e) = built {
            self.free_blocks(&blocks)?;
            if !new_meta.is_empty() {
                let _ = self.free_blocks(&new_meta);
            }
            return Err(e);
        }
        if let Err(e) = self.write_inode(ino, inode) {
            let _ = self.free_blocks(&blocks);
            if !new_meta.is_empty() {
                let _ = self.free_blocks(&new_meta);
            }
            return Err(e);
        }
        if !old.is_empty() {
            self.free_blocks(&old)?;
        }
        if !meta_old.is_empty() {
            self.free_blocks(&meta_old)?;
        }
        Ok(())
    }

    fn new_inode(&self, mode: u16) -> Vec<u8> {
        let mut ino = vec![0u8; self.inode_size as usize];
        ino[0..2].copy_from_slice(&mode.to_le_bytes());
        ino[2..4].copy_from_slice(&0u16.to_le_bytes());
        ino[26..28].copy_from_slice(&1u16.to_le_bytes());
        if self.inode_size > 128 {
            ino[0x80..0x82].copy_from_slice(&32u16.to_le_bytes());
        }
        ino
    }

    fn dir_block(&self, entries: &[(&str, u32, u8)]) -> Result<Vec<u8>> {
        let bs = self.block_size as usize;
        let tail = self.tail_size();
        let mut buf = vec![0u8; bs];
        let usable = bs - tail;
        let mut pos = 0usize;
        for (i, (name, ino, ftype)) in entries.iter().enumerate() {
            let nlen = name.len();
            let need = 8 + align4(nlen);
            let is_last = i + 1 == entries.len();
            let rec = if is_last { usable - pos } else { need };
            buf[pos..pos + 4].copy_from_slice(&ino.to_le_bytes());
            buf[pos + 4..pos + 6].copy_from_slice(&(rec as u16).to_le_bytes());
            buf[pos + 6] = nlen as u8;
            buf[pos + 7] = *ftype;
            buf[pos + 8..pos + 8 + nlen].copy_from_slice(name.as_bytes());
            pos += rec;
        }
        let _ = tail;
        Ok(buf)
    }

    fn dir_tail_fix(&self, ino: u32, block: &mut [u8]) -> Result<()> {
        let tail = self.tail_size();
        if tail == 0 {
            return Ok(());
        }
        let bs = block.len();
        let t = bs - tail;
        block[t..t + 4].copy_from_slice(&0u32.to_le_bytes());
        block[t + 4..t + 6].copy_from_slice(&12u16.to_le_bytes());
        block[t + 6] = 0;
        block[t + 7] = 0xde;
        // e2fsprogs mixes the directory inode number *and* its generation
        let mut seed = crc32c(!0u32, &self.uuid_raw);
        seed = crc32c(seed, &ino.to_le_bytes());
        let gen = self.inode_raw(ino).map(|r| rd_le32(&r, 100)).unwrap_or(0);
        seed = crc32c(seed, &gen.to_le_bytes());
        let c = crc32c(seed, &block[..t]);
        block[t + 8..t + 12].copy_from_slice(&c.to_le_bytes());
        Ok(())
    }

    fn read_dir(&self, ino: u32) -> Result<(Vec<u8>, Vec<u8>)> {
        let raw = self.inode_raw(ino)?;
        let data = self.inode_data(&raw)?;
        Ok((raw, data))
    }

    /// Linear parse of raw directory data (works for dx-indexed dirs too: the
    /// root block's fake entry is skipped by its rec_len, leaf blocks follow).
    fn dir_list(&self, data: &[u8]) -> Vec<(String, u32, u8)> {
        let bs = self.block_size as usize;
        let mut out = Vec::new();
        let nblocks = data.len() / bs;
        for b in 0..nblocks {
            let base = b * bs;
            let mut pos = base;
            while pos + 8 <= base + bs {
                let inum = rd_le32(data, pos);
                let rec = rd_le16(data, pos + 4) as usize;
                // ".." in an indexed root spans the rest of the block, so bound
                // the record by the block, not by the usable area
                if rec < 8 || pos + rec > base + bs {
                    break;
                }
                let nlen = data[pos + 6] as usize;
                if inum != 0 && nlen > 0 && pos + 8 + nlen <= base + bs {
                    let name = String::from_utf8_lossy(&data[pos + 8..pos + 8 + nlen]).to_string();
                    out.push((name, inum, data[pos + 7]));
                }
                pos += rec;
            }
        }
        out
    }

    /// Pack entries into plain linear blocks (each with a dirent checksum tail).
    fn pack_dir(&self, _dir_ino: u32, entries: &[(String, u32, u8)]) -> Result<Vec<u8>> {
        let bs = self.block_size as usize;
        let usable = bs - self.tail_size();
        let mut groups: Vec<Vec<&(String, u32, u8)>> = Vec::new();
        let mut cur: Vec<&(String, u32, u8)> = Vec::new();
        let mut used = 0usize;
        for e in entries {
            let need = 8 + align4(e.0.len());
            if need > usable {
                return Err(Error::new("ext: file name too long"));
            }
            if !cur.is_empty() && used + need > usable {
                groups.push(cur);
                cur = Vec::new();
                used = 0;
            }
            cur.push(e);
            used += need;
        }
        if !cur.is_empty() {
            groups.push(cur);
        }
        let mut out = Vec::with_capacity(groups.len() * bs);
        for group in groups {
            let mut blk = vec![0u8; bs];
            let mut p = 0usize;
            let n = group.len();
            for (i, (name, ino, ftype)) in group.iter().enumerate() {
                let need = 8 + align4(name.len());
                let rec = if i + 1 == n { usable - p } else { need };
                blk[p..p + 4].copy_from_slice(&ino.to_le_bytes());
                blk[p + 4..p + 6].copy_from_slice(&(rec as u16).to_le_bytes());
                blk[p + 6] = name.len() as u8;
                blk[p + 7] = *ftype;
                blk[p + 8..p + 8 + name.len()].copy_from_slice(name.as_bytes());
                p += rec;
            }
            out.extend_from_slice(&blk);
        }
        Ok(out)
    }

    /// Rebuild an htree-indexed directory as a plain linear one. We do not
    /// maintain the dx index (that needs hash ordering + dx_tail); dropping the
    /// INDEX flag is legal and the kernel simply walks the directory linearly.
    fn rebuild_indexed_dir(
        &self,
        dir_ino: u32,
        raw: &mut [u8],
        data: &[u8],
        change: DirChange<'_>,
    ) -> Result<()> {
        let list = self.dir_list(data);
        let dotdot = list
            .iter()
            .find(|(n, _, _)| n == "..")
            .map(|(_, i, _)| *i)
            .unwrap_or(dir_ino);
        let mut ents: Vec<(String, u32, u8)> = list
            .into_iter()
            .filter(|(n, _, _)| n != "." && n != "..")
            .collect();
        match change {
            DirChange::Insert(name, child, ftype) => {
                if ents.iter().any(|(n, _, _)| n == name) {
                    return Err(Error::new(format!("ext: {name} already exists")));
                }
                ents.push((name.to_string(), child, ftype));
            }
            DirChange::Remove(name) => {
                ents.retain(|(n, _, _)| n != name);
            }
        }
        let mut all: Vec<(String, u32, u8)> = vec![
            (".".to_string(), dir_ino, 2),
            ("..".to_string(), dotdot, 2),
        ];
        all.extend(ents);
        let mut packed = self.pack_dir(dir_ino, &all)?;
        let bs = self.block_size as usize;
        let nblocks = packed.len() / bs;
        for b in 0..nblocks {
            let mut blk = packed[b * bs..(b + 1) * bs].to_vec();
            self.dir_tail_fix(dir_ino, &mut blk)?;
            packed[b * bs..(b + 1) * bs].copy_from_slice(&blk);
        }
        let flags = rd_le32(raw, 32) & !0x1000;
        raw[32..36].copy_from_slice(&flags.to_le_bytes());
        self.write_data(dir_ino, raw, &packed)
    }

    fn dir_insert(&self, dir_ino: u32, name: &str, child: u32, ftype: u8) -> Result<()> {
        let (mut raw, mut data) = self.read_dir(dir_ino)?;
        if rd_le32(&raw, 32) & 0x1000 != 0 {
            return self.rebuild_indexed_dir(
                dir_ino,
                &mut raw,
                &data,
                DirChange::Insert(name, child, ftype),
            );
        }
        let bs = self.block_size as usize;
        let tail = self.tail_size();
        let nlen = name.len();
        let need = 8 + align4(nlen);
        if need > bs - tail {
            return Err(Error::new("ext: file name too long"));
        }
        // if the directory has entries, try to split an existing record
        let mut inserted = false;
        if !data.is_empty() {
            let nblocks = (data.len() + bs - 1) / bs;
            for b in 0..nblocks {
                let base = b * bs;
                let usable = base + bs - tail;
                let mut pos = base;
                while pos + 8 <= usable && !inserted {
                    let rec = rd_le16(&data, pos + 4) as usize;
                    if rec < 8 || pos + rec > usable {
                        break;
                    }
                    let cur_name_len = data[pos + 6] as usize;
                    let cur_need = 8 + align4(cur_name_len);
                    if rec >= cur_need + need {
                        // shrink the current entry, append the new one
                        data[pos + 4..pos + 6].copy_from_slice(&(cur_need as u16).to_le_bytes());
                        let np = pos + cur_need;
                        let nrec = rec - cur_need;
                        data[np..np + 4].copy_from_slice(&child.to_le_bytes());
                        data[np + 4..np + 6].copy_from_slice(&(nrec as u16).to_le_bytes());
                        data[np + 6] = nlen as u8;
                        data[np + 7] = ftype;
                        data[np + 8..np + 8 + nlen].copy_from_slice(name.as_bytes());
                        inserted = true;
                    }
                    pos += rec;
                }
                if inserted {
                    break;
                }
            }
        }
        if !inserted {
            // append a fresh block
            let old_len = data.len();
            data.resize(old_len + bs, 0);
            let base = old_len;
            let usable = bs - tail;
            data[base..base + 4].copy_from_slice(&child.to_le_bytes());
            data[base + 4..base + 6].copy_from_slice(&(usable as u16).to_le_bytes());
            data[base + 6] = nlen as u8;
            data[base + 7] = ftype;
            data[base + 8..base + 8 + nlen].copy_from_slice(name.as_bytes());
        }
        // rewrite tails for every block
        let nblocks = data.len() / bs;
        for b in 0..nblocks {
            let mut blk = data[b * bs..(b + 1) * bs].to_vec();
            self.dir_tail_fix(dir_ino, &mut blk)?;
            data[b * bs..(b + 1) * bs].copy_from_slice(&blk);
        }
        self.write_data(dir_ino, &mut raw, &data)
    }

    fn dir_remove(&self, dir_ino: u32, name: &str) -> Result<()> {
        let (mut raw, mut data) = self.read_dir(dir_ino)?;
        if rd_le32(&raw, 32) & 0x1000 != 0 {
            return self.rebuild_indexed_dir(dir_ino, &mut raw, &data, DirChange::Remove(name));
        }
        let bs = self.block_size as usize;
        let tail = self.tail_size();
        let mut found = false;
        let nblocks = data.len() / bs;
        for b in 0..nblocks {
            let base = b * bs;
            let usable = base + bs - tail;
            let mut pos = base;
            let mut prev: Option<usize> = None;
            while pos + 8 <= usable {
                let inum = rd_le32(&data, pos);
                let rec = rd_le16(&data, pos + 4) as usize;
                if rec < 8 || pos + rec > usable {
                    break;
                }
                let nlen = data[pos + 6] as usize;
                if inum != 0 && nlen == name.len() && pos + 8 + nlen <= data.len() {
                    if &data[pos + 8..pos + 8 + nlen] == name.as_bytes() {
                        let prev_pos = prev;
                        data[pos..pos + 4].copy_from_slice(&0u32.to_le_bytes());
                        if let Some(pp) = prev_pos {
                            let prev_rec = rd_le16(&data, pp + 4) as usize;
                            data[pp + 4..pp + 6].copy_from_slice(&((prev_rec + rec) as u16).to_le_bytes());
                            data[pos..pos + 4].copy_from_slice(&0u32.to_le_bytes());
                            data[pos + 4..pos + 6].copy_from_slice(&0u16.to_le_bytes());
                            data[pos + 6] = 0;
                        }
                        found = true;
                        break;
                    }
                }
                prev = Some(pos);
                pos += rec;
            }
            if found {
                break;
            }
        }
        if !found {
            return Err(Error::new(format!("ext4: {name}: not found")));
        }
        let nblocks = data.len() / bs;
        for b in 0..nblocks {
            let mut blk = data[b * bs..(b + 1) * bs].to_vec();
            self.dir_tail_fix(dir_ino, &mut blk)?;
            data[b * bs..(b + 1) * bs].copy_from_slice(&blk);
        }
        self.write_data(dir_ino, &mut raw, &data)
    }

    fn lookup(&self, dir_ino: u32, name: &str) -> Result<Option<u32>> {
        let raw = self.inode_raw(dir_ino)?;
        let data = self.inode_data(&raw)?;
        let bs = self.block_size as usize;
        let tail = self.tail_size();
        let nblocks = data.len() / bs;
        for b in 0..nblocks {
            let base = b * bs;
            let usable = base + bs - tail;
            let mut pos = base;
            while pos + 8 <= usable {
                let inum = rd_le32(&data, pos);
                let rec = rd_le16(&data, pos + 4) as usize;
                if rec < 8 || pos + rec > usable {
                    break;
                }
                let nlen = data[pos + 6] as usize;
                if inum != 0 && nlen == name.len() && pos + 8 + nlen <= data.len()
                    && &data[pos + 8..pos + 8 + nlen] == name.as_bytes()
                {
                    return Ok(Some(inum));
                }
                pos += rec;
            }
        }
        Ok(None)
    }

    fn split(path: &str) -> (String, String) {
        let p = path.trim_end_matches('/');
        match p.rfind('/') {
            Some(0) | None => ("/".to_string(), p.trim_start_matches('/').to_string()),
            Some(i) => (p[..i].to_string(), p[i + 1..].to_string()),
        }
    }

    fn resolve_ino(&self, path: &str) -> Result<u32> {
        let mut ino = 2u32;
        for part in path.split('/').filter(|s| !s.is_empty()) {
            ino = self.lookup(ino, part)?.ok_or_else(|| {
                Error::new(format!(
                    "ext4: {path}: not found (missing component {part:?})"
                ))
            })?;
        }
        Ok(ino)
    }

    fn check_name(name: &str) -> Result<()> {
        if name.is_empty() {
            return Err(Error::new("ext: empty file name"));
        }
        if name.len() > 255 {
            return Err(Error::new(format!(
                "ext: file name is {} bytes, the on-disk limit is 255",
                name.len()
            )));
        }
        if name == "." || name == ".." {
            return Err(Error::new("ext: '.' and '..' are reserved file names"));
        }
        if name.contains('/') || name.contains('\0') {
            return Err(Error::new("ext: file name contains an illegal character"));
        }
        Ok(())
    }

    pub fn create_file(&self, path: &str, data: &[u8]) -> Result<()> {
        self.create_file_with(path, data, None, None)
    }

    /// Create/overwrite a file, optionally with an explicit mode (low 12
    /// permission bits, e.g. 0o755) and mtime (Unix seconds).
    /// Set permission bits and/or timestamps on an existing inode (files,
    /// directories and the root directory).
    pub fn set_meta(&self, path: &str, mode: Option<u16>, mtime: Option<u32>) -> Result<()> {
        self.check_writable()?;
        let ino = self.resolve_ino(path)?;
        let mut raw = self.inode_raw(ino)?;
        if let Some(perm) = mode {
            let old = rd_le16(&raw, 0);
            raw[0..2].copy_from_slice(&((old & S_IFMT) | (perm & 0o7777)).to_le_bytes());
        }
        if let Some(t) = mtime {
            raw[8..12].copy_from_slice(&t.to_le_bytes());
            raw[12..16].copy_from_slice(&t.to_le_bytes());
            raw[16..20].copy_from_slice(&t.to_le_bytes());
        }
        self.write_inode(ino, &mut raw)
    }

    /// Create a symbolic link. Targets shorter than 60 bytes are stored inline
    /// in i_block (the fast-symlink layout); longer targets use a normal data
    /// block and extent tree. Only ext supports this.
    pub fn symlink_with(
        &self,
        path: &str,
        target: &str,
        mode: Option<u16>,
        mtime: Option<u32>,
    ) -> Result<()> {
        self.check_writable()?;
        let (parent, name) = Self::split(path);
        Self::check_name(&name)?;
        let pino = self.resolve_ino(&parent)?;
        if self.lookup(pino, &name)?.is_some() {
            return Err(Error::new(format!("ext4: {path} already exists")));
        }
        if target.is_empty() {
            return Err(Error::new("ext: refusing empty symlink target"));
        }
        let ino = self.alloc_inode(false)?;
        let perm = mode.unwrap_or(0o777) & 0o7777;
        let mut raw = self.new_inode(S_IFLNK | perm);
        let t = mtime.unwrap_or_else(now);
        raw[8..12].copy_from_slice(&t.to_le_bytes());
        raw[12..16].copy_from_slice(&t.to_le_bytes());
        raw[16..20].copy_from_slice(&t.to_le_bytes());
        raw[4..8].copy_from_slice(&(target.len() as u32).to_le_bytes());
        if target.len() < 60 {
            raw[40..40 + target.len()].copy_from_slice(target.as_bytes());
            self.write_inode(ino, &mut raw)?;
        } else {
            self.write_inode(ino, &mut raw)?;
            self.write_data(ino, &mut raw, target.as_bytes())?;
            let mut back = self.inode_raw(ino)?;
            back[8..12].copy_from_slice(&t.to_le_bytes());
            back[12..16].copy_from_slice(&t.to_le_bytes());
            back[16..20].copy_from_slice(&t.to_le_bytes());
            self.write_inode(ino, &mut back)?;
        }
        self.dir_insert(pino, &name, ino, 7)?;
        Ok(())
    }

    pub fn create_file_with(
        &self,
        path: &str,
        data: &[u8],
        mode: Option<u16>,
        mtime: Option<u32>,
    ) -> Result<()> {
        self.check_writable()?;
        let (parent, name) = Self::split(path);
        Self::check_name(&name)?;
        let pino = self.resolve_ino(&parent)?;
        let existing = self.lookup(pino, &name)?;
        let ino = match existing {
            Some(i) => {
                let raw = self.inode_raw(i)?;
                if rd_le16(&raw, 0) & S_IFDIR != 0 {
                    return Err(Error::new(format!("ext4: {path} is a directory")));
                }
                i
            }
            None => {
                let i = self.alloc_inode(false)?;
                let perm = mode.unwrap_or(0o644) & 0o7777;
                let mut ino_raw = self.new_inode(S_IFREG | perm);
                let t = mtime.unwrap_or_else(now);
                ino_raw[8..12].copy_from_slice(&t.to_le_bytes());
                ino_raw[12..16].copy_from_slice(&t.to_le_bytes());
                ino_raw[16..20].copy_from_slice(&t.to_le_bytes());
                ino_raw[28..32].copy_from_slice(&0u32.to_le_bytes());
                self.write_inode(i, &mut ino_raw)?;
                self.dir_insert(pino, &name, i, 1)?;
                i
            }
        };
        let mut raw = self.inode_raw(ino)?;
        if existing.is_some() {
            if let Some(perm) = mode {
                let old = rd_le16(&raw, 0);
                raw[0..2].copy_from_slice(&((old & !0o7777) | (perm & 0o7777)).to_le_bytes());
            }
            if let Some(t) = mtime {
                raw[8..12].copy_from_slice(&t.to_le_bytes());
                raw[12..16].copy_from_slice(&t.to_le_bytes());
                raw[16..20].copy_from_slice(&t.to_le_bytes());
            }
        }
        if std::env::var_os("EXT_DEBUG").is_some() {
            eprintln!(
                "[ext] create ino={} mode={:#x} flags={:#x} size={} off={}",
                ino,
                rd_le16(&raw, 0),
                rd_le32(&raw, 32),
                rd_le32(&raw, 4),
                self.inode_off(ino)?
            );
        }
        self.write_data(ino, &mut raw, data)?;
        if let Some(t) = mtime {
            let mut raw = self.inode_raw(ino)?;
            raw[8..12].copy_from_slice(&t.to_le_bytes());
            raw[12..16].copy_from_slice(&t.to_le_bytes());
            raw[16..20].copy_from_slice(&t.to_le_bytes());
            self.write_inode(ino, &mut raw)?;
        }
        Ok(())
    }

    pub fn mkdir(&self, path: &str) -> Result<()> {
        self.mkdir_with(path, None, None)
    }

    pub fn mkdir_with(&self, path: &str, mode: Option<u16>, mtime: Option<u32>) -> Result<()> {
        self.check_writable()?;
        let (parent, name) = Self::split(path);
        Self::check_name(&name)?;
        let pino = self.resolve_ino(&parent)?;
        if self.lookup(pino, &name)?.is_some() {
            return Err(Error::new(format!("ext4: {path} already exists")));
        }
        let ino = self.alloc_inode(true)?;
        let perm = mode.unwrap_or(0o755) & 0o7777;
        let mut raw = self.new_inode(S_IFDIR | perm);
        raw[26..28].copy_from_slice(&2u16.to_le_bytes());
        let t = mtime.unwrap_or_else(now);
        raw[8..12].copy_from_slice(&t.to_le_bytes());
        raw[12..16].copy_from_slice(&t.to_le_bytes());
        raw[16..20].copy_from_slice(&t.to_le_bytes());
        self.write_inode(ino, &mut raw)?;
        let dotdot: u32 = if pino == 2 { 2 } else { pino };
        let entries: Vec<(&str, u32, u8)> = vec![(".", ino, 2), ("..", dotdot, 2)];
        let block = self.dir_block(&entries)?;
        let mut blk = block.clone();
        self.dir_tail_fix(ino, &mut blk)?;
        self.write_data(ino, &mut raw, &blk)?;
        if std::env::var_os("EXT_DEBUG").is_some() {
            let back = self.inode_raw(ino)?;
            eprintln!(
                "[ext] mkdir ino={} flags_after={:#x} ee={:#x} entries={} depth={} extent0={:?}",
                ino,
                rd_le32(&back, 32),
                rd_le16(&back, 40),
                rd_le16(&back, 42),
                rd_le16(&back, 46),
                (rd_le32(&back, 52), rd_le16(&back, 56), rd_le16(&back, 58), rd_le32(&back, 60))
            );
        }
        self.dir_insert(pino, &name, ino, 2)?;
        if let Some(t) = mtime {
            let mut raw = self.inode_raw(ino)?;
            raw[8..12].copy_from_slice(&t.to_le_bytes());
            raw[12..16].copy_from_slice(&t.to_le_bytes());
            raw[16..20].copy_from_slice(&t.to_le_bytes());
            self.write_inode(ino, &mut raw)?;
        }
        // parent link count +1
        let mut prow = self.inode_raw(pino)?;
        let links = rd_le16(&prow, 26) + 1;
        prow[26..28].copy_from_slice(&links.to_le_bytes());
        self.write_inode(pino, &mut prow)?;
        Ok(())
    }

    pub fn remove(&self, path: &str) -> Result<()> {
        self.check_writable()?;
        let (parent, name) = Self::split(path);
        let pino = self.resolve_ino(&parent)?;
        let ino = self
            .lookup(pino, &name)?
            .ok_or_else(|| Error::new(format!("ext4: {path}: not found")))?;
        let mut raw = self.inode_raw(ino)?;
        let is_dir = rd_le16(&raw, 0) & S_IFDIR != 0;
        if is_dir {
            let data = self.inode_data(&raw)?;
            let bs = self.block_size as usize;
            let tail = self.tail_size();
            let mut children = 0;
            let nblocks = data.len() / bs;
            for b in 0..nblocks {
                let base = b * bs;
                let usable = base + bs - tail;
                let mut pos = base;
                while pos + 8 <= usable {
                    let inum = rd_le32(&data, pos);
                    let rec = rd_le16(&data, pos + 4) as usize;
                    if rec < 8 || pos + rec > usable {
                        break;
                    }
                    let nlen = data[pos + 6] as usize;
                    if inum != 0 && nlen > 0 {
                        let n = &data[pos + 8..(pos + 8 + nlen).min(data.len())];
                        if n != b"." && n != b".." {
                            children += 1;
                        }
                    }
                    pos += rec;
                }
            }
            if children > 0 {
                return Err(Error::new(format!("ext4: {path}: directory not empty")));
            }
            let mut prow = self.inode_raw(pino)?;
            let links = rd_le16(&prow, 26).saturating_sub(1);
            prow[26..28].copy_from_slice(&links.to_le_bytes());
            self.write_inode(pino, &mut prow)?;
        }
        self.dir_remove(pino, &name)?;
        let links = rd_le16(&raw, 26);
        if is_dir || links <= 1 {
            // last link gone: the data blocks (and the extent tree) die with it.
            // With links > 1 the blocks are shared, so they must stay allocated.
            let blocks = self.inode_blocks(&raw)?;
            self.free_blocks(&blocks)?;
            let meta = self.extent_meta_blocks(&raw)?;
            if !meta.is_empty() {
                self.free_blocks(&meta)?;
            }
            let acl = rd_le32(&raw, 104) as u64;
            if acl != 0 {
                self.release_xattr_block(acl)?;
            }
            // clear the inode body before releasing it, otherwise stale extent
            // pointers keep the freed blocks "in use" for fsck
            self.free_inode(ino)?;
            let zero = vec![0u8; self.inode_size as usize];
            self.write_inode_raw(ino, &zero)?;
            let _ = links;
        } else {
            raw[26..28].copy_from_slice(&(links - 1).to_le_bytes());
            self.write_inode(ino, &mut raw)?;
        }
        Ok(())
    }


    fn extent_runs(&self, inode: &[u8]) -> Result<Vec<(u64, u64, u64)>> {
        let mut out: Vec<(u64, u64, u64)> = Vec::new();
        if rd_le32(inode, 32) & EXT4_EXTENTS_FL != 0 {
            self.walk_extent_node(&inode[40..100], &mut out, 0)?;
        } else {
            let size = self.inode_size(inode);
            let bs = self.block_size as u64;
            let nblocks = (size + bs - 1) / bs;
            if nblocks > 65536 {
                return Err(Error::new(
                    "ext: truncate of a large non-extent file is not supported",
                ));
            }
            for l in 0..nblocks {
                if let Some(p) = self.block_map(inode, l)? {
                    match out.last_mut() {
                        Some((ll, pp, cnt)) if *ll + *cnt == l && *pp + *cnt == p => *cnt += 1,
                        _ => out.push((l, p, 1)),
                    }
                }
            }
        }
        out.sort_by_key(|x| x.0);
        Ok(out)
    }

    fn walk_extent_node(&self, node: &[u8], out: &mut Vec<(u64, u64, u64)>, depth: usize) -> Result<()> {
        if depth > 8 || node.len() < 12 {
            return Err(Error::new("ext: extent tree too deep"));
        }
        if rd_le16(node, 0) != 0xf30a {
            return Err(Error::new("ext: bad extent header"));
        }
        let entries = rd_le16(node, 2) as usize;
        let level = rd_le16(node, 6);
        for i in 0..entries {
            let o = 12 + i * 12;
            if o + 12 > node.len() {
                break;
            }
            if level == 0 {
                let logical = rd_le32(node, o) as u64;
                let len = (rd_le16(node, o + 4) & 0x7fff) as u64;
                let phys = ((rd_le16(node, o + 6) as u64) << 32) | rd_le32(node, o + 8) as u64;
                if len > 0 {
                    out.push((logical, phys, len));
                }
            } else {
                let child = ((rd_le16(node, o + 8) as u64) << 32) | rd_le32(node, o + 4) as u64;
                let blk = self.read_block(child)?;
                self.walk_extent_node(&blk, out, depth + 1)?;
            }
        }
        Ok(())
    }

    /// Truncate or extend a regular file without reading its whole content.
    /// Shrinking rewrites the extent tree and frees only the blocks past the
    /// new end; growing updates i_size and leaves the new range sparse.
    pub fn truncate(&self, path: &str, new_size: u64) -> Result<()> {
        self.check_writable()?;
        let ino = self.resolve_ino(path)?;
        let mut raw = self.inode_raw(ino)?;
        let mode = rd_le16(&raw, 0) & S_IFMT;
        if mode != S_IFREG {
            return Err(Error::new("ext: truncate only supports regular files"));
        }
        let old_size = self.inode_size(&raw);
        if new_size == old_size {
            return Ok(());
        }
        let bs = self.block_size as u64;
        let inline = rd_le32(&raw, 32) & 0x1000_0000 != 0;
        if inline {
            if new_size > 64 << 20 {
                return Err(Error::new("ext: inline file cannot grow past 64 MiB"));
            }
            let mut data = self.inode_data(&raw)?;
            data.resize(new_size as usize, 0);
            self.write_data(ino, &mut raw, &data)?;
            return Ok(());
        }
        if rd_le32(&raw, 32) & EXT4_EXTENTS_FL == 0 {
            if new_size > 64 << 20 || old_size > 64 << 20 {
                return Err(Error::new(
                    "ext: truncate of a large non-extent file is not supported",
                ));
            }
            let mut data = self.inode_data(&raw)?;
            data.resize(new_size as usize, 0);
            self.write_data(ino, &mut raw, &data)?;
            return Ok(());
        }
        if new_size < old_size {
            let runs = self.extent_runs(&raw)?;
            let old_meta = self.extent_meta_blocks(&raw)?;
            let new_blocks = (new_size + bs - 1) / bs;
            let mut kept: Vec<(u64, u64, u64)> = Vec::new(); // (logical start, physical start, count)
            let mut kept_count = 0u64;
            for (logical, phys, len) in &runs {
                if *logical >= new_blocks {
                    continue;
                }
                let take = (new_blocks - *logical).min(*len);
                if take == 0 {
                    continue;
                }
                push_extent_run(&mut kept, *logical, *phys, take);
                kept_count += take;
            }
            // Zero bytes after new_size inside the final kept block.
            let tail_off = (new_size % bs) as usize;
            if tail_off != 0 && new_blocks > 0 {
                let last_l = new_blocks - 1;
                for (logical, phys, len) in &runs {
                    if last_l >= *logical && last_l < *logical + *len {
                        let pb = phys + (last_l - *logical);
                        let mut blk = self.read_block(pb)?;
                        for b in &mut blk[tail_off..] {
                            *b = 0;
                        }
                        self.write_block(pb, &blk)?;
                        break;
                    }
                }
            }
            let sectors = kept_count * bs / 512;
            let new_meta = self.set_extents(ino, &mut raw, &kept, new_size, sectors)?;
            let t = now();
            raw[8..12].copy_from_slice(&t.to_le_bytes());
            raw[12..16].copy_from_slice(&t.to_le_bytes());
            raw[16..20].copy_from_slice(&t.to_le_bytes());
            if let Err(e) = self.write_inode(ino, &mut raw) {
                if !new_meta.is_empty() {
                    let _ = self.free_blocks(&new_meta);
                }
                return Err(e);
            }
            let mut kept_set = std::collections::HashSet::new();
            for (_, p, c) in &kept {
                for k in 0..*c {
                    kept_set.insert(*p + k);
                }
            }
            let mut to_free: Vec<u64> = Vec::new();
            for (_, phys, len) in &runs {
                for k in 0..*len {
                    let b = phys + k;
                    if !kept_set.contains(&b) {
                        to_free.push(b);
                    }
                }
            }
            self.free_blocks(&to_free)?;
            if !old_meta.is_empty() {
                self.free_blocks(&old_meta)?;
            }
            return Ok(());
        }
        // Grow: extend i_size only; beyond the old EOF reads as holes/zeros.
        let tail_off = (old_size % bs) as usize;
        if tail_off != 0 {
            let last_l = old_size / bs;
            if let Some(pb) = self.block_map(&raw, last_l)? {
                let mut blk = self.read_block(pb)?;
                for b in &mut blk[tail_off..] {
                    *b = 0;
                }
                self.write_block(pb, &blk)?;
            }
        }
        raw[4..8].copy_from_slice(&(new_size as u32).to_le_bytes());
        raw[108..112].copy_from_slice(&((new_size >> 32) as u32).to_le_bytes());
        let t = now();
        raw[8..12].copy_from_slice(&t.to_le_bytes());
        raw[12..16].copy_from_slice(&t.to_le_bytes());
        raw[16..20].copy_from_slice(&t.to_le_bytes());
        self.write_inode(ino, &mut raw)
    }

    fn dir_set_dotdot(&self, dir_ino: u32, new_parent: u32) -> Result<()> {
        let (mut raw, data) = self.read_dir(dir_ino)?;
        let bs = self.block_size as usize;
        if rd_le32(&raw, 32) & 0x1000 != 0 {
            let list = self.dir_list(&data);
            let mut ents: Vec<(String, u32, u8)> = list
                .into_iter()
                .filter(|(n, _, _)| n != "." && n != "..")
                .collect();
            let mut all: Vec<(String, u32, u8)> = vec![
                (".".to_string(), dir_ino, 2),
                ("..".to_string(), new_parent, 2),
            ];
            all.append(&mut ents);
            let mut packed = self.pack_dir(dir_ino, &all)?;
            let nblocks = packed.len() / bs;
            for b in 0..nblocks {
                let mut blk = packed[b * bs..(b + 1) * bs].to_vec();
                self.dir_tail_fix(dir_ino, &mut blk)?;
                packed[b * bs..(b + 1) * bs].copy_from_slice(&blk);
            }
            let flags = rd_le32(&raw, 32) & !0x1000;
            raw[32..36].copy_from_slice(&flags.to_le_bytes());
            return self.write_data(dir_ino, &mut raw, &packed);
        }
        let mut data = data;
        let mut found = false;
        let nblocks = data.len() / bs;
        for b in 0..nblocks {
            let base = b * bs;
            let mut pos = base;
            while pos + 8 <= base + bs {
                let rec = rd_le16(&data, pos + 4) as usize;
                if rec < 8 || pos + rec > base + bs {
                    break;
                }
                let nlen = data[pos + 6] as usize;
                if pos + 8 + nlen <= data.len() && &data[pos + 8..pos + 8 + nlen] == b".." {
                    data[pos..pos + 4].copy_from_slice(&new_parent.to_le_bytes());
                    found = true;
                    break;
                }
                pos += rec;
            }
            if found {
                break;
            }
        }
        if !found {
            return Err(Error::new("ext: directory has no '..' entry"));
        }
        for b in 0..nblocks {
            let mut blk = data[b * bs..(b + 1) * bs].to_vec();
            self.dir_tail_fix(dir_ino, &mut blk)?;
            data[b * bs..(b + 1) * bs].copy_from_slice(&blk);
        }
        self.write_data(dir_ino, &mut raw, &data)
    }

    pub fn rename(&self, src: &str, dst: &str) -> Result<()> {
        self.check_writable()?;
        let (sparent, sname) = Self::split(src);
        let (dparent, dname) = Self::split(dst);
        Self::check_name(&sname)?;
        Self::check_name(&dname)?;
        if sname.is_empty() || dname.is_empty() {
            return Err(Error::new("ext: cannot rename the root directory"));
        }
        let spino = self.resolve_ino(&sparent)?;
        let dpino = self.resolve_ino(&dparent)?;
        let sino = self
            .lookup(spino, &sname)?
            .ok_or_else(|| Error::new(format!("ext4: {src}: not found")))?;
        if spino == dpino && sname == dname {
            return Ok(());
        }
        let mut sraw = self.inode_raw(sino)?;
        let smode = rd_le16(&sraw, 0);
        let is_dir = smode & S_IFDIR != 0;
        if is_dir {
            // Reject moving a directory into its own subtree before touching
            // the destination: an overwrite would otherwise delete a child of
            // the source directory before this check fails.
            let mut cur = dpino;
            let mut guard = 0;
            while cur != 2 && guard < 100000 {
                if cur == sino {
                    return Err(Error::new("ext: cannot move a directory into itself"));
                }
                match self.lookup(cur, "..")? {
                    Some(p) if p != cur => cur = p,
                    _ => break,
                }
                guard += 1;
            }
            if cur == sino || dpino == sino {
                return Err(Error::new("ext: cannot move a directory into itself"));
            }
        }
        if let Some(dino) = self.lookup(dpino, &dname)? {
            if dino == sino {
                return Ok(());
            }
            let draw = self.inode_raw(dino)?;
            let d_is_dir = rd_le16(&draw, 0) & S_IFDIR != 0;
            if d_is_dir != is_dir {
                return Err(Error::new(
                    "ext: cannot overwrite a directory with a file or a file with a directory",
                ));
            }
            self.remove(dst)?;
        }
        let ftype: u8 = match smode & S_IFMT {
            0x4000 => 2,
            0x8000 => 1,
            0xa000 => 7,
            0x2000 => 3,
            0x6000 => 4,
            0x1000 => 5,
            0xc000 => 6,
            _ => 0,
        };
        // Insert the destination first so a failure leaves the source intact.
        self.dir_insert(dpino, &dname, sino, ftype)?;
        let rem = self.dir_remove(spino, &sname);
        if let Err(e) = rem {
            let _ = self.dir_remove(dpino, &dname);
            return Err(e);
        }
        if is_dir && spino != dpino {
            self.dir_set_dotdot(sino, dpino)?;
            let mut oraw = self.inode_raw(spino)?;
            let old_links = rd_le16(&oraw, 26).saturating_sub(1);
            oraw[26..28].copy_from_slice(&old_links.to_le_bytes());
            self.write_inode(spino, &mut oraw)?;
            let mut nraw = self.inode_raw(dpino)?;
            let new_links = rd_le16(&nraw, 26).saturating_add(1);
            nraw[26..28].copy_from_slice(&new_links.to_le_bytes());
            self.write_inode(dpino, &mut nraw)?;
        }
        sraw = self.inode_raw(sino)?;
        let t = now();
        sraw[12..16].copy_from_slice(&t.to_le_bytes());
        self.write_inode(sino, &mut sraw)?;
        Ok(())
    }

    // ---- extended attributes (ext4) -------------------------------------
    //
    // Layout is the ext4 one: a 4-byte 0xEA020000 header at
    // 128 + i_extra_isize with entries after it, or a whole block pointed to by
    // i_file_acl whose 32-byte header is followed by the same entry list.
    // Values live at the end of the area, `e_value_offs` counted from the first
    // entry, and are padded to 4 bytes like EXT4_XATTR_SIZE().

    fn xattr_ns_index(name: &str) -> Result<(u8, String)> {
        let (ns, rest) = name.split_once('.').ok_or_else(|| {
            Error::new(format!("ext: xattr name {name:?} needs a namespace prefix"))
        })?;
        let idx = match ns {
            "user" => 1u8,
            "trusted" => 4,
            "security" => 6,
            "system" => 7,
            _ => {
                return Err(Error::new(format!(
                    "ext: unsupported xattr namespace {ns:?}; use user./trusted./security./system."
                )))
            }
        };
        if rest.is_empty() {
            return Err(Error::new(format!("ext: xattr name {name:?} has an empty body")));
        }
        if rest.len() > 255 {
            return Err(Error::new(format!("ext: xattr name {name:?} is longer than 255 bytes")));
        }
        if idx == 7 && rest == "data" {
            return Err(Error::new(
                "ext: system.data holds the inline-data tail and cannot be set directly",
            ));
        }
        Ok((idx, rest.to_string()))
    }

    fn xattr_prefix(index: u8) -> &'static str {
        match index {
            1 => "user",
            2 => "posix_acl_access",
            3 => "posix_acl_default",
            4 => "trusted",
            6 => "security",
            7 => "system",
            _ => "unknown",
        }
    }

    /// In the inode body `e_value_offs` is relative to the first entry; in an
    /// external block it is relative to the block start (header included).
    fn parse_xattr_entries(
        buf: &[u8],
        first: usize,
        end: usize,
        inline_body: bool,
    ) -> Result<Vec<(u8, String, Vec<u8>)>> {
        let mut out = Vec::new();
        let mut pos = first;
        while pos + 16 <= end {
            let name_len = buf[pos] as usize;
            let index = buf[pos + 1];
            if name_len == 0 && index == 0 && rd_le32(buf, pos) == 0 {
                break;
            }
            if pos + 16 + name_len > end {
                return Err(Error::new("ext: malformed xattr entry"));
            }
            let offs = rd_le16(buf, pos + 2) as usize;
            let inum = rd_le32(buf, pos + 4);
            let size = rd_le32(buf, pos + 8) as usize;
            if inum != 0 {
                return Err(Error::new(
                    "ext: xattr value stored in a separate inode is not supported",
                ));
            }
            let name = String::from_utf8_lossy(&buf[pos + 16..pos + 16 + name_len]).to_string();
            let abs = if inline_body { first + offs } else { offs };
            if size > 0 && abs + size > end {
                return Err(Error::new("ext: xattr value points outside its area"));
            }
            let value = if size > 0 { buf[abs..abs + size].to_vec() } else { Vec::new() };
            out.push((index, name, value));
            pos += (16 + name_len + 3) & !3;
        }
        Ok(out)
    }

    /// Every attribute on the inode, including the inline-data tail
    /// (`system.data`), which callers must keep but never expose.
    fn xattr_entries_raw(&self, inode: &[u8]) -> Result<Vec<(u8, String, Vec<u8>)>> {
        let mut out = Vec::new();
        let isz = inode.len();
        if isz > 128 {
            let extra = rd_le16(inode, 128) as usize;
            if extra >= 4 && 128 + extra + 4 <= isz {
                let hdr = 128 + extra;
                if rd_le32(inode, hdr) == XATTR_MAGIC {
                    out.extend(Self::parse_xattr_entries(inode, hdr + 4, isz, true)?);
                }
            }
        }
        let acl = rd_le32(inode, 104) as u64;
        if acl != 0 {
            let blk = self.read_block(acl)?;
            if rd_le32(&blk, 0) == XATTR_MAGIC {
                out.extend(Self::parse_xattr_entries(&blk, 32, blk.len(), false)?);
            }
        }
        Ok(out)
    }

    fn xattr_block_csum(&self, blkno: u64, blk: &[u8]) -> u32 {
        let mut c = crc32c(self.csum_seed(), &blkno.to_le_bytes());
        c = crc32c(c, &blk[..16]);
        c = crc32c(c, &[0u8; 4]);
        c = crc32c(c, &blk[20..]);
        c
    }

    fn seal_xattr_block(&self, blkno: u64, blk: &mut [u8]) {
        if !self.metadata_csum() {
            return;
        }
        wr32(blk, 16, 0);
        let c = self.xattr_block_csum(blkno, blk);
        wr32(blk, 16, c);
    }

    /// Drop one reference to an external xattr block; the last one frees it.
    fn release_xattr_block(&self, acl: u64) -> Result<()> {
        let mut blk = self.read_block(acl)?;
        let rc = rd_le32(&blk, 4);
        if rc > 1 {
            wr32(&mut blk, 4, rc - 1);
            self.seal_xattr_block(acl, &mut blk);
            self.write_block(acl, &blk)?;
        } else {
            self.free_blocks(&[acl])?;
        }
        Ok(())
    }

    /// Pack entries into `cap` bytes: entry list grows from 0, values from the
    /// end, at least 4 bytes of terminator kept after the last entry.
    /// Per-entry hash used by e2fsprogs/kernel to spot shared blocks; a zero
    /// hash makes `e2fsck` report "hash which is invalid". Name uses a
    /// rotate-left-5 accumulate, values go in 32-bit little-endian words.
    fn xattr_entry_hash(name: &str, value: &[u8]) -> u32 {
        let mut hash: u32 = 0;
        for &c in name.as_bytes() {
            hash = (hash << 5) ^ (hash >> 27) ^ c as u32;
        }
        if !value.is_empty() {
            let words = (value.len() + 3) / 4;
            for i in 0..words {
                let start = i * 4;
                let mut w = [0u8; 4];
                let n = (value.len() - start).min(4);
                w[..n].copy_from_slice(&value[start..start + n]);
                hash = (hash << 16) ^ (hash >> 16) ^ u32::from_le_bytes(w);
            }
        }
        hash
    }

    /// `base` is the offset of the entry area inside the on-disk container:
    /// 0 for the inode body (offsets are relative to the first entry) and 32
    /// for an external block (offsets are relative to the block start, i.e.
    /// they have to skip the 32-byte header).
    fn pack_xattr(entries: &[(u8, String, Vec<u8>)], cap: usize, base: usize) -> Option<Vec<u8>> {
        let mut area = vec![0u8; cap];
        let mut p = 0usize;
        let mut end = cap;
        for (index, name, value) in entries {
            let nlen = name.len();
            let need_entry = (16 + nlen + 3) & !3;
            let need_value = (value.len() + 3) & !3;
            if p + need_entry + 4 > end || need_value > end {
                return None;
            }
            end -= need_value;
            if p + need_entry > end {
                return None;
            }
            area[p] = nlen as u8;
            area[p + 1] = *index;
            area[p + 2..p + 4].copy_from_slice(&((base + end) as u16).to_le_bytes());
            area[p + 4..p + 8].fill(0);
            area[p + 8..p + 12].copy_from_slice(&(value.len() as u32).to_le_bytes());
            area[p + 12..p + 16].copy_from_slice(&Self::xattr_entry_hash(name, value).to_le_bytes());
            area[p + 16..p + 16 + nlen].copy_from_slice(name.as_bytes());
            area[end..end + value.len()].copy_from_slice(value);
            p += need_entry;
        }
        Some(area)
    }

    /// ext_attr (compat 0x8) and extra_isize (ro 0x40) have to be on for
    /// e2fsprogs to look at inode-body attributes at all; images formatted by
    /// older `qemu_fs mkfs` lacked both, so upgrade the superblock on demand.
    fn ensure_xattr_features(&self) -> Result<()> {
        let mut sb = self.read_sb()?;
        let compat = rd_le32(&sb, 0x5c);
        let ro = rd_le32(&sb, 0x64);
        if compat & 0x8 != 0 && ro & 0x40 != 0 {
            return Ok(());
        }
        wr32(&mut sb, 0x5c, compat | 0x8);
        wr32(&mut sb, 0x64, ro | 0x40);
        self.save_sb(&mut sb)?;
        self.sync_backup_superblocks(&sb)
    }

    fn rd32_from_sb(&self, off: usize) -> u32 {
        let sb = self.read_sb().unwrap_or_default();
        if sb.len() < off + 4 {
            return 0;
        }
        rd_le32(&sb, off)
    }

    /// `save_sb` only touches the primary copy; a backup superblock that a
    /// recovery tool may later pick up would still advertise the old feature
    /// set. Rewrite every location that already holds a copy of this sb.
    fn sync_backup_superblocks(&self, sb: &[u8]) -> Result<()> {
        let bpg = self.blocks_per_group as u64;
        let first = self.first_data_block as u64;
        let mut blocks = self.blocks_count;
        if blocks == 0 {
            blocks = self.rd32_from_sb(0x04) as u64;
        }
        if bpg == 0 || blocks == 0 {
            return Ok(());
        }
        let groups = ((blocks - first + bpg - 1) / bpg).min(4096);
        let uuid = &sb[104..120];
        for g in 1..groups {
            let start = first + g * bpg;
            if start >= blocks {
                break;
            }
            let mut blk = match self.read_block(start) {
                Ok(b) => b,
                Err(_) => continue,
            };
            if blk.len() < 1024 || rd_le16(&blk, 56) != 0xEF53 || &blk[104..120] != uuid {
                continue;
            }
            blk[..1024].copy_from_slice(&sb[..1024]);
            self.write_block(start, &blk)?;
        }
        Ok(())
    }

    fn store_xattrs(&self, ino: u32, inode: &mut [u8], entries: Vec<(u8, String, Vec<u8>)>) -> Result<()> {
        self.ensure_xattr_features()?;
        let isz = inode.len();
        let extra = if isz > 128 { rd_le16(inode, 128) as usize } else { 0 };
        let body_start = if extra >= 4 { 128 + extra } else { isz };
        let inline_cap = isz.saturating_sub(body_start + 4);
        let acl = rd_le32(inode, 104) as u64;
        let bs = self.block_size as usize;

        if let Some(area) = Self::pack_xattr(&entries, inline_cap, 0) {
            for b in inode[body_start..].iter_mut() {
                *b = 0;
            }
            wr32(inode, body_start, XATTR_MAGIC);
            inode[body_start + 4..body_start + 4 + area.len()].copy_from_slice(&area);
            if acl != 0 {
                self.release_xattr_block(acl)?;
                inode[104..108].fill(0);
            }
        } else {
            let area = Self::pack_xattr(&entries, bs - 32, 32).ok_or_else(|| {
                Error::new("ext: xattrs do not fit in one block")
            })?;
            let mut blk = vec![0u8; bs];
            wr32(&mut blk, 0, XATTR_MAGIC);
            wr32(&mut blk, 4, 1);
            wr32(&mut blk, 8, 1);
            blk[32..32 + area.len()].copy_from_slice(&area);

            let shared = if acl != 0 {
                rd_le32(&self.read_block(acl)?, 4) > 1
            } else {
                false
            };
            let blkno = if acl != 0 && !shared {
                acl
            } else {
                let fresh = self.alloc_blocks(1)?[0];
                if acl != 0 {
                    self.release_xattr_block(acl)?;
                }
                fresh
            };
            self.seal_xattr_block(blkno, &mut blk);
            self.write_block(blkno, &blk)?;
            wr32(inode, 104, blkno as u32);
            // the body copy is now redundant
            if extra >= 4 {
                for b in inode[body_start..].iter_mut() {
                    *b = 0;
                }
            }
        }
        self.recompute_i_blocks(inode)?;
        let t = now();
        inode[12..16].copy_from_slice(&t.to_le_bytes());
        self.write_inode(ino, inode)
    }

    /// Attribute names on `path`, namespace-qualified (`security.selinux`).
    pub fn list_xattr(&self, path: &str) -> Result<Vec<String>> {
        let ino = self.resolve_ino(path)?;
        let inode = self.inode_raw(ino)?;
        Ok(self
            .xattr_entries_raw(&inode)?
            .into_iter()
            .filter(|(i, n, _)| !(*i == 7 && n.as_str() == "data"))
            .map(|(i, n, _)| format!("{}.{}", Self::xattr_prefix(i), n))
            .collect())
    }

    pub fn get_xattr(&self, path: &str, name: &str) -> Result<Vec<u8>> {
        let (index, bare) = Self::xattr_ns_index(name)?;
        let ino = self.resolve_ino(path)?;
        let inode = self.inode_raw(ino)?;
        for (i, n, v) in self.xattr_entries_raw(&inode)? {
            if i == index && n == bare {
                return Ok(v);
            }
        }
        Err(Error::new(format!("ext: {path} has no xattr {name:?}")))
    }

    pub fn set_xattr(&self, path: &str, name: &str, value: &[u8]) -> Result<()> {
        self.check_writable()?;
        let (index, bare) = Self::xattr_ns_index(name)?;
        let ino = self.resolve_ino(path)?;
        let mut inode = self.inode_raw(ino)?;
        let mut entries = self.xattr_entries_raw(&inode)?;
        let mut done = false;
        for e in entries.iter_mut() {
            if e.0 == index && e.1 == bare {
                e.2 = value.to_vec();
                done = true;
            }
        }
        if !done {
            entries.push((index, bare, value.to_vec()));
        }
        self.store_xattrs(ino, &mut inode, entries)
    }

    pub fn remove_xattr(&self, path: &str, name: &str) -> Result<()> {
        self.check_writable()?;
        let (index, bare) = Self::xattr_ns_index(name)?;
        let ino = self.resolve_ino(path)?;
        let mut inode = self.inode_raw(ino)?;
        let mut entries = self.xattr_entries_raw(&inode)?;
        let before = entries.len();
        entries.retain(|(i, n, _)| !(*i == index && *n == bare));
        if entries.len() == before {
            return Err(Error::new(format!("ext: {path} has no xattr {name:?}")));
        }
        self.store_xattrs(ino, &mut inode, entries)
    }

    /// Create a hard link: `dst` becomes another name for the inode of `src`.
    pub fn link(&self, src: &str, dst: &str) -> Result<()> {
        self.check_writable()?;
        let (dparent, dname) = Self::split(dst);
        Self::check_name(&dname)?;
        let pino = self.resolve_ino(&dparent)?;
        let sino = self.resolve_ino(src)?;
        if self.lookup(pino, &dname)?.is_some() {
            return Err(Error::new(format!("ext4: {dst} already exists")));
        }
        let mut raw = self.inode_raw(sino)?;
        let mode = rd_le16(&raw, 0);
        if mode & S_IFMT == S_IFDIR {
            return Err(Error::new("ext: hard links to directories are not supported"));
        }
        let ftype = match mode & S_IFMT {
            S_IFLNK => 7u8,
            0x2000 => 3, // S_IFCHR
            0x6000 => 4, // S_IFBLK
            0x1000 => 5, // S_IFIFO
            0xc000 => 6, // S_IFSOCK
            _ => 1,      // regular file
        };
        self.dir_insert(pino, &dname, sino, ftype)?;
        let links = rd_le16(&raw, 26).saturating_add(1);
        raw[26..28].copy_from_slice(&links.to_le_bytes());
        let t = now();
        raw[12..16].copy_from_slice(&t.to_le_bytes());
        self.write_inode(sino, &mut raw)?;
        Ok(())
    }
}

const JBD2_MAGIC: u32 = 0xc03b_3998;
const JBD2_DESCRIPTOR: u32 = 1;
const JBD2_COMMIT: u32 = 2;
const JBD2_SB_V2: u32 = 4;
const JBD2_REVOKE: u32 = 5;

fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn be16(b: &[u8], o: usize) -> u16 {
    u16::from_be_bytes([b[o], b[o + 1]])
}

/// Read one journal block, refusing indices outside the journal inode instead
/// of panicking on a short inode (s_maxlen can disagree with i_size).
fn jb_at<'a>(jdata: &'a [u8], bs: usize, i: usize) -> Result<&'a [u8]> {
    let start = i
        .checked_mul(bs)
        .ok_or_else(|| Error::new(format!("ext: journal block {i} outside journal inode")))?;
    let end = start
        .checked_add(bs)
        .ok_or_else(|| Error::new(format!("ext: journal block {i} outside journal inode")))?;
    if end > jdata.len() {
        return Err(Error::new(format!(
            "ext: journal block {i} outside journal inode ({} blocks of {bs} bytes)",
            jdata.len() / bs
        )));
    }
    Ok(&jdata[start..end])
}

impl Ext {
    /// Offline jbd2 replay, following fs/jbd2/recovery.c: scan the log for the
    /// last fully committed transaction, then copy every metadata block it
    /// describes back to its home location (honouring revoke records and
    /// escaped blocks). Afterwards the journal and superblock are marked clean
    /// and INCOMPAT_RECOVER is dropped, exactly like ext4_mark_recovery_complete.
    pub(crate) fn replay_journal(&self) -> Result<u32> {
        let sb = self.read_sb()?;
        let ino = rd_le32(&sb, 0xe0);
        if ino == 0 {
            return Err(Error::new("ext: volume has no journal inode"));
        }
        let raw = self.inode_raw(ino)?;
        let jdata = self.inode_data(&raw)?;
        let bs = self.block_size as usize;
        if jdata.len() < bs * 2 {
            return Err(Error::new("ext: journal is too small"));
        }
        let jsb = jb_at(&jdata, bs, 0)?;
        if be32(jsb, 0) != JBD2_MAGIC || be32(jsb, 4) != JBD2_SB_V2 {
            return Err(Error::new("ext: bad journal superblock"));
        }
        let maxlen = be32(jsb, 0x10) as usize;
        let first = be32(jsb, 0x14) as usize;
        let sequence = be32(jsb, 0x18);
        let start = be32(jsb, 0x1c) as usize;
        Self::check_journal_extent(jdata.len(), bs, maxlen, first, start)?;
        let csum_mode = Self::journal_csum_mode(jsb)?;
        if start == 0 || start >= maxlen || first >= maxlen {
            // nothing logged; just mark the volume clean
            self.finish_recovery(&sb, sequence)?;
            return Ok(0);
        }
        let (csum_v2, csum_v3) = csum_mode.unwrap_or((false, false));
        let feature_incompat = be32(jsb, 0x28);
        let has_64bit = feature_incompat & 0x2 != 0;
        // journal_tag_bytes(): 16 for csum v3, else the 12-byte tag struct
        // minus the 4-byte high block number when 64bit is off
        let tag_size = if csum_v3 {
            16
        } else {
            12 + if csum_v2 { 2 } else { 0 } - if has_64bit { 0 } else { 4 }
        };
        let csum_tail = if csum_v2 || csum_v3 { 4 } else { 0 };
        let adv = |b: usize| -> usize {
            if b + 1 >= maxlen {
                first
            } else {
                b + 1
            }
        };
        // pass 1: find the last transaction that has a commit block
        let mut blk = start;
        let mut seq = sequence;
        let mut revokes: std::collections::HashMap<u64, u32> = std::collections::HashMap::new();
        let mut end = seq;
        loop {
            if blk >= maxlen {
                break;
            }
            let h = jb_at(&jdata, bs, blk)?;
            if be32(h, 0) != JBD2_MAGIC || be32(h, 8) != seq {
                break;
            }
            match be32(h, 4) {
                JBD2_DESCRIPTOR => {
                    blk = adv(blk);
                    // skip one data block per tag
                    let mut off = 12usize;
                    loop {
                        if off + tag_size > bs - csum_tail {
                            break;
                        }
                        let (flags, off2) = if csum_v3 {
                            (be32(h, off + 4), off + 16)
                        } else {
                            (be16(h, off + 6) as u32, off + tag_size)
                        };
                        let mut next = off2;
                        if flags & 2 == 0 {
                            next += 16;
                        }
                        blk = adv(blk);
                        off = next;
                        if flags & 8 != 0 {
                            break;
                        }
                    }
                    continue;
                }
                JBD2_COMMIT => {
                    end = seq + 1;
                    seq += 1;
                    blk = adv(blk);
                    continue;
                }
                JBD2_REVOKE => {
                    let count = be32(h, 12) as usize;
                    let step = if has_64bit { 8 } else { 4 };
                    let mut off = 16usize;
                    while off + step <= count.min(bs) {
                        let n = if has_64bit {
                            ((be32(h, off) as u64) << 32) | be32(h, off + 4) as u64
                        } else {
                            be32(h, off) as u64
                        };
                        revokes.insert(n, seq);
                        off += step;
                    }
                    blk = adv(blk);
                    continue;
                }
                _ => {
                    blk = adv(blk);
                    continue;
                }
            }
        }
        // pass 2: replay every committed transaction below `end`
        let mut blk = start;
        let mut seq = sequence;
        let mut replayed = 0u32;
        while seq < end && blk < maxlen {
            let h = jb_at(&jdata, bs, blk)?;
            if be32(h, 0) != JBD2_MAGIC || be32(h, 8) != seq {
                break;
            }
            match be32(h, 4) {
                JBD2_DESCRIPTOR => {
                    blk = adv(blk);
                    let mut off = 12usize;
                    loop {
                        if off + tag_size > bs - csum_tail {
                            break;
                        }
                        let (mut target, flags, next) = if csum_v3 {
                            let lo = be32(h, off) as u64;
                            let fl = be32(h, off + 4);
                            let hi = be32(h, off + 8) as u64;
                            (lo | (hi << 32), fl, off + 16)
                        } else {
                            let mut t = be32(h, off) as u64;
                            if has_64bit {
                                t |= (be32(h, off + 8) as u64) << 32;
                            }
                            (t, be16(h, off + 6) as u32, off + tag_size)
                        };
                        let mut off_next = next;
                        if flags & 2 == 0 {
                            off_next += 16;
                        }
                        let data = jb_at(&jdata, bs, blk)?.to_vec();
                        blk = adv(blk);
                        off = off_next;
                        let revoked = revokes
                            .get(&target)
                            .map(|s| *s >= seq)
                            .unwrap_or(false);
                        if !revoked && target < self.blocks_count {
                            let mut buf = data;
                            if flags & 1 != 0 {
                                buf[0..4].copy_from_slice(&JBD2_MAGIC.to_be_bytes());
                            }
                            self.write_block(target, &buf)?;
                            replayed += 1;
                        }
                        let _ = &mut target;
                        if flags & 8 != 0 {
                            break;
                        }
                    }
                    continue;
                }
                JBD2_COMMIT => {
                    seq += 1;
                    blk = adv(blk);
                    continue;
                }
                _ => {
                    blk = adv(blk);
                    continue;
                }
            }
        }
        self.finish_recovery(&sb, end)?;
        Ok(replayed)
    }


    /// Verify the jbd2 superblock and the per-block checksums before replaying.
    /// The walk mirrors `replay_journal()` (same tag size / flags / revoke
    /// handling) so a data block that happens to look like a commit header is
    /// skipped as data, not mistaken for one. A failure means a corrupt log;
    /// only `force` may override it.
    /// jbd2 derives csum_v2/csum_v3 from the incompat feature bits, not from
    /// s_checksum_type; a header where the two disagree is not a log we can
    /// verify, so refuse it instead of silently skipping the checks.
    fn journal_csum_mode(jsb: &[u8]) -> Result<Option<(bool, bool)>> {
        let feature_incompat = be32(jsb, 0x28);
        let csum_v2 = feature_incompat & 0x8 != 0;
        let csum_v3 = feature_incompat & 0x10 != 0;
        if csum_v2 && csum_v3 {
            return Err(Error::new("ext: journal has both csum_v2 and csum_v3"));
        }
        match jsb[0x50] {
            0 => {
                if csum_v2 || csum_v3 {
                    return Err(Error::new(
                        "ext: journal checksum type 0 but csum feature set",
                    ));
                }
                Ok(None)
            }
            1 => {
                if !csum_v2 && !csum_v3 {
                    return Err(Error::new(
                        "ext: journal checksum type 1 but no csum feature",
                    ));
                }
                Ok(Some((csum_v2, csum_v3)))
            }
            t => Err(Error::new(format!(
                "ext: unsupported journal checksum type {t} (only 1 = crc32c)"
            ))),
        }
    }

    /// s_maxlen comes from the journal superblock while the block count comes
    /// from i_size; a short inode or a bogus s_first/s_start must be an error,
    /// never a slice panic.
    fn check_journal_extent(
        len: usize,
        bs: usize,
        maxlen: usize,
        first: usize,
        start: usize,
    ) -> Result<()> {
        if bs == 0 || len % bs != 0 {
            return Err(Error::new(format!(
                "ext: journal inode size {len} is not a multiple of the block size {bs}"
            )));
        }
        let n = len / bs;
        if maxlen == 0 || maxlen > n {
            return Err(Error::new(format!(
                "ext: journal superblock maxlen {maxlen} exceeds the journal inode ({n} blocks)"
            )));
        }
        if first >= n {
            return Err(Error::new(format!(
                "ext: journal first block {first} outside journal inode ({n} blocks)"
            )));
        }
        if start != 0 && start >= n {
            return Err(Error::new(format!(
                "ext: journal start block {start} outside journal inode ({n} blocks)"
            )));
        }
        Ok(())
    }

    pub(crate) fn verify_journal_checksums(&self) -> Result<()> {
        let sb = self.read_sb()?;
        let ino = rd_le32(&sb, 0xe0);
        if ino == 0 {
            return Ok(());
        }
        let raw = self.inode_raw(ino)?;
        let jdata = self.inode_data(&raw)?;
        let bs = self.block_size as usize;
        if jdata.len() < bs * 2 {
            return Err(Error::new("ext: journal is too small"));
        }
        let jsb = jb_at(&jdata, bs, 0)?;
        if be32(jsb, 0) != JBD2_MAGIC || be32(jsb, 4) != JBD2_SB_V2 {
            return Err(Error::new("ext: bad journal superblock"));
        }
        if Self::journal_csum_mode(jsb)?.is_none() {
            return Ok(());
        }
        // jbd2_superblock_csum(): crc32c(~0) over journal_superblock_t (1024 B)
        let n = jsb.len().min(1024);
        let mut probe = jsb[..n].to_vec();
        let want = be32(jsb, 0xfc);
        // s_checksum lives at 0xfc..0x100 of journal_superblock_t, not at the
        // end of the 1024-byte block (finish_recovery() already got this right)
        probe[0xfc..0x100].fill(0);
        let got = crc32c(!0u32, &probe);
        if got != want {
            return Err(Error::new(format!(
                "ext: journal superblock checksum mismatch (stored {want:08x}, computed {got:08x}); pass force to replay anyway"
            )));
        }
        // block checksums are keyed with crc32c(~0, s_uuid), not ~0
        let seed = crc32c(!0u32, &jsb[0x30..0x40]);
        let block_csum = |b: &[u8], zero_at: usize| -> u32 {
            let mut v = b.to_vec();
            v[zero_at..zero_at + 4].fill(0);
            crc32c(seed, &v)
        };
        let maxlen = be32(jsb, 0x10) as usize;
        let first = be32(jsb, 0x14) as usize;
        Self::check_journal_extent(jdata.len(), bs, maxlen, first, be32(jsb, 0x1c) as usize)?;
        let feature_incompat = be32(jsb, 0x28);
        let csum_v3 = feature_incompat & 0x10 != 0;
        let has_64bit = feature_incompat & 0x2 != 0;
        let tag_size = if csum_v3 {
            16
        } else {
            12 + if feature_incompat & 0x8 != 0 { 2 } else { 0 } - if has_64bit { 0 } else { 4 }
        };
        let adv = |b: usize| -> usize {
            if b + 1 >= maxlen {
                first
            } else {
                b + 1
            }
        };
        let mut blk = be32(jsb, 0x1c) as usize;
        let mut seq = be32(jsb, 0x18);
        if blk == 0 || blk >= maxlen {
            return Ok(());
        }
        while blk < maxlen && blk < jdata.len() / bs {
            let h = jb_at(&jdata, bs, blk)?;
            if be32(h, 0) != JBD2_MAGIC || be32(h, 8) != seq {
                break;
            }
            match be32(h, 4) {
                JBD2_DESCRIPTOR => {
                    let stored = be32(h, bs - 4);
                    if block_csum(h, bs - 4) != stored {
                        return Err(Error::new(format!(
                            "ext: journal descriptor block {blk} checksum mismatch; pass force to replay anyway"
                        )));
                    }
                    blk = adv(blk);
                    let mut off = 12usize;
                    // jbd2_block_tag_csum_verify(): the tag checksum covers
                    // crc32c(seed, transaction sequence) followed by the whole
                    // data block; v3 stores 32 bits, v2 only the low 16 bits.
                    let tx_seq = seq.to_be_bytes();
                    loop {
                        if off + tag_size > bs - 4 {
                            break;
                        }
                        let (flags, off2) = if csum_v3 {
                            (be32(h, off + 4), off + 16)
                        } else {
                            (be16(h, off + 6) as u32, off + tag_size)
                        };
                        let data = jb_at(&jdata, bs, blk)?;
                        let computed = crc32c(crc32c(seed, &tx_seq), data);
                        let ok = if csum_v3 {
                            be32(h, off + 12) == computed
                        } else {
                            be16(h, off + 4) as u32 == computed & 0xFFFF
                        };
                        if !ok {
                            return Err(Error::new(format!(
                                "ext: journal data block {blk} checksum mismatch in transaction {seq}; pass force to replay anyway"
                            )));
                        }
                        let mut next = off2;
                        if flags & 2 == 0 {
                            next += 16;
                        }
                        blk = adv(blk);
                        off = next;
                        if flags & 8 != 0 {
                            break;
                        }
                    }
                }
                JBD2_COMMIT => {
                    let stored = be32(h, 16);
                    if block_csum(h, 16) != stored {
                        return Err(Error::new(format!(
                            "ext: journal commit block {blk} checksum mismatch; pass force to replay anyway"
                        )));
                    }
                    seq += 1;
                    blk = adv(blk);
                }
                JBD2_REVOKE => {
                    let stored = be32(h, bs - 4);
                    if block_csum(h, bs - 4) != stored {
                        return Err(Error::new(format!(
                            "ext: journal revoke block {blk} checksum mismatch; pass force to replay anyway"
                        )));
                    }
                    blk = adv(blk);
                }
                _ => {
                    blk = adv(blk);
                }
            }
        }
        Ok(())
    }

    /// clear the log and mark the volume clean, then drop INCOMPAT_RECOVER
    fn finish_recovery(&self, sb: &[u8], next_sequence: u32) -> Result<()> {
        let sb = sb.to_vec();
        let ino = rd_le32(&sb, 0xe0);
        if ino != 0 {
            let raw = self.inode_raw(ino)?;
            let jdata = self.inode_data(&raw)?;
            let bs = self.block_size as usize;
            if jdata.len() >= bs {
                let mut jsb = jdata[..bs].to_vec();
                jsb[0x18..0x1c].copy_from_slice(&next_sequence.to_be_bytes());
                jsb[0x1c..0x20].copy_from_slice(&0u32.to_be_bytes());
                jsb[0x20..0x24].copy_from_slice(&0u32.to_be_bytes());
                if jsb[0x50] == 1 {
                    // jbd2_superblock_csum(): crc32c(~0) over the whole
                    // journal_superblock_t with s_checksum zeroed
                    jsb[0xfc..0x100].fill(0);
                    // jbd2_superblock_csum() hashes sizeof(journal_superblock_t),
                    // i.e. 1024 bytes, not the whole journal block
                    let n = jsb.len().min(1024);
                    let c = crc32c(!0u32, &jsb[..n]);
                    jsb[0xfc..0x100].copy_from_slice(&c.to_be_bytes());
                }
                // journal block 0 lives at the first block of the journal file
                let mut first = self.block_map(&raw, 0)?;
                if let Some(b) = first.take() {
                    self.write_block(b, &jsb)?;
                }
            }
        }
        let mut sb = sb;
        let state = rd_le16(&sb, 0x3a);
        sb[0x3a..0x3c].copy_from_slice(&((state | 0x0001) & !0x0002).to_le_bytes());
        let incompat = rd_le32(&sb, 0x60) & !0x4;
        sb[0x60..0x64].copy_from_slice(&incompat.to_le_bytes());
        self.save_sb(&mut sb)
    }
}

/// Incremental writer for one ext2/3/4 file. Data blocks are allocated and
/// written in bounded chunks; the inode's extent tree and size are committed
/// atomically on finish. Dropping an unfinished stream only frees the blocks
/// allocated so far, leaving the pre-existing file contents (if any) as they
/// were after `stream_begin` truncated the file to zero.
pub struct ExtStream {
    ino: u32,
    block_size: usize,
    pending: Vec<u8>,
    runs: Vec<(u64, u64, u64)>,
    next_logical: u64,
    size: u64,
    mtime: Option<u32>,
    failed: bool,
}

const STREAM_FLUSH: usize = 1 << 20;

/// ext4 stores initialized extents as `ee_len` 1..=32768; larger values are
/// interpreted as unwritten extents. Split runs at that limit and merge only
/// adjacent runs that stay within it.
const EXT_MAX_EXTENT_BLOCKS: u64 = 32768;

fn push_extent_run(runs: &mut Vec<(u64, u64, u64)>, mut logical: u64, mut phys: u64, mut len: u64) {
    while len > 0 {
        let mut take = len.min(EXT_MAX_EXTENT_BLOCKS);
        if let Some((l, p, n)) = runs.last_mut() {
            if *l + *n == logical && *p + *n == phys && *n < EXT_MAX_EXTENT_BLOCKS {
                take = take.min(EXT_MAX_EXTENT_BLOCKS - *n);
                *n += take;
                logical += take;
                phys += take;
                len -= take;
                continue;
            }
        }
        runs.push((logical, phys, take));
        logical += take;
        phys += take;
        len -= take;
    }
}

impl Ext {
    /// Start a streaming overwrite/create. The file is created (or truncated)
    /// immediately; call `stream_write` with bounded chunks and `stream_finish`
    /// to commit the extent tree and size.
    pub fn stream_begin(
        &self,
        path: &str,
        mode: Option<u16>,
        mtime: Option<u32>,
    ) -> Result<ExtStream> {
        self.check_writable()?;
        self.create_file_with(path, &[], mode, mtime)?;
        let (parent, name) = Self::split(path);
        let pino = self.resolve_ino(&parent)?;
        let ino = self
            .lookup(pino, &name)?
            .ok_or_else(|| Error::new(format!("ext: {path} disappeared after create")))?;
        Ok(ExtStream {
            ino,
            block_size: self.block_size as usize,
            pending: Vec::new(),
            runs: Vec::new(),
            next_logical: 0,
            size: 0,
            mtime,
            failed: false,
        })
    }

    fn stream_flush_aligned(&self, st: &mut ExtStream, bytes: &[u8]) -> Result<()> {
        let bs = st.block_size;
        if bytes.is_empty() {
            return Ok(());
        }
        if bytes.len() % bs != 0 {
            return Err(Error::new("ext: internal streaming flush is not block aligned"));
        }
        let nblocks = (bytes.len() / bs) as u64;
        let blocks = self.alloc_blocks(nblocks)?;
        for (i, b) in blocks.iter().enumerate() {
            if let Err(e) = self.write_block(*b, &bytes[i * bs..(i + 1) * bs]) {
                let _ = self.free_blocks(&blocks);
                return Err(e);
            }
        }
        let mut i = 0usize;
        while i < blocks.len() {
            let start = blocks[i];
            let mut j = i + 1;
            while j < blocks.len() && blocks[j] == blocks[j - 1] + 1 {
                j += 1;
            }
            push_extent_run(&mut st.runs, st.next_logical, start, (j - i) as u64);
            st.next_logical += (j - i) as u64;
            i = j;
        }
        Ok(())
    }

    /// Feed bytes to a streaming writer. Memory use stays bounded by the
    /// chunk size plus one flush buffer (at most a little over 1 MiB).
    pub fn stream_write(&self, st: &mut ExtStream, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        st.size = st
            .size
            .checked_add(data.len() as u64)
            .ok_or_else(|| Error::new("ext: file size overflow"))?;
        st.pending.extend_from_slice(data);
        if st.pending.len() >= STREAM_FLUSH {
            let n = (st.pending.len() / st.block_size) * st.block_size;
            if n >= STREAM_FLUSH {
                let rest = st.pending.split_off(n);
                let chunk = std::mem::replace(&mut st.pending, rest);
                if let Err(e) = self.stream_flush_aligned(st, &chunk) {
                    st.failed = true;
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    pub fn stream_abort(&self, st: ExtStream) {
        let mut blocks = Vec::new();
        for (_, start, len) in st.runs {
            for k in 0..len {
                blocks.push(start + k);
            }
        }
        if !blocks.is_empty() {
            let _ = self.free_blocks(&blocks);
        }
    }

    /// Commit a streaming writer: write the final partial block, rebuild the
    /// extent tree and inode size, and release no data (none was held back).
    pub fn stream_finish(&self, mut st: ExtStream) -> Result<()> {
        if st.failed {
            self.stream_abort(st);
            return Err(Error::new(
                "ext: streaming write failed earlier and was discarded",
            ));
        }
        let bs = st.block_size;
        if !st.pending.is_empty() {
            let n = st.pending.len();
            let mut chunk = std::mem::take(&mut st.pending);
            if n % bs != 0 {
                chunk.resize(n + (bs - n % bs), 0);
            }
            if let Err(e) = self.stream_flush_aligned(&mut st, &chunk) {
                self.stream_abort(st);
                return Err(e);
            }
        }
        let total_blocks: u64 = st.runs.iter().map(|r| r.2).sum();
        let mut inode = match self.inode_raw(st.ino) {
            Ok(v) => v,
            Err(e) => {
                self.stream_abort(st);
                return Err(e);
            }
        };
        let sectors = total_blocks * (bs as u64) / 512;
        let new_meta = match self.set_extents(st.ino, &mut inode, &st.runs, st.size, sectors) {
            Ok(m) => m,
            Err(e) => {
                self.stream_abort(st);
                return Err(e);
            }
        };
        let t = st.mtime.unwrap_or_else(now);
        inode[8..12].copy_from_slice(&t.to_le_bytes());
        inode[12..16].copy_from_slice(&t.to_le_bytes());
        inode[16..20].copy_from_slice(&t.to_le_bytes());
        if let Err(e) = self.write_inode(st.ino, &mut inode) {
            self.stream_abort(st);
            if !new_meta.is_empty() {
                let _ = self.free_blocks(&new_meta);
            }
            return Err(e);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{push_extent_run, EXT_MAX_EXTENT_BLOCKS};

    #[test]
    fn extent_runs_are_split_at_ee_len_limit() {
        let mut runs = Vec::new();
        push_extent_run(&mut runs, 0, 100, EXT_MAX_EXTENT_BLOCKS + 5);
        assert_eq!(
            runs,
            vec![
                (0, 100, EXT_MAX_EXTENT_BLOCKS),
                (EXT_MAX_EXTENT_BLOCKS, 100 + EXT_MAX_EXTENT_BLOCKS, 5),
            ]
        );
        // A later adjacent allocation must not push the second run over the cap.
        push_extent_run(&mut runs, EXT_MAX_EXTENT_BLOCKS + 5, 100 + EXT_MAX_EXTENT_BLOCKS + 5, 7);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[1].2, 12);
        assert!(runs.iter().all(|r| r.2 <= EXT_MAX_EXTENT_BLOCKS));
    }

    #[test]
    fn extent_runs_merge_up_to_limit_only() {
        let mut runs = Vec::new();
        push_extent_run(&mut runs, 0, 50, 10);
        push_extent_run(&mut runs, 10, 60, 5);
        assert_eq!(runs, vec![(0, 50, 15)]);
        push_extent_run(&mut runs, 15, 100, 3);
        assert_eq!(runs, vec![(0, 50, 15), (15, 100, 3)]);
        let mut big = Vec::new();
        push_extent_run(&mut big, 0, 0, EXT_MAX_EXTENT_BLOCKS * 2 + 1);
        assert_eq!(big.len(), 3);
        assert_eq!(big[0].2, EXT_MAX_EXTENT_BLOCKS);
        assert_eq!(big[1].2, EXT_MAX_EXTENT_BLOCKS);
        assert_eq!(big[2], (EXT_MAX_EXTENT_BLOCKS * 2, EXT_MAX_EXTENT_BLOCKS * 2, 1));
    }
}
