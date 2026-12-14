// SPDX-License-Identifier: LGPL-2.0-or-later
// Ported from QEMU; see NOTICE for the exact source files and copyright holders.
//! QED (QEMU Enhanced Disk) reader — ported from QEMU `block/qed.c`,
//! `block/qed-cluster.c`, `block/qed-table.c`.

use crate::io::*;
use std::sync::Arc;

const QED_MAGIC: u32 = 0x0044_4551; // 'Q' 'E' 'D' '\0' little endian
const QED_F_BACKING_FILE: u64 = 0x01;
const QED_F_NEED_CHECK: u64 = 0x02;
const QED_F_BACKING_FORMAT_NO_PROBE: u64 = 0x04;

pub struct Qed {
    dev: Arc<dyn BlockDevice>,
    pub cluster_size: u32,
    pub table_size: u32,
    pub header_size: u32,
    pub features: u64,
    pub compat_features: u64,
    pub autoclear_features: u64,
    pub size: u64,
    pub backing_file: Option<String>,
    pub l2_nelems: usize,
    pub l1_nelems: usize,
    l1: Vec<u64>,
    l1_shift: u32,
    l2_shift: u32,
    l2_mask: u64,
}

impl Qed {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Qed> {
        let h = read_vec(&*dev, 0, 84)?;
        if rd_le32(&h, 0) != QED_MAGIC {
            return Err(Error::new("qed: bad magic"));
        }
        let cluster_size = rd_le32(&h, 4);
        let table_size = rd_le32(&h, 8);
        let header_size = rd_le32(&h, 12);
        let features = rd_le64(&h, 16);
        let compat_features = rd_le64(&h, 24);
        let autoclear_features = rd_le64(&h, 32);
        let l1_table_offset = rd_le64(&h, 40);
        let size = rd_le64(&h, 48);
        if features & QED_F_BACKING_FILE != 0 {
            return Err(Error::new(
                "qed: image has a backing file, which is not supported",
            ));
        }
        if !cluster_size.is_power_of_two() || !(4096..=64 * 1024 * 1024).contains(&cluster_size) {
            return Err(Error::new("qed: bad cluster size"));
        }
        if !(1..=16).contains(&table_size) {
            return Err(Error::new("qed: bad table size"));
        }
        let l2_nelems = (table_size as u64 * cluster_size as u64 / 8) as usize;
        let l2_bits = (l2_nelems as u64).trailing_zeros();
        let cluster_bits = (cluster_size as u64).trailing_zeros();
        let l1_shift = cluster_bits + l2_bits;
        let l1_nelems = ((size >> l1_shift) + 1) as usize;
        // A crafted virtual size can ask for a terabyte-sized L1 table. The
        // table is stored in the image, so it cannot be larger than the file.
        let l1_bytes = l1_nelems
            .checked_mul(8)
            .filter(|b| *b as u64 <= dev.size() && *b as u64 <= 1 << 30)
            .ok_or_else(|| Error::new("qed: L1 table does not fit in the image"))?;
        let raw = read_vec(&*dev, l1_table_offset, l1_bytes)?;
        let mut l1 = Vec::with_capacity(l1_nelems);
        for i in 0..l1_nelems {
            l1.push(rd_le64(&raw, i * 8));
        }
        let backing_file = if features & QED_F_BACKING_FILE != 0 {
            let bf_off = rd_le32(&h, 56) as u64;
            let bf_size = rd_le32(&h, 60) as usize;
            let b = read_vec(&*dev, bf_off, bf_size.min(1024))?;
            let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            Some(String::from_utf8_lossy(&b[..end]).to_string())
        } else {
            None
        };
        Ok(Qed {
            dev,
            cluster_size,
            table_size,
            header_size,
            features,
            compat_features,
            autoclear_features,
            size,
            backing_file,
            l2_nelems,
            l1_nelems,
            l1,
            l1_shift,
            l2_shift: cluster_bits,
            l2_mask: (l2_nelems as u64) - 1,
        })
    }

    fn read_cluster(&self, pos: u64, out: &mut [u8]) -> Result<()> {
        let l1_index = (pos >> self.l1_shift) as usize;
        let l2_index = ((pos >> self.l2_shift) & self.l2_mask) as usize;
        let l2_off = self.l1.get(l1_index).copied().unwrap_or(0);
        if l2_off == 0 {
            out.fill(0);
            return Ok(());
        }
        let l2 = read_vec(&*self.dev, l2_off, self.l2_nelems * 8)?;
        let entry = rd_le64(&l2, l2_index * 8);
        if entry == 0 {
            out.fill(0);
        } else if entry == 1 {
            // zero cluster
            out.fill(0);
        } else {
            self.dev.read_at(out, entry)?;
        }
        Ok(())
    }
}

impl BlockDevice for Qed {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        if offset >= self.size {
            buf.fill(0);
            return Ok(());
        }
        let avail = (self.size - offset).min(buf.len() as u64) as usize;
        let cs = self.cluster_size as u64;
        let mut done = 0usize;
        while done < avail {
            let pos = offset + done as u64;
            let start = pos / cs * cs;
            let ic = (pos - start) as usize;
            let n = ((cs as usize) - ic).min(avail - done);
            let mut whole = vec![0u8; cs as usize];
            self.read_cluster(start, &mut whole)?;
            buf[done..done + n].copy_from_slice(&whole[ic..ic + n]);
            done += n;
        }
        if avail < buf.len() {
            buf[avail..].fill(0);
        }
        Ok(())
    }

    fn format_name(&self) -> &'static str {
        "qed"
    }

    fn describe(&self) -> Vec<(String, String)> {
        let mut v = vec![
            ("cluster_size".into(), self.cluster_size.to_string()),
            ("table_size".into(), format!("{} clusters", self.table_size)),
            ("header_size".into(), self.header_size.to_string()),
            ("virtual_size".into(), self.size.to_string()),
            ("l1_entries".into(), self.l1_nelems.to_string()),
            ("l2_entries".into(), self.l2_nelems.to_string()),
            ("features".into(), format!("{:#x}", self.features)),
            ("compat_features".into(), format!("{:#x}", self.compat_features)),
            ("autoclear_features".into(), format!("{:#x}", self.autoclear_features)),
            (
                "need_check".into(),
                (self.features & QED_F_NEED_CHECK != 0).to_string(),
            ),
            (
                "backing_format_no_probe".into(),
                (self.features & QED_F_BACKING_FORMAT_NO_PROBE != 0).to_string(),
            ),
        ];
        if let Some(b) = &self.backing_file {
            v.push(("backing_file".into(), b.clone()));
        }
        v
    }
}
