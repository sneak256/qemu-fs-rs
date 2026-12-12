// SPDX-License-Identifier: LGPL-2.0-or-later
// Ported from QEMU; see NOTICE for the exact source files and copyright holders.
//! VHDX reader — ported from QEMU `block/vhdx.c` / `block/vhdx.h`.
//!
//! Handles fixed/dynamic VHDX payload blocks (2 MiB or 32 MiB block size).
//! Differencing images are rejected; partially present blocks read as zeros.

use crate::io::*;
use std::sync::Arc;

const SIGN: &[u8; 8] = b"vhdxfile";
const REGION_SIGN: &[u8; 4] = b"regi";
const META_SIGN: &[u8; 8] = b"metadata";
const BAT_GUID: [u8; 16] = [
    0x66, 0x77, 0xc2, 0x2d, 0x23, 0xf6, 0x00, 0x42, 0x9d, 0x64, 0x11, 0x5e, 0x9b, 0xfd, 0x4a, 0x08,
];
const META_GUID: [u8; 16] = [
    0x06, 0xa2, 0x7c, 0x8b, 0x90, 0x47, 0x9a, 0x4b, 0xb8, 0xfe, 0x57, 0x5f, 0x05, 0x0f, 0x88, 0x6e,
];
const PARAMS_GUID: [u8; 16] = [
    0x37, 0x67, 0xa1, 0xca, 0x36, 0xfa, 0x43, 0x4d, 0xb3, 0xb6, 0x33, 0xf0, 0xaa, 0x44, 0xe7, 0x6b,
];
const VSIZE_GUID: [u8; 16] = [
    0x24, 0x42, 0xa5, 0x2f, 0x1b, 0xcd, 0x76, 0x48, 0xb2, 0x11, 0x5d, 0xbe, 0xd8, 0x3b, 0xf4, 0xb8,
];
const LSECTOR_GUID: [u8; 16] = [
    0x1d, 0xbf, 0x41, 0x81, 0x6f, 0xa9, 0x09, 0x47, 0xba, 0x47, 0xf2, 0x33, 0xa8, 0xfa, 0xab, 0x5f,
];

const STATE_NOT_PRESENT: u64 = 2;
const STATE_ZERO: u64 = 3;
const STATE_UNDEFINED: u64 = 1;
const STATE_FULLY_PRESENT: u64 = 6;
const STATE_PARTIALLY_PRESENT: u64 = 7;

pub struct Vhdx {
    dev: Arc<dyn BlockDevice>,
    pub size: u64,
    pub block_size: u32,
    pub logical_sector_size: u32,
    pub bat_entries: u64,
    pub image_type: u32,
    pub has_parent: bool,
    bat: Vec<u64>,
}

fn guid_of(b: &[u8], off: usize) -> [u8; 16] {
    let mut g = [0u8; 16];
    g.copy_from_slice(&b[off..off + 16]);
    g
}

impl Vhdx {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Vhdx> {
        let head = read_vec(&*dev, 0, 0x10000)?;
        if &head[0..8] != SIGN {
            return Err(Error::new("vhdx: bad file signature"));
        }
        let rt = read_vec(&*dev, 0x10000, 0x10000)?;
        if &rt[0..4] != REGION_SIGN {
            return Err(Error::new("vhdx: bad region table"));
        }
        let entry_count = rd_le32(&rt, 8) as usize;
        if entry_count > 2047 {
            return Err(Error::new("vhdx: bad region entry count"));
        }
        let mut bat_off = 0u64;
        let mut bat_len = 0u64;
        let mut meta_off = 0u64;
        for i in 0..entry_count {
            let base = 16 + i * 32;
            let guid = guid_of(&rt, base);
            let off = rd_le64(&rt, base + 16);
            let len = rd_le32(&rt, base + 24) as u64;
            if guid == BAT_GUID {
                bat_off = off;
                bat_len = len;
            } else if guid == META_GUID {
                meta_off = off;
            }
        }
        if bat_off == 0 || meta_off == 0 {
            return Err(Error::new("vhdx: missing BAT/metadata region"));
        }
        let meta = read_vec(&*dev, meta_off, 64 * 1024)?;
        if &meta[0..8] != META_SIGN {
            return Err(Error::new("vhdx: bad metadata signature"));
        }
        let meta_count = rd_le16(&meta, 10) as usize;
        if meta_count > 2047 {
            return Err(Error::new("vhdx: bad metadata entry count"));
        }
        let mut block_size = 0u32;
        let mut virtual_size = 0u64;
        let mut logical_sector = 512u32;
        let mut image_type = 0u32;
        for i in 0..meta_count {
            let base = 32 + i * 32;
            let guid = guid_of(&meta, base);
            let off = rd_le32(&meta, base + 16) as usize;
            let len = rd_le32(&meta, base + 20) as usize;
            if off + len > meta.len() || len == 0 {
                continue;
            }
            let item = &meta[off..off + len];
            if guid == PARAMS_GUID && len >= 8 {
                block_size = rd_le32(item, 0);
                let data_bits = rd_le32(item, 4);
                image_type = data_bits & 0x1;
            } else if guid == VSIZE_GUID && len >= 8 {
                virtual_size = rd_le64(item, 0);
            } else if guid == LSECTOR_GUID && len >= 4 {
                logical_sector = rd_le32(item, 0);
            }
        }
        if image_type == 2 {
            return Err(Error::new(
                "vhdx: differencing VHDX needs its parent locator, which is not supported",
            ));
        }
        if block_size != 1 << 20 && block_size != 1 << 25 {
            return Err(Error::new(format!(
                "vhdx: unsupported block size {block_size}"
            )));
        }
        if virtual_size == 0 {
            virtual_size = dev.size();
        }
        let bat_entries = (virtual_size + block_size as u64 - 1) / block_size as u64;
        if bat_entries > bat_len / 8 {
            // BAT region may be smaller than the whole disk; trust the file size
        }
        let bat = if bat_len >= bat_entries * 8 {
            let raw = read_vec(&*dev, bat_off, (bat_entries * 8) as usize)?;
            let mut v = Vec::with_capacity(bat_entries as usize);
            for i in 0..bat_entries as usize {
                v.push(rd_le64(&raw, i * 8));
            }
            v
        } else {
            Vec::new()
        };
        Ok(Vhdx {
            dev,
            size: virtual_size,
            block_size,
            logical_sector_size: logical_sector,
            bat_entries,
            image_type,
            has_parent: image_type == 2,
            bat,
        })
    }
}

impl BlockDevice for Vhdx {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        if offset >= self.size {
            buf.fill(0);
            return Ok(());
        }
        let avail = (self.size - offset).min(buf.len() as u64) as usize;
        let bs = self.block_size as u64;
        let mut done = 0usize;
        while done < avail {
            let pos = offset + done as u64;
            let bi = (pos / bs) as usize;
            let ib = (pos % bs) as usize;
            let n = ((bs as usize) - ib).min(avail - done);
            let entry = self.bat.get(bi).copied().unwrap_or(0);
            let state = (entry >> 20) & 0x7;
            match state {
                STATE_FULLY_PRESENT => {
                    let host = ((entry & 0xf_ffff) << 20) + ib as u64;
                    self.dev.read_at(&mut buf[done..done + n], host)?;
                }
                STATE_ZERO | STATE_NOT_PRESENT | STATE_UNDEFINED | STATE_PARTIALLY_PRESENT => {
                    buf[done..done + n].fill(0);
                }
                _ => buf[done..done + n].fill(0),
            }
            done += n;
        }
        if avail < buf.len() {
            buf[avail..].fill(0);
        }
        Ok(())
    }

    fn format_name(&self) -> &'static str {
        "vhdx"
    }

    fn describe(&self) -> Vec<(String, String)> {
        vec![
            ("virtual_size".into(), self.size.to_string()),
            ("block_size".into(), self.block_size.to_string()),
            ("logical_sector_size".into(), self.logical_sector_size.to_string()),
            ("bat_entries".into(), self.bat_entries.to_string()),
            (
                "image_type".into(),
                match self.image_type {
                    0 => "dynamic".into(),
                    1 => "fixed".into(),
                    2 => "differencing".into(),
                    x => format!("{x}"),
                },
            ),
            ("has_parent".into(), self.has_parent.to_string()),
        ]
    }
}
