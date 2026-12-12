// SPDX-License-Identifier: MIT
// Ported from QEMU (see NOTICE); Copyright (c) 2003-2008 Fabrice Bellard and QEMU contributors.
//! QCOW (version 1) reader — ported from QEMU `block/qcow.c`.

use crate::io::*;
use std::sync::Arc;

const QCOW_MAGIC: u32 = 0x5146_49fb;
const OFLAG_COPIED: u64 = 1 << 63;
const OFLAG_COMPRESSED: u64 = 1 << 62;

pub struct Qcow1 {
    dev: Arc<dyn BlockDevice>,
    pub version: u32,
    pub cluster_bits: u32,
    pub cluster_size: u64,
    pub l2_bits: u32,
    pub size: u64,
    pub backing_file: Option<String>,
    pub crypt_method: u32,
    l1: Vec<u64>,
    cluster_offset_mask: u64,
}

impl Qcow1 {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Qcow1> {
        let h = read_vec(&*dev, 0, 48)?;
        if rd_be32(&h, 0) != QCOW_MAGIC {
            return Err(Error::new("qcow: bad magic"));
        }
        let version = rd_be32(&h, 4);
        if version != 1 {
            return Err(Error::new(format!("qcow: unsupported version {version}")));
        }
        let backing_file_offset = rd_be64(&h, 8);
        let backing_file_size = rd_be32(&h, 16);
        let size = rd_be64(&h, 24);
        let cluster_bits = h[32] as u32;
        let l2_bits = h[33] as u32;
        let crypt_method = rd_be32(&h, 36);
        let l1_table_offset = rd_be64(&h, 40);
        if cluster_bits < 9 || cluster_bits > 21 || l2_bits < 1 || l2_bits > 20 {
            return Err(Error::new("qcow: bad cluster/l2 bits"));
        }
        let cluster_size = 1u64 << cluster_bits;
        let l2_size = 1u64 << l2_bits;
        let shift = cluster_bits + l2_bits;
        let l1_size = ((size + (1u64 << shift) - 1) >> shift) as usize;
        if l1_size > 32 * 1024 * 1024 {
            return Err(Error::new("qcow: L1 too large"));
        }
        let raw = read_vec(&*dev, l1_table_offset, l1_size * 8)?;
        let mut l1 = Vec::with_capacity(l1_size);
        for i in 0..l1_size {
            l1.push(rd_be64(&raw, i * 8));
        }
        let backing_file = if backing_file_offset != 0 && backing_file_size > 0 {
            let b = read_vec(&*dev, backing_file_offset, backing_file_size.min(1024) as usize)?;
            let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            Some(String::from_utf8_lossy(&b[..end]).to_string())
        } else {
            None
        };
        let _ = l2_size;
        Ok(Qcow1 {
            dev,
            version,
            cluster_bits,
            cluster_size,
            l2_bits,
            size,
            backing_file,
            crypt_method,
            l1,
            cluster_offset_mask: (1i64 << (63 - cluster_bits)) as u64 - 1,
        })
    }

    fn read_cluster(&self, cluster_index: u64, out: &mut [u8]) -> Result<()> {
        let shift = self.cluster_bits + self.l2_bits;
        let l1_index = (cluster_index >> self.l2_bits) as usize;
        let l2_index = (cluster_index & ((1u64 << self.l2_bits) - 1)) as usize;
        if l1_index >= self.l1.len() {
            out.fill(0);
            return Ok(());
        }
        let l2_off = self.l1[l1_index] & !OFLAG_COPIED;
        if l2_off == 0 {
            out.fill(0);
            return Ok(());
        }
        let l2 = read_vec(&*self.dev, l2_off, (1usize << self.l2_bits) * 8)?;
        let entry = rd_be64(&l2, l2_index * 8);
        if entry == 0 {
            out.fill(0);
            return Ok(());
        }
        let _ = shift;
        if entry & OFLAG_COMPRESSED != 0 {
            let coffset = entry & self.cluster_offset_mask;
            let csize = ((entry >> (63 - self.cluster_bits)) & (self.cluster_size - 1)) as usize;
            if csize == 0 {
                return Err(Error::new("qcow: compressed cluster with zero size"));
            }
            let src = read_vec(&*self.dev, coffset, csize)?;
            let data = zlib_decompress(&src, self.cluster_size as usize)?;
            let n = data.len().min(out.len());
            out[..n].copy_from_slice(&data[..n]);
            if n < out.len() {
                out[n..].fill(0);
            }
            return Ok(());
        }
        let off = (entry & !(OFLAG_COPIED | OFLAG_COMPRESSED)) & self.cluster_offset_mask;
        if off == 0 {
            out.fill(0);
            return Ok(());
        }
        self.dev.read_at(out, off)
    }
}

impl BlockDevice for Qcow1 {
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
            let ci = pos / self.cluster_size;
            let ic = (pos % self.cluster_size) as usize;
            let n = (self.cluster_size as usize - ic).min(avail - done);
            let mut whole = vec![0u8; self.cluster_size as usize];
            self.read_cluster(ci, &mut whole)?;
            buf[done..done + n].copy_from_slice(&whole[ic..ic + n]);
            done += n;
        }
        if avail < buf.len() {
            buf[avail..].fill(0);
        }
        Ok(())
    }

    fn format_name(&self) -> &'static str {
        "qcow"
    }

    fn describe(&self) -> Vec<(String, String)> {
        let mut v = vec![
            ("version".into(), self.version.to_string()),
            ("cluster_bits".into(), self.cluster_bits.to_string()),
            ("cluster_size".into(), self.cluster_size.to_string()),
            ("l2_bits".into(), self.l2_bits.to_string()),
            ("virtual_size".into(), self.size.to_string()),
            ("l1_size".into(), self.l1.len().to_string()),
            (
                "crypt_method".into(),
                match self.crypt_method {
                    0 => "none".into(),
                    1 => "AES-CBC".into(),
                    x => format!("{x}"),
                },
            ),
        ];
        if let Some(b) = &self.backing_file {
            v.push(("backing_file".into(), b.clone()));
        }
        v
    }
}
