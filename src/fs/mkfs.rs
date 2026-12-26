// SPDX-License-Identifier: GPL-2.0-or-later
//! Minimal, dependency-free formatters for ext4 and FAT.
//!
//! The layouts follow the on-disk rules used by e2fsprogs' `mke2fs` and
//! dosfstools' `mkfs.fat`: ext4 gets a 4 KiB block group with a primary
//! superblock/GDT and one backup superblock/GDT per group; FAT gets a
//! boot sector, two FATs, a fixed root (FAT12/16) or a root cluster (FAT32).
//! It deliberately does not create a journal or lost+found, and ext4 is
//! formatted without metadata_csum so the existing writer can maintain it.

use crate::io::{BlockDevice, Error, Result};

const EXT_BLOCK_SIZE: u32 = 4096;
const EXT_BLOCKS_PER_GROUP: u32 = 32768;
const EXT_INODE_SIZE: u32 = 256;
const EXT_GDT_ENTRY: u32 = 32;

const FAT_SECTOR: u64 = 512;

#[derive(Clone, Debug)]
pub struct FormatOptions {
    pub label: String,
    pub block_size: u32,
    pub fat_bits: Option<u32>,
    pub uuid: Option<[u8; 16]>,
}

impl Default for FormatOptions {
    fn default() -> Self {
        FormatOptions {
            label: "QEMUFS".to_string(),
            block_size: EXT_BLOCK_SIZE,
            fat_bits: None,
            uuid: None,
        }
    }
}

pub fn format(dev: &dyn BlockDevice, fstype: &str, opts: &FormatOptions) -> Result<()> {
    if !dev.writable() {
        return Err(Error::new("mkfs: image is read-only; open with writable=True"));
    }
    match fstype.to_ascii_lowercase().as_str() {
        "ext4" | "ext" => format_ext4(dev, opts),
        "erofs" => super::erofs_write::format_erofs(dev, opts),
        "iso" | "iso9660" => super::iso9660::format_iso(dev, opts),
        "fat" => format_fat(dev, opts),
        "fat32" => {
            let mut o = opts.clone();
            o.fat_bits = Some(32);
            format_fat(dev, &o)
        }
        "fat16" => {
            let mut o = opts.clone();
            o.fat_bits = Some(16);
            format_fat(dev, &o)
        }
        "fat12" => {
            let mut o = opts.clone();
            o.fat_bits = Some(12);
            format_fat(dev, &o)
        }
        other => Err(Error::new(format!(
            "mkfs: unknown filesystem {other:?}; supported: ext4, erofs, fat, fat12, fat16, fat32, iso9660"
        ))),
    }
}

fn ceil_div(a: u64, b: u64) -> u64 {
    (a + b - 1) / b
}

fn now() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

fn random_bytes() -> [u8; 16] {
    let mut x = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
        ^ (std::process::id() as u64).rotate_left(17);
    let mut out = [0u8; 16];
    for b in &mut out {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *b = (x >> 24) as u8;
    }
    out[6] = (out[6] & 0x0f) | 0x40;
    out[8] = (out[8] & 0x3f) | 0x80;
    out
}

fn label_bytes(label: &str, n: usize) -> Vec<u8> {
    let mut v = label.as_bytes().to_vec();
    v.truncate(n);
    v.resize(n, 0);
    v
}

fn wr16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn wr32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn write_block(dev: &dyn BlockDevice, bs: u32, block: u64, data: &[u8]) -> Result<()> {
    dev.write_at(data, block * bs as u64)
}

fn ext_superblock(
    total_blocks: u64,
    groups: u32,
    inodes_per_group: u32,
    free_blocks: u64,
    free_inodes: u32,
    uuid: [u8; 16],
    label: &str,
) -> Vec<u8> {
    let mut sb = vec![0u8; 1024];
    wr32(&mut sb, 0x00, groups * inodes_per_group);
    wr32(&mut sb, 0x04, total_blocks as u32);
    wr32(&mut sb, 0x08, 0);
    wr32(&mut sb, 0x0c, free_blocks as u32);
    wr32(&mut sb, 0x10, free_inodes);
    wr32(&mut sb, 0x14, 0);
    wr32(&mut sb, 0x18, 2); // log block size: 4096
    wr32(&mut sb, 0x1c, 2);
    wr32(&mut sb, 0x20, EXT_BLOCKS_PER_GROUP);
    wr32(&mut sb, 0x24, EXT_BLOCKS_PER_GROUP);
    wr32(&mut sb, 0x28, inodes_per_group);
    wr32(&mut sb, 0x2c, now());
    wr32(&mut sb, 0x30, now());
    wr16(&mut sb, 0x34, 0);
    wr16(&mut sb, 0x36, 0xffff);
    wr16(&mut sb, 0x38, 0xef53);
    wr16(&mut sb, 0x3a, 1); // clean
    wr16(&mut sb, 0x3c, 1); // continue on error
    wr16(&mut sb, 0x3e, 0);
    wr32(&mut sb, 0x40, now());
    wr32(&mut sb, 0x44, 0);
    wr32(&mut sb, 0x48, 0); // Linux
    wr32(&mut sb, 0x4c, 1); // dynamic revision
    wr16(&mut sb, 0x50, 0);
    wr16(&mut sb, 0x52, 0);
    wr32(&mut sb, 0x54, 11); // first non-reserved inode
    wr16(&mut sb, 0x58, EXT_INODE_SIZE as u16);
    wr16(&mut sb, 0x5a, 0);
    wr32(&mut sb, 0x5c, 0x8); // compatible: ext_attr (inodes carry i_extra_isize)
    wr32(&mut sb, 0x60, 0x42); // filetype + extents
    wr32(&mut sb, 0x64, 0x2 | 0x40); // large_file + extra_isize
    sb[0x68..0x78].copy_from_slice(&uuid);
    sb[0x78..0x88].copy_from_slice(&label_bytes(label, 16));
    sb
}

fn ext_inode(root_block: u64, mtime: u32) -> Vec<u8> {
    let mut inode = vec![0u8; EXT_INODE_SIZE as usize];
    wr16(&mut inode, 0, 0o40755);
    wr16(&mut inode, 2, 0);
    wr32(&mut inode, 4, EXT_BLOCK_SIZE);
    wr32(&mut inode, 8, mtime);
    wr32(&mut inode, 12, mtime);
    wr32(&mut inode, 16, mtime);
    wr32(&mut inode, 20, 0);
    wr16(&mut inode, 24, 0);
    wr16(&mut inode, 26, 2);
    wr32(&mut inode, 28, EXT_BLOCK_SIZE / 512);
    wr32(&mut inode, 32, 0x0008_0000); // EXT4_EXTENTS_FL
    wr32(&mut inode, 36, 0);
    inode[40..42].copy_from_slice(&[0x0a, 0xf3]); // extent header magic
    wr16(&mut inode, 42, 1); // one extent
    wr16(&mut inode, 44, 4);
    wr16(&mut inode, 46, 0);
    wr32(&mut inode, 48, 0);
    wr32(&mut inode, 52, 0); // logical block
    wr16(&mut inode, 56, 1); // length
    wr16(&mut inode, 58, 0); // start high
    wr32(&mut inode, 60, root_block as u32);
    wr32(&mut inode, 100, 0);
    wr32(&mut inode, 104, 0);
    wr32(&mut inode, 108, 0);
    wr16(&mut inode, 128, 32); // i_extra_isize
    inode
}

fn ext_root_dir() -> Vec<u8> {
    let bs = EXT_BLOCK_SIZE as usize;
    let mut b = vec![0u8; bs];
    b[0..4].copy_from_slice(&2u32.to_le_bytes());
    b[4..6].copy_from_slice(&12u16.to_le_bytes());
    b[6] = 1;
    b[7] = 2;
    b[8] = b'.';
    b[12..16].copy_from_slice(&2u32.to_le_bytes());
    b[16..18].copy_from_slice(&((bs - 12) as u16).to_le_bytes());
    b[18] = 2;
    b[19] = 2;
    b[20] = b'.';
    b[21] = b'.';
    b
}

/// Clear the leading 4 KiB before laying down a new filesystem.
///
/// Every format we write has a fixed signature inside that window: FAT/NTFS
/// boot sectors and MBR/GPT headers at offset 0, and the ext/EROFS superblock
/// at offset 1024. A cross-format rewrite only overwrites its own structures,
/// so FAT32 (32 reserved sectors, first write at 512) would leave a stale ext4
/// or EROFS superblock at 1024 that `fs::detect` probes before FAT. The image
/// is a perfectly valid FAT32 to `file` and `fsck.fat`, yet qemu-fs would hand
/// back the old filesystem and writes would land in its structures. Zeroing
/// first also keeps ext4 from leaving an old FAT boot sector for `fsck.fat`.
fn wipe_leading(dev: &dyn BlockDevice) -> Result<()> {
    let n = dev.size().min(4096) as usize;
    if n == 0 {
        return Ok(());
    }
    dev.write_at(&vec![0u8; n], 0)
}

fn format_ext4(dev: &dyn BlockDevice, opts: &FormatOptions) -> Result<()> {
    let bs = opts.block_size;
    if bs != EXT_BLOCK_SIZE {
        return Err(Error::new(format!(
            "mkfs ext4: block_size {bs} is not supported yet; use 4096"
        )));
    }
    let size = dev.size();
    if size % bs as u64 != 0 {
        return Err(Error::new(format!(
            "mkfs ext4: image size {size} is not a multiple of {bs}"
        )));
    }
    let total_blocks = size / bs as u64;
    if total_blocks == 0 || total_blocks > u32::MAX as u64 {
        return Err(Error::new("mkfs ext4: image is too small or too large"));
    }
    let bpg = EXT_BLOCKS_PER_GROUP as u64;
    let groups = ceil_div(total_blocks, bpg) as u32;
    let gdt_blocks = ceil_div(groups as u64 * EXT_GDT_ENTRY as u64, bs as u64) as u64;
    let last_blocks = total_blocks - (groups as u64 - 1) * bpg;
    let fixed_last = if groups == 1 {
        3 + gdt_blocks + 1
    } else {
        3 + gdt_blocks
    };
    let max_ipg = if last_blocks > fixed_last {
        (last_blocks - fixed_last) * bs as u64 / EXT_INODE_SIZE as u64
    } else {
        0
    };
    let desired = ((size / 16384).max(16) / groups as u64).min(32768);
    let mut ipg = desired.min(max_ipg);
    ipg = (ipg / 8) * 8;
    if ipg < 16 {
        ipg = 16;
    }
    if ipg > max_ipg {
        return Err(Error::new(format!(
            "mkfs ext4: image has only {last_blocks} blocks in its last group, not enough for inode table"
        )));
    }
    let ipg = ipg as u32;
    if groups as u64 * ipg as u64 > u32::MAX as u64 {
        return Err(Error::new("mkfs ext4: too many inodes for ext4 without 64bit"));
    }
    let table_blocks = ceil_div(ipg as u64 * EXT_INODE_SIZE as u64, bs as u64);

    #[derive(Clone)]
    struct G {
        start: u64,
        nblocks: u64,
        bb: u64,
        ib: u64,
        it: u64,
        used: u64,
        free_inodes: u16,
        used_dirs: u16,
    }
    let mut layouts = Vec::with_capacity(groups as usize);
    let mut total_used = 0u64;
    for g in 0..groups {
        let start = g as u64 * bpg;
        let nblocks = (total_blocks - start).min(bpg);
        let bb = start + 1 + gdt_blocks;
        let ib = start + 2 + gdt_blocks;
        let it = start + 3 + gdt_blocks;
        let used = 3 + gdt_blocks + table_blocks + if g == 0 { 1 } else { 0 };
        if used > nblocks {
            return Err(Error::new(format!(
                "mkfs ext4: group {g} needs {used} metadata blocks but has {nblocks}"
            )));
        }
        let free_inodes = if g == 0 { ipg as u16 - 10 } else { ipg as u16 };
        total_used += used;
        layouts.push(G {
            start,
            nblocks,
            bb,
            ib,
            it,
            used,
            free_inodes,
            used_dirs: if g == 0 { 1 } else { 0 },
        });
    }
    let free_blocks = total_blocks - total_used;
    let free_inodes = groups as u32 * ipg - 10;
    let uuid = opts.uuid.unwrap_or_else(random_bytes);
    let t = now();
    let sb = ext_superblock(
        total_blocks,
        groups,
        ipg,
        free_blocks,
        free_inodes,
        uuid,
        &opts.label,
    );

    // Nothing below writes bytes 0..1024, so clear the whole signature window
    // first; otherwise a previous FAT/EROFS image keeps its probe magic.
    wipe_leading(dev)?;

    // Primary superblock at byte 1024, then the primary GDT in the next block.
    dev.write_at(&sb, 1024)?;
    let mut gdt = vec![0u8; (gdt_blocks * bs as u64) as usize];
    for (g, l) in layouts.iter().enumerate() {
        let o = g * EXT_GDT_ENTRY as usize;
        wr32(&mut gdt, o, l.bb as u32);
        wr32(&mut gdt, o + 4, l.ib as u32);
        wr32(&mut gdt, o + 8, l.it as u32);
        wr16(&mut gdt, o + 0x0c, (l.nblocks - l.used) as u16);
        wr16(&mut gdt, o + 0x0e, l.free_inodes);
        wr16(&mut gdt, o + 0x10, l.used_dirs);
    }
    write_block(dev, bs, 1, &gdt)?;

    // Group 0 inode table and root directory.
    let table_bytes = (table_blocks * bs as u64) as usize;
    write_block(dev, bs, layouts[0].it, &vec![0u8; table_bytes])?;
    let root = layouts[0].it + table_blocks;
    write_block(dev, bs, root, &ext_root_dir())?;
    dev.write_at(
        &ext_inode(root, t),
        (layouts[0].it * bs as u64) + EXT_INODE_SIZE as u64,
    )?;

    for l in &layouts {
        let mut bbm = vec![0u8; bs as usize];
        for i in 0..l.used as usize {
            bbm[i / 8] |= 1 << (i % 8);
        }
        for i in l.nblocks as usize..bs as usize * 8 {
            bbm[i / 8] |= 1 << (i % 8);
        }
        write_block(dev, bs, l.bb, &bbm)?;
        let mut ibm = vec![0u8; bs as usize];
        if l.start == 0 {
            for i in 0..10usize {
                ibm[i / 8] |= 1 << (i % 8);
            }
        }
        for i in ipg as usize..bs as usize * 8 {
            ibm[i / 8] |= 1 << (i % 8);
        }
        write_block(dev, bs, l.ib, &ibm)?;
        if l.start != 0 {
            write_block(dev, bs, l.it, &vec![0u8; table_bytes])?;
            let mut bsb = sb.clone();
            wr16(&mut bsb, 0x5a, (l.start / bpg) as u16);
            dev.write_at(&bsb, l.start * bs as u64)?;
            write_block(dev, bs, l.start + 1, &gdt)?;
        }
    }
    Ok(())
}

const FAT12_END: u32 = 0xff8;
const FAT16_END: u32 = 0xfff8;
const FAT32_END: u32 = 0x0fff_fff8;

fn fat_entry_write(fat: &mut [u8], bits: u32, index: u64, value: u32) {
    match bits {
        12 => {
            let off = (index * 3 / 2) as usize;
            if index & 1 == 0 {
                fat[off] = value as u8;
                fat[off + 1] = (fat[off + 1] & 0xf0) | ((value >> 8) as u8 & 0x0f);
            } else {
                fat[off] = (fat[off] & 0x0f) | (((value & 0x0f) as u8) << 4);
                fat[off + 1] = (value >> 4) as u8;
            }
        }
        16 => {
            let off = (index * 2) as usize;
            fat[off..off + 2].copy_from_slice(&(value as u16).to_le_bytes());
        }
        _ => {
            let off = (index * 4) as usize;
            fat[off..off + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
}

fn fat_geometry(
    total_sectors: u64,
    bits: u32,
    reserved: u64,
    root_entries: u64,
    fats: u64,
) -> Option<(u32, u32, u64)> {
    let root_sectors = ceil_div(root_entries * 32, FAT_SECTOR);
    let mut best = None;
    for spc in 1u32..=64 {
        if !spc.is_power_of_two() {
            continue;
        }
        let mut fat_size = 1u32;
        let mut clusters = 0u64;
        for _ in 0..32 {
            let overhead = reserved + fats * fat_size as u64 + root_sectors;
            let data = total_sectors.saturating_sub(overhead);
            clusters = data / spc as u64;
            let bytes = ceil_div((clusters + 2) * bits as u64, 8);
            let new_size = ceil_div(bytes, FAT_SECTOR) as u32;
            if new_size <= fat_size {
                break;
            }
            fat_size = new_size;
        }
        let ok = match bits {
            12 => clusters > 0 && clusters < 4085,
            16 => (4085..=65524).contains(&clusters),
            _ => (65525..=0x0fff_fff5).contains(&clusters),
        };
        if ok {
            best = Some((spc, fat_size, clusters));
        }
        if bits == 12 {
            break;
        }
    }
    best
}

fn format_fat(dev: &dyn BlockDevice, opts: &FormatOptions) -> Result<()> {
    let size = dev.size();
    let total = size / FAT_SECTOR;
    if total == 0 {
        return Err(Error::new("mkfs fat: image is smaller than one sector"));
    }
    let bits = match opts.fat_bits {
        Some(12 | 16 | 32) => opts.fat_bits.unwrap(),
        Some(n) => {
            return Err(Error::new(format!(
                "mkfs fat: invalid fat_bits {n}; use 12, 16 or 32"
            )))
        }
        None => {
            let bytes = total * FAT_SECTOR;
            if bytes >= 64 << 20 {
                32
            } else if bytes >= 4 << 20 {
                16
            } else {
                12
            }
        }
    };
    let (reserved, root_entries, fats) = match bits {
        32 => (32u64, 0u64, 2u64),
        16 => (1u64, 512u64, 2u64),
        _ => (1u64, 224u64, 2u64),
    };
    let (spc, fat_size, clusters) = fat_geometry(total, bits, reserved, root_entries, fats)
        .ok_or_else(|| {
            Error::new(format!(
                "mkfs fat: image of {total} sectors cannot satisfy FAT{bits} cluster count; \
                 choose another --fat-bits or a different size"
            ))
        })?;
    let fat_bytes = fat_size as usize * FAT_SECTOR as usize;
    let mut fat = vec![0u8; fat_bytes];
    let rb = random_bytes();
    let serial = [rb[0], rb[1], rb[2], rb[3]];
    let end = match bits {
        12 => FAT12_END,
        16 => FAT16_END,
        _ => FAT32_END,
    };
    fat_entry_write(&mut fat, bits, 0, end);
    let eoc = match bits {
        12 => 0xfff,
        16 => 0xffff,
        _ => 0x0fff_ffff,
    };
    fat_entry_write(&mut fat, bits, 1, eoc);
    if bits == 32 {
        fat_entry_write(&mut fat, bits, 2, eoc);
    }

    let mut bs = vec![0u8; FAT_SECTOR as usize];
    bs[0] = 0xeb;
    bs[1] = if bits == 32 { 0x58 } else { 0x3c };
    bs[2] = 0x90;
    bs[3..11].copy_from_slice(b"QEMUFS  ");
    wr16(&mut bs, 11, 512);
    bs[13] = spc as u8;
    wr16(&mut bs, 14, reserved as u16);
    bs[16] = fats as u8;
    wr16(&mut bs, 17, root_entries as u16);
    if bits == 32 || total > 0xffff {
        wr16(&mut bs, 19, 0);
        wr32(&mut bs, 32, total as u32);
    } else {
        wr16(&mut bs, 19, total as u16);
        wr32(&mut bs, 32, 0);
    }
    bs[21] = 0xf8;
    if bits != 32 {
        wr16(&mut bs, 22, fat_size as u16);
    }
    wr16(&mut bs, 24, 32);
    wr16(&mut bs, 26, 64);
    wr32(&mut bs, 28, 0);
    let label11 = {
        let mut v = opts.label.as_bytes().to_vec();
        v.truncate(11);
        for b in &mut v {
            if !(0x20..=0x7e).contains(b) {
                *b = b'_';
            }
        }
        v.resize(11, b' ');
        v
    };
    if bits == 32 {
        wr32(&mut bs, 36, fat_size);
        wr32(&mut bs, 44, 2); // root cluster
        wr16(&mut bs, 48, 1); // FSInfo
        wr16(&mut bs, 50, 6); // backup boot
        bs[64] = 0x80;
        bs[66] = 0x29;
        bs[67..71].copy_from_slice(&serial);
        bs[71..82].copy_from_slice(&label11);
        bs[82..90].copy_from_slice(b"FAT32   ");
    } else {
        wr16(&mut bs, 22, fat_size as u16);
        bs[36] = 0x80;
        bs[38] = 0x29;
        bs[39..43].copy_from_slice(&serial);
        bs[43..54].copy_from_slice(&label11);
        bs[54..62].copy_from_slice(if bits == 16 { b"FAT16   " } else { b"FAT12   " });
    }
    bs[510] = 0x55;
    bs[511] = 0xaa;
    // FAT32's reserved area spans 0..16 KiB but only 0/512 and the FAT/root
    // regions are written; clear offset 1024 so no old ext/EROFS superblock
    // survives and wins the next `detect`.
    wipe_leading(dev)?;
    dev.write_at(&bs, 0)?;
    dev.write_at(&fat, reserved * FAT_SECTOR)?;
    dev.write_at(&fat, (reserved + fat_size as u64) * FAT_SECTOR)?;

    let root_off = (reserved + fats * fat_size as u64) * FAT_SECTOR;
    let root_bytes = if bits == 32 {
        spc as u64 * FAT_SECTOR
    } else {
        ceil_div(root_entries * 32, FAT_SECTOR) * FAT_SECTOR
    };
    let mut root = vec![0u8; root_bytes as usize];
    if !opts.label.is_empty() {
        root[0..11].copy_from_slice(&label11);
        root[11] = 0x08;
    }
    dev.write_at(&root, root_off)?;

    if bits == 32 {
        let mut fsinfo = vec![0u8; FAT_SECTOR as usize];
        wr32(&mut fsinfo, 0, 0x4161_5252);
        wr32(&mut fsinfo, 484, 0x6141_7272);
        wr32(&mut fsinfo, 488, clusters.saturating_sub(1) as u32);
        wr32(&mut fsinfo, 492, 3);
        wr32(&mut fsinfo, 508, 0xaa55_0000);
        dev.write_at(&fsinfo, FAT_SECTOR)?;
        dev.write_at(&bs, 6 * FAT_SECTOR)?;
        dev.write_at(&fsinfo, 7 * FAT_SECTOR)?;
    }
    Ok(())
}
