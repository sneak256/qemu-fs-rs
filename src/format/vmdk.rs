// SPDX-License-Identifier: MIT
// Ported from QEMU (see NOTICE); Copyright (c) 2003-2008 Fabrice Bellard and QEMU contributors.
//! VMware VMDK reader (monolithicSparse / streamOptimized / flat) — ported
//! from QEMU `block/vmdk.c`.

use crate::io::*;
use std::sync::Arc;

const VMDK4_MAGIC: u32 = 0x564d_444b; // 'K' 'D' 'M' 'V'
const VMDK4_FLAG_RGD: u32 = 1 << 1;
const VMDK4_FLAG_ZERO_GRAIN: u32 = 1 << 2;
const VMDK4_FLAG_COMPRESS: u32 = 1 << 16;
const GD_AT_END: u64 = 0xffff_ffff_ffff_ffff;

pub struct Vmdk {
    dev: Arc<dyn BlockDevice>,
    pub version: u32,
    pub flags: u32,
    pub capacity_sectors: u64,
    pub granularity: u64,
    pub num_gtes_per_gt: u32,
    pub descriptor: String,
    pub compress: bool,
    pub zero_grain: bool,
    pub flat: bool,
    pub size: u64,
    gd_offset: u64,
    l1_size: u64,
    l2_cache: std::sync::Mutex<std::collections::HashMap<u64, Arc<Vec<u8>>>>,
}

fn is_sparse(buf: &[u8]) -> bool {
    buf.len() >= 4 && rd_le32(buf, 0) == VMDK4_MAGIC
}

impl Vmdk {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Vmdk> {
        let h = read_vec(&*dev, 0, 512)?;
        if !is_sparse(&h) {
            // Descriptor-only or flat file: a raw extent whose size is the
            // file size. QEMU only accepts these as part of a descriptor set.
            let text = String::from_utf8_lossy(&h[..h.len().min(512)]).to_string();
            if text.starts_with("# Disk DescriptorFile") || text.contains("createType=") {
                return Self::open_descriptor_only(dev, text);
            }
            // Flat extent referenced by a descriptor
            let size = dev.size();
            return Ok(Vmdk {
                dev,
                version: 0,
                flags: 0,
                capacity_sectors: size / 512,
                granularity: 0,
                num_gtes_per_gt: 0,
                descriptor: String::new(),
                compress: false,
                zero_grain: false,
                flat: true,
                size,
                gd_offset: 0,
                l1_size: 0,
                l2_cache: Default::default(),
            });
        }
        let version = rd_le32(&h, 4);
        let flags = rd_le32(&h, 8);
        let capacity = rd_le64(&h, 12);
        let granularity = rd_le64(&h, 20);
        let desc_offset = rd_le64(&h, 28);
        let desc_size = rd_le64(&h, 36);
        let num_gtes = rd_le32(&h, 44);
        let rgd_offset = rd_le64(&h, 48);
        let mut gd_offset = rd_le64(&h, 56);
        let compress = rd_le16(&h, 77) == 1 || (flags & VMDK4_FLAG_COMPRESS != 0);
        if granularity == 0 || num_gtes == 0 || num_gtes > 512 {
            return Err(Error::new("vmdk: bad granularity/GTEs"));
        }
        let mut l1_size = (capacity + (num_gtes as u64 * granularity) - 1)
            / (num_gtes as u64 * granularity);
        if gd_offset == GD_AT_END {
            gd_offset = dev.size() - l1_size * 4;
        } else if flags & VMDK4_FLAG_RGD != 0 && rgd_offset != 0 && rgd_offset != GD_AT_END {
            gd_offset = rgd_offset;
        }
        if l1_size == 0 {
            l1_size = 0;
        }
        let descriptor = if desc_offset != 0 && desc_size > 0 && desc_size < 1 << 20 {
            let d = read_vec(&*dev, desc_offset, desc_size as usize)?;
            String::from_utf8_lossy(&d).to_string()
        } else {
            String::new()
        };
        Ok(Vmdk {
            dev,
            version,
            flags,
            capacity_sectors: capacity,
            granularity,
            num_gtes_per_gt: num_gtes,
            descriptor,
            compress,
            zero_grain: flags & VMDK4_FLAG_ZERO_GRAIN != 0,
            flat: false,
            size: capacity * 512,
            gd_offset,
            l1_size,
            l2_cache: Default::default(),
        })
    }

    fn open_descriptor_only(dev: Arc<dyn BlockDevice>, text: String) -> Result<Vmdk> {
        // We can only honour extents that live inside this same file.
        let mut capacity = 0u64;
        let mut flat = true;
        for line in text.lines() {
            let l = line.trim();
            if l.starts_with('#') || l.is_empty() {
                continue;
            }
            let parts: Vec<&str> = l.split_whitespace().collect();
            if parts.len() >= 3 && (parts[0] == "RW" || parts[0] == "RDONLY") {
                if let Ok(n) = parts[1].parse::<u64>() {
                    capacity += n;
                }
                let t = parts[2].to_uppercase();
                if t == "SPARSE" || t == "VMFSSPARSE" {
                    flat = false;
                }
            }
        }
        let size = capacity * 512;
        Ok(Vmdk {
            dev,
            version: 0,
            flags: 0,
            capacity_sectors: capacity,
            granularity: 0,
            num_gtes_per_gt: 0,
            descriptor: text,
            compress: false,
            zero_grain: false,
            flat,
            size,
            gd_offset: 0,
            l1_size: 0,
            l2_cache: Default::default(),
        })
    }

    fn grain_table(&self, gd_index: u64) -> Result<Option<Arc<Vec<u8>>>> {
        let e = read_vec(&*self.dev, self.gd_offset + gd_index * 4, 4)?;
        let gt_sector = rd_le32(&e, 0) as u64;
        if gt_sector == 0 {
            return Ok(None);
        }
        let off = gt_sector * 512;
        if let Some(t) = self.l2_cache.lock().unwrap().get(&off) {
            return Ok(Some(t.clone()));
        }
        let t = Arc::new(read_vec(
            &*self.dev,
            off,
            self.num_gtes_per_gt as usize * 4,
        )?);
        let mut c = self.l2_cache.lock().unwrap();
        if c.len() > 64 {
            c.clear();
        }
        c.insert(off, t.clone());
        Ok(Some(t))
    }

    fn read_grain(&self, grain_index: u64, in_grain: usize, out: &mut [u8]) -> Result<()> {
        let gd_index = grain_index / self.num_gtes_per_gt as u64;
        let gte_index = (grain_index % self.num_gtes_per_gt as u64) as usize;
        if self.gd_offset == 0 {
            out.fill(0);
            return Ok(());
        }
        let table = match self.grain_table(gd_index) {
            Ok(Some(t)) => t,
            Ok(None) | Err(_) => {
                out.fill(0);
                return Ok(());
            }
        };
        let gte = rd_le32(&table, gte_index * 4) as u64;
        if gte == 0 || (gte == 1 && self.zero_grain) {
            out.fill(0);
            return Ok(());
        }
        let grain_bytes = self.granularity * 512;
        if self.compress {
            let hdr = read_vec(&*self.dev, gte * 512, 12)?;
            let csize = rd_le32(&hdr, 8) as usize;
            if csize == 0 || csize > 64 * 1024 * 1024 {
                return Err(Error::new("vmdk: bad compressed grain"));
            }
            let src = read_vec(&*self.dev, gte * 512 + 12, csize)?;
            let data = zlib_decompress(&src, grain_bytes as usize)?;
            let avail = data.len().saturating_sub(in_grain).min(out.len());
            out[..avail].copy_from_slice(&data[in_grain..in_grain + avail]);
            if avail < out.len() {
                out[avail..].fill(0);
            }
        } else {
            self.dev.read_at(out, gte * 512 + in_grain as u64)?;
        }
        Ok(())
    }
}

impl BlockDevice for Vmdk {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        if offset >= self.size {
            buf.fill(0);
            return Ok(());
        }
        let avail = (self.size - offset).min(buf.len() as u64) as usize;
        if self.flat {
            self.dev.read_at(&mut buf[..avail], offset)?;
            if avail < buf.len() {
                buf[avail..].fill(0);
            }
            return Ok(());
        }
        let grain_bytes = self.granularity * 512;
        let mut done = 0usize;
        while done < avail {
            let pos = offset + done as u64;
            let gi = pos / grain_bytes;
            let ic = (pos % grain_bytes) as usize;
            let n = ((grain_bytes as usize) - ic).min(avail - done);
            self.read_grain(gi, ic, &mut buf[done..done + n])?;
            done += n;
        }
        if avail < buf.len() {
            buf[avail..].fill(0);
        }
        Ok(())
    }

    fn format_name(&self) -> &'static str {
        "vmdk"
    }

    fn describe(&self) -> Vec<(String, String)> {
        vec![
            ("version".into(), self.version.to_string()),
            ("virtual_size".into(), self.size.to_string()),
            ("capacity_sectors".into(), self.capacity_sectors.to_string()),
            ("grain_size_sectors".into(), self.granularity.to_string()),
            ("gtes_per_gt".into(), self.num_gtes_per_gt.to_string()),
            ("compressed".into(), self.compress.to_string()),
            ("zero_grain".into(), self.zero_grain.to_string()),
            ("flat".into(), self.flat.to_string()),
            ("flags".into(), format!("{:#x}", self.flags)),
            ("l1_size".into(), self.l1_size.to_string()),
            ("descriptor".into(), self.descriptor.lines().next().unwrap_or("").into()),
        ]
    }
}
