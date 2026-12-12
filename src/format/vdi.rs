// SPDX-License-Identifier: GPL-2.0-or-later
// Ported from QEMU block/vdi.c, Copyright (c) 2007 Alexander Graf (GPL-2.0-or-later).
//! VDI (VirtualBox) reader — ported from QEMU `block/vdi.c`.

use crate::io::*;
use std::sync::Arc;

const VDI_SIGNATURE: u32 = 0xbeda_107f;
const VDI_VERSION_1_1: u32 = 0x0001_0001;
const VDI_UNALLOCATED: u32 = 0xffff_ffff;
const VDI_TYPE_DYNAMIC: u32 = 1;
const VDI_TYPE_STATIC: u32 = 2;

pub struct Vdi {
    dev: Arc<dyn BlockDevice>,
    pub version: u32,
    pub image_type: u32,
    pub image_flags: u32,
    pub description: String,
    pub block_size: u32,
    pub blocks_in_image: u32,
    pub blocks_allocated: u32,
    pub size: u64,
    pub uuid_image: String,
    offset_data: u64,
    bmap: Vec<u32>,
}

fn uuid_str(b: &[u8]) -> String {
    if b.len() < 16 || b.iter().all(|&x| x == 0) {
        return String::new();
    }
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

impl Vdi {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Vdi> {
        let h = read_vec(&*dev, 0, 512)?;
        if rd_le32(&h, 64) != VDI_SIGNATURE {
            return Err(Error::new("vdi: bad signature"));
        }
        let version = rd_le32(&h, 68);
        let image_type = rd_le32(&h, 76);
        let image_flags = rd_le32(&h, 80);
        let desc_end = h[84..340].iter().position(|&c| c == 0).unwrap_or(256);
        let description = String::from_utf8_lossy(&h[84..84 + desc_end]).to_string();
        let offset_bmap = rd_le32(&h, 340) as u64;
        let offset_data = rd_le32(&h, 344) as u64;
        let sector_size = rd_le32(&h, 360);
        let disk_size = rd_le64(&h, 368);
        let block_size = rd_le32(&h, 376);
        let blocks_in_image = rd_le32(&h, 384);
        let blocks_allocated = rd_le32(&h, 388);
        let uuid_image = uuid_str(&h[392..408]);
        let uuid_link = uuid_str(&h[424..440]);
        let uuid_parent = uuid_str(&h[440..456]);

        if version != VDI_VERSION_1_1 {
            return Err(Error::new(format!("vdi: unsupported version {version:#x}")));
        }
        if block_size == 0 {
            return Err(Error::new("vdi: zero block size"));
        }
        if !uuid_link.is_empty() || !uuid_parent.is_empty() {
            return Err(Error::new(
                "vdi: differencing image (link/parent UUID) is not supported",
            ));
        }
        let _ = sector_size;
        let bmap_len = blocks_in_image as usize * 4;
        let bmap_raw = read_vec(&*dev, offset_bmap, bmap_len)?;
        let mut bmap = Vec::with_capacity(blocks_in_image as usize);
        for i in 0..blocks_in_image as usize {
            bmap.push(rd_le32(&bmap_raw, i * 4));
        }
        Ok(Vdi {
            dev,
            version,
            image_type,
            image_flags,
            description,
            block_size,
            blocks_in_image,
            blocks_allocated,
            size: disk_size,
            uuid_image,
            offset_data,
            bmap,
        })
    }
}

impl BlockDevice for Vdi {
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
            let entry = self.bmap.get(bi).copied().unwrap_or(VDI_UNALLOCATED);
            if entry == VDI_UNALLOCATED || entry >= self.blocks_in_image {
                buf[done..done + n].fill(0);
            } else {
                let host = self.offset_data + entry as u64 * bs + ib as u64;
                self.dev.read_at(&mut buf[done..done + n], host)?;
            }
            done += n;
        }
        if avail < buf.len() {
            buf[avail..].fill(0);
        }
        Ok(())
    }

    fn format_name(&self) -> &'static str {
        "vdi"
    }

    fn describe(&self) -> Vec<(String, String)> {
        vec![
            ("version".into(), format!("{}.{}", self.version >> 16, self.version & 0xffff)),
            (
                "image_type".into(),
                match self.image_type {
                    VDI_TYPE_DYNAMIC => "dynamic".into(),
                    VDI_TYPE_STATIC => "static".into(),
                    x => format!("{x}"),
                },
            ),
            ("image_flags".into(), format!("{:#x}", self.image_flags)),
            ("description".into(), self.description.clone()),
            ("block_size".into(), self.block_size.to_string()),
            ("blocks_in_image".into(), self.blocks_in_image.to_string()),
            ("blocks_allocated".into(), self.blocks_allocated.to_string()),
            ("virtual_size".into(), self.size.to_string()),
            ("uuid".into(), self.uuid_image.clone()),
        ]
    }
}
