// SPDX-License-Identifier: MIT
// Ported from QEMU (see NOTICE); Copyright (c) 2003-2008 Fabrice Bellard and QEMU contributors.
//! VPC / VHD (Microsoft Virtual PC) reader — ported from QEMU `block/vpc.c`.

use crate::io::*;
use std::sync::Arc;

const COOKIE_FOOTER: &[u8; 8] = b"conectix";
const COOKIE_DYNAMIC: &[u8; 8] = b"cxsparse";
const VHD_TYPE_FIXED: u32 = 2;
const VHD_TYPE_DYNAMIC: u32 = 3;
const VHD_TYPE_DIFF: u32 = 4;

pub struct Vpc {
    dev: Arc<dyn BlockDevice>,
    pub size: u64,
    pub disk_type: u32,
    pub version: u32,
    pub block_size: u32,
    pub max_table_entries: u32,
    pub creator: String,
    pub creator_app: String,
    pub creator_os: String,
    pub uuid: String,
    pub current_size: u64,
    pub orig_size: u64,
    bat: Vec<u32>,
    bitmap_size: u64,
}

fn parse_uuid(b: &[u8]) -> String {
    if b.len() < 16 || b.iter().all(|&x| x == 0) {
        return String::new();
    }
    // VHD stores UUID as big-endian bytes
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

impl Vpc {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Vpc> {
        let len = dev.size();
        if len < 512 {
            return Err(Error::new("vpc: file too small"));
        }
        // The footer is the last 512 bytes; dynamic images also have a copy at 0.
        let footer = read_vec(&*dev, len - 512, 512)?;
        if &footer[0..8] != COOKIE_FOOTER {
            return Err(Error::new("vpc: bad footer cookie"));
        }
        let mut disk_type = rd_be32(&footer, 60);
        let mut current_size = rd_be64(&footer, 48);
        let orig_size = rd_be64(&footer, 40);
        let creator = String::from_utf8_lossy(&footer[0..8]).trim().to_string();
        let creator_app = String::from_utf8_lossy(&footer[28..32]).trim().to_string();
        let creator_os = String::from_utf8_lossy(&footer[36..40]).trim().to_string();
        let version = rd_be32(&footer, 12);
        let uuid = parse_uuid(&footer[68..84]);

        // dynamic header sits at data_offset (usually 512)
        let mut block_size = 0u32;
        let mut max_table_entries = 0u32;
        let mut bat = Vec::new();
        let mut bitmap_size = 0u64;

        if disk_type == VHD_TYPE_DYNAMIC || disk_type == VHD_TYPE_DIFF {
            let data_offset = rd_be64(&footer, 16);
            let dynhdr = read_vec(&*dev, data_offset, 1024)?;
            if &dynhdr[0..8] != COOKIE_DYNAMIC {
                return Err(Error::new("vpc: bad dynamic header cookie"));
            }
            let table_offset = rd_be64(&dynhdr, 16);
            max_table_entries = rd_be32(&dynhdr, 28);
            block_size = rd_be32(&dynhdr, 32);
            if block_size == 0 || block_size % 512 != 0 {
                return Err(Error::new("vpc: bad block size"));
            }
            if max_table_entries as u64 > 1 << 24 {
                return Err(Error::new("vpc: BAT too large"));
            }
            let raw = read_vec(&*dev, table_offset, max_table_entries as usize * 4)?;
            bat.reserve(max_table_entries as usize);
            for i in 0..max_table_entries as usize {
                bat.push(rd_be32(&raw, i * 4));
            }
            let sectors_per_block = block_size as u64 / 512;
            bitmap_size = ((sectors_per_block + 7) / 8 + 511) / 512 * 512;
            // Some fixed images report type 2 but have a cxsparse header; keep type 3.
            disk_type = if disk_type == VHD_TYPE_DIFF { VHD_TYPE_DIFF } else { VHD_TYPE_DYNAMIC };
        } else if disk_type == VHD_TYPE_DIFF {
            return Err(Error::new(
                "vpc: differencing (child) VHD needs its parent, which is not supported",
            ));
        } else if disk_type != VHD_TYPE_FIXED {
            return Err(Error::new(format!("vpc: unsupported disk type {disk_type}")));
        }

        if current_size == 0 {
            current_size = len;
        }

        Ok(Vpc {
            dev,
            size: current_size,
            disk_type,
            version,
            block_size,
            max_table_entries,
            creator,
            creator_app,
            creator_os,
            uuid,
            current_size,
            orig_size,
            bat,
            bitmap_size,
        })
    }
}

impl BlockDevice for Vpc {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        if offset >= self.size {
            buf.fill(0);
            return Ok(());
        }
        let avail = (self.size - offset).min(buf.len() as u64) as usize;
        if self.disk_type == VHD_TYPE_FIXED {
            self.dev.read_at(&mut buf[..avail], offset)?;
            if avail < buf.len() {
                buf[avail..].fill(0);
            }
            return Ok(());
        }
        let bs = self.block_size as u64;
        let spb = bs / 512;
        let mut done = 0usize;
        while done < avail {
            let pos = offset + done as u64;
            let bi = (pos / bs) as usize;
            let ib = (pos % bs) as u64;
            let n = ((bs - ib).min((avail - done) as u64)) as usize;
            let entry = self.bat.get(bi).copied().unwrap_or(0xffff_ffff);
            if entry == 0xffff_ffff {
                buf[done..done + n].fill(0);
            } else {
                let host = entry as u64 * 512 + self.bitmap_size + ib;
                self.dev.read_at(&mut buf[done..done + n], host)?;
            }
            done += n;
        }
        if avail < buf.len() {
            buf[avail..].fill(0);
        }
        let _ = spb;
        Ok(())
    }

    fn format_name(&self) -> &'static str {
        "vpc"
    }

    fn describe(&self) -> Vec<(String, String)> {
        vec![
            ("version".into(), format!("{:#x}", self.version)),
            (
                "disk_type".into(),
                match self.disk_type {
                    VHD_TYPE_FIXED => "fixed".into(),
                    VHD_TYPE_DYNAMIC => "dynamic".into(),
                    VHD_TYPE_DIFF => "differencing".into(),
                    x => format!("{x}"),
                },
            ),
            ("block_size".into(), self.block_size.to_string()),
            ("max_table_entries".into(), self.max_table_entries.to_string()),
            ("virtual_size".into(), self.size.to_string()),
            ("current_size".into(), self.current_size.to_string()),
            ("original_size".into(), self.orig_size.to_string()),
            ("uuid".into(), self.uuid.clone()),
            ("creator".into(), self.creator.clone()),
            (
                "creator_app_os".into(),
                format!("{}/{}", self.creator_app, self.creator_os),
            ),
        ]
    }
}
