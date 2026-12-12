// SPDX-License-Identifier: MIT
// Ported from QEMU (see NOTICE); Copyright (c) 2003-2008 Fabrice Bellard and QEMU contributors.
//! Parallels (Virtuozzo) image reader — ported from QEMU `block/parallels.c`.

use crate::io::*;
use std::sync::Arc;

const HEADER_MAGIC: &[u8; 16] = b"WithoutFreeSpace";
const HEADER_MAGIC2: &[u8; 16] = b"WithouFreSpacExt";
const HEADER_VERSION: u32 = 2;

pub struct Parallels {
    dev: Arc<dyn BlockDevice>,
    pub version: u32,
    pub tracks: u32,
    pub bat_entries: u32,
    pub size: u64,
    pub data_start: u64,
    pub inuse: u32,
    pub heads: u32,
    pub cylinders: u32,
    pub ext_off: u64,
    bat: Vec<u32>,
}

impl Parallels {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Parallels> {
        let h = read_vec(&*dev, 0, 64)?;
        let magic = &h[0..16];
        if magic != HEADER_MAGIC && magic != HEADER_MAGIC2 {
            return Err(Error::new("parallels: bad magic"));
        }
        let version = rd_le32(&h, 16);
        let heads = rd_le32(&h, 20);
        let cylinders = rd_le32(&h, 24);
        let tracks = rd_le32(&h, 28);
        let bat_entries = rd_le32(&h, 32);
        let nb_sectors = rd_le64(&h, 36);
        let inuse = rd_le32(&h, 44);
        let data_off = rd_le32(&h, 48);
        let ext_off = rd_le64(&h, 56);
        if tracks == 0 || tracks > 1 << 20 {
            return Err(Error::new("parallels: bad tracks (cluster sectors)"));
        }
        if nb_sectors == 0 {
            return Err(Error::new("parallels: zero size image"));
        }
        if bat_entries as u64 > 1 << 28 {
            return Err(Error::new("parallels: BAT too large"));
        }
        let raw = read_vec(&*dev, 64, bat_entries as usize * 4)?;
        let mut bat = Vec::with_capacity(bat_entries as usize);
        for i in 0..bat_entries as usize {
            bat.push(rd_le32(&raw, i * 4));
        }
        let data_start = if data_off == 0 {
            64 + bat_entries as u64 * 4
        } else {
            data_off as u64 * 512
        };
        let _ = version;
        let _ = HEADER_VERSION;
        Ok(Parallels {
            dev,
            version,
            tracks,
            bat_entries,
            size: nb_sectors * 512,
            data_start,
            inuse,
            heads,
            cylinders,
            ext_off,
            bat,
        })
    }
}

impl BlockDevice for Parallels {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        if offset >= self.size {
            buf.fill(0);
            return Ok(());
        }
        let avail = (self.size - offset).min(buf.len() as u64) as usize;
        let tracks = self.tracks as u64;
        let cluster_bytes = tracks * 512;
        let mut done = 0usize;
        while done < avail {
            let pos = offset + done as u64;
            let idx = (pos / cluster_bytes) as usize;
            let ic = (pos % cluster_bytes) as usize;
            let n = ((cluster_bytes as usize) - ic).min(avail - done);
            let entry = self.bat.get(idx).copied().unwrap_or(0);
            if entry == 0 {
                buf[done..done + n].fill(0);
            } else {
                let host = entry as u64 * 512 + ic as u64;
                if host < self.data_start {
                    buf[done..done + n].fill(0);
                } else {
                    self.dev.read_at(&mut buf[done..done + n], host)?;
                }
            }
            done += n;
        }
        if avail < buf.len() {
            buf[avail..].fill(0);
        }
        Ok(())
    }

    fn format_name(&self) -> &'static str {
        "parallels"
    }

    fn describe(&self) -> Vec<(String, String)> {
        vec![
            ("version".into(), self.version.to_string()),
            ("cluster_sectors".into(), self.tracks.to_string()),
            ("bat_entries".into(), self.bat_entries.to_string()),
            ("virtual_size".into(), self.size.to_string()),
            ("inuse".into(), format!("{:#x}", self.inuse)),
            ("geometry".into(), format!("{} cyl / {} heads / {} spt", self.cylinders, self.heads, self.tracks)),
            ("ext_off".into(), self.ext_off.to_string()),
        ]
    }
}
