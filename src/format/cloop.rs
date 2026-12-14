// SPDX-License-Identifier: MIT
// Ported from QEMU (see NOTICE); Copyright (c) 2003-2008 Fabrice Bellard and QEMU contributors.
//! CLOOP (compressed loopback) reader — ported from QEMU `block/cloop.c`.

use crate::io::*;
use std::sync::Arc;

const MAX_BLOCK_SIZE: u32 = 16 * 1024 * 1024;

pub struct Cloop {
    dev: Arc<dyn BlockDevice>,
    pub block_size: u32,
    pub n_blocks: u32,
    pub size: u64,
    offsets: Vec<u64>,
}

impl Cloop {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Cloop> {
        let hdr = read_vec(&*dev, 0, 128)?;
        let text = String::from_utf8_lossy(&hdr).to_string();
        if !text.starts_with("#!") || !text.contains("cloop") {
            return Err(Error::new("cloop: bad header"));
        }
        let bs = read_vec(&*dev, 128, 8)?;
        let block_size = rd_be32(&bs, 0);
        let n_blocks = rd_be32(&bs, 4);
        if block_size == 0 || block_size % 512 != 0 || block_size > MAX_BLOCK_SIZE {
            return Err(Error::new("cloop: bad block size"));
        }
        if n_blocks as u64 > (u32::MAX as u64 - 1) / 8 {
            return Err(Error::new("cloop: too many blocks"));
        }
        let n = n_blocks as usize + 1;
        if n * 8 > 512 * 1024 * 1024 {
            return Err(Error::new("cloop: offset table too large"));
        }
        let raw = read_vec(&*dev, 136, n * 8)?;
        let mut offsets = Vec::with_capacity(n);
        for i in 0..n {
            offsets.push(rd_be64(&raw, i * 8));
        }
        // Corrupted offsets can point anywhere; a non-monotonic or
        // out-of-range table turns read_at into a terabyte allocation.
        let mut prev = 0u64;
        for &o in &offsets {
            if o < prev || o > dev.size() {
                return Err(Error::new("cloop: bad offset table"));
            }
            prev = o;
        }
        let size = n_blocks as u64 * block_size as u64;
        Ok(Cloop {
            dev,
            block_size,
            n_blocks,
            size,
            offsets,
        })
    }
}

impl BlockDevice for Cloop {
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
            if bi >= self.n_blocks as usize {
                buf[done..done + n].fill(0);
                done += n;
                continue;
            }
            let (start, end) = (self.offsets[bi], self.offsets[bi + 1]);
            if end <= start {
                buf[done..done + n].fill(0);
            } else {
                let comp = read_vec(&*self.dev, start, (end - start) as usize)?;
                let data = zlib_decompress(&comp, self.block_size as usize)?;
                let take = n.min(data.len().saturating_sub(ib));
                buf[done..done + take].copy_from_slice(&data[ib..ib + take]);
                if take < n {
                    buf[done + take..done + n].fill(0);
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
        "cloop"
    }

    fn describe(&self) -> Vec<(String, String)> {
        vec![
            ("block_size".into(), self.block_size.to_string()),
            ("n_blocks".into(), self.n_blocks.to_string()),
            ("virtual_size".into(), self.size.to_string()),
        ]
    }
}
