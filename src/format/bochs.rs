// SPDX-License-Identifier: MIT
// Ported from QEMU (see NOTICE); Copyright (c) 2003-2008 Fabrice Bellard and QEMU contributors.
//! Bochs "growing" redolog reader — ported from QEMU `block/bochs.c`.

use crate::io::*;
use std::sync::Arc;

const HEADER_MAGIC: &str = "Bochs Virtual HD Image";
const REDOLOG_TYPE: &str = "Redolog";
const GROWING_TYPE: &str = "Growing";
const HEADER_V1: u32 = 0x0001_0000;
const HEADER_VERSION: u32 = 0x0002_0000;

pub struct Bochs {
    dev: Arc<dyn BlockDevice>,
    pub catalog_size: u32,
    pub extent_size: u32,
    pub size: u64,
    pub version: u32,
    catalog: Vec<u32>,
    data_offset: u64,
    extent_blocks: u64,
    bitmap_blocks: u64,
}

fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).to_string()
}

impl Bochs {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Bochs> {
        let h = read_vec(&*dev, 0, 512)?;
        if cstr(&h[0..32]) != HEADER_MAGIC
            || cstr(&h[32..48]) != REDOLOG_TYPE
            || cstr(&h[48..64]) != GROWING_TYPE
        {
            return Err(Error::new("bochs: bad header"));
        }
        let version = rd_le32(&h, 64);
        if version != HEADER_VERSION && version != HEADER_V1 {
            return Err(Error::new(format!("bochs: unsupported version {version:#x}")));
        }
        let header = rd_le32(&h, 68);
        let catalog_size = rd_le32(&h, 72);
        let extent_size = rd_le32(&h, 80);
        let disk = if version == HEADER_V1 {
            rd_le64(&h, 84)
        } else {
            rd_le64(&h, 88)
        };
        if catalog_size > 0x10_0000 {
            return Err(Error::new("bochs: catalog too large"));
        }
        if extent_size == 0 || extent_size % 512 != 0 {
            return Err(Error::new("bochs: bad extent size"));
        }
        let cat_raw = read_vec(&*dev, header as u64, catalog_size as usize * 4)?;
        let mut catalog = Vec::with_capacity(catalog_size as usize);
        for i in 0..catalog_size as usize {
            catalog.push(rd_le32(&cat_raw, i * 4));
        }
        let extent_blocks = extent_size as u64 / 512;
        let bitmap_blocks = ((extent_blocks + 7) / 8 + 511) / 512;
        Ok(Bochs {
            dev,
            catalog_size,
            extent_size,
            size: disk,
            version,
            catalog,
            data_offset: header as u64 + catalog_size as u64 * 4,
            extent_blocks,
            bitmap_blocks,
        })
    }

    fn seek(&self, sector: u64) -> Result<Option<u64>> {
        let offset = sector * 512;
        let extent_index = (offset / self.extent_size as u64) as usize;
        let extent_offset = ((offset % self.extent_size as u64) / 512) as u64;
        let ce = self.catalog.get(extent_index).copied().unwrap_or(0xffff_ffff);
        if ce == 0xffff_ffff {
            return Ok(None);
        }
        let bitmap_offset = self.data_offset
            + 512 * ce as u64 * (self.extent_blocks + self.bitmap_blocks);
        let mut bit = [0u8; 1];
        self.dev
            .read_at(&mut bit, bitmap_offset + extent_offset / 8)?;
        if bit[0] & (1 << (extent_offset % 8)) == 0 {
            return Ok(None);
        }
        Ok(Some(
            bitmap_offset + self.bitmap_blocks * 512 + extent_offset * 512,
        ))
    }
}

impl BlockDevice for Bochs {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        if offset >= self.size {
            buf.fill(0);
            return Ok(());
        }
        let avail = (self.size - offset).min(buf.len() as u64) as usize;
        let mut done = 0usize;
        while done < avail {
            let pos = offset + done as u64;
            let sec = pos / 512;
            let ic = (pos % 512) as usize;
            let n = (512 - ic).min(avail - done);
            match self.seek(sec)? {
                Some(host) => self.dev.read_at(&mut buf[done..done + n], host + ic as u64)?,
                None => buf[done..done + n].fill(0),
            }
            done += n;
        }
        if avail < buf.len() {
            buf[avail..].fill(0);
        }
        Ok(())
    }

    fn format_name(&self) -> &'static str {
        "bochs"
    }

    fn describe(&self) -> Vec<(String, String)> {
        vec![
            ("version".into(), format!("{:#x}", self.version)),
            ("catalog_entries".into(), self.catalog_size.to_string()),
            ("extent_size".into(), self.extent_size.to_string()),
            ("virtual_size".into(), self.size.to_string()),
        ]
    }
}
