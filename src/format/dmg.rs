// SPDX-License-Identifier: MIT
// Ported from QEMU (see NOTICE); Copyright (c) 2003-2008 Fabrice Bellard and QEMU contributors.
//! Apple DMG (UDIF) reader — ported from QEMU `block/dmg.c`.
//!
//! Supports RAW / ZLIB / zero / ignore chunks; the `mish` block tables are
//! extracted from the embedded XML plist (as QEMU does).

use crate::io::*;
use std::sync::Arc;

#[derive(Clone)]
struct Chunk {
    sector: u64,
    count: u64,
    kind: u32,
    comp_offset: u64,
    comp_len: u64,
}

pub struct Dmg {
    dev: Arc<dyn BlockDevice>,
    pub size: u64,
    pub chunks: usize,
    pub data_fork_offset: u64,
    pub xml_offset: u64,
    pub xml_length: u64,
    list: Vec<Chunk>,
    cache: std::sync::Mutex<std::collections::HashMap<u64, Arc<Vec<u8>>>>,
}

fn find_koly(dev: &dyn BlockDevice) -> Result<u64> {
    let size = dev.size();
    let tail = size.min(4096);
    let buf = read_vec(dev, size - tail, tail as usize)?;
    let mut found = None;
    let mut i = 0usize;
    while i + 4 <= buf.len() {
        if &buf[i..i + 4] == b"koly" {
            found = Some(size - tail + i as u64);
        }
        i += 1;
    }
    found.ok_or_else(|| Error::new("dmg: no koly trailer"))
}

fn b64decode(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &c in s {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// Parse one `mish` block (a UDIF blkx entry).
///
/// Layout (all big-endian): 4-byte "mish" magic, version, start sector,
/// sector count, data offset, buffers needed, descriptor count, reserved
/// fields/checksum up to 0xcc, then `desc_count` 40-byte descriptors.
/// Descriptor sectors are relative to the mish start sector.  Chunk kinds:
/// 0x00000000 zero, 0x00000001 raw, 0x00000002 ignored, 0x7ffffffe comment,
/// 0x80000005 zlib, 0xffffffff terminator.
fn parse_mish(data: &[u8], out: &mut Vec<Chunk>) -> Option<u64> {
    if data.len() < 0xcc || &data[0..4] != b"mish" {
        return None;
    }
    let first_sector = be64(&data[8..16]);
    let sector_count = be64(&data[16..24]);
    let data_offset = be64(&data[24..32]);
    let desc_count = be32(&data[36..40]) as usize;
    let mut pos = 0xcc;
    let mut max_sector = first_sector.saturating_add(sector_count);
    for _ in 0..desc_count {
        if pos + 40 > data.len() {
            break;
        }
        let kind = be32(&data[pos..pos + 4]);
        let sector = be64(&data[pos + 8..pos + 16]);
        let count = be64(&data[pos + 16..pos + 24]);
        let comp_off = be64(&data[pos + 24..pos + 32]);
        let comp_len = be64(&data[pos + 32..pos + 40]);
        pos += 40;
        if kind == 0xffff_ffff {
            break;
        }
        if kind == 0x7fff_fffe || count == 0 {
            continue;
        }
        let Some(abs_sector) = first_sector.checked_add(sector) else {
            break;
        };
        let Some(end_sector) = abs_sector.checked_add(count) else {
            break;
        };
        out.push(Chunk {
            sector: abs_sector,
            count,
            kind,
            comp_offset: data_offset.saturating_add(comp_off),
            comp_len,
        });
        max_sector = max_sector.max(end_sector);
    }
    Some(max_sector)
}

impl Dmg {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Dmg> {
        let koly = find_koly(&*dev)?;
        let k = read_vec(&*dev, koly, 512)?;
        let data_fork_offset = rd_be64(&k, 24);
        let image_sectors = rd_be64(&k, 492);
        let xml_offset = rd_be64(&k, 0xd8);
        let xml_length = rd_be64(&k, 0xe0);
        if xml_length == 0 || xml_offset >= koly || xml_length > koly - xml_offset {
            return Err(Error::new("dmg: bad plist location"));
        }
        let xml = read_vec(&*dev, xml_offset, xml_length as usize)?;
        let text = String::from_utf8_lossy(&xml).to_string();

        let mut chunks: Vec<Chunk> = Vec::new();
        let mut max_sector = 0u64;
        let mut search = 0usize;
        while let Some(p) = text[search..].find("<data>") {
            let start = search + p + 6;
            let end = match text[start..].find("</data>") {
                Some(e) => start + e,
                None => break,
            };
            let raw = b64decode(text[start..end].as_bytes());
            if let Some(ms) = parse_mish(&raw, &mut chunks) {
                max_sector = max_sector.max(ms);
            }
            search = end + 7;
        }
        if chunks.is_empty() {
            return Err(Error::new("dmg: no mish blocks in plist"));
        }
        chunks.sort_by_key(|c| c.sector);
        let n = chunks.len();
        // koly.SectorCount (offset 492) is the authoritative virtual disk
        // size; older/simple images leave it zero, then derive from chunks.
        let sectors = if image_sectors > 0 { image_sectors } else { max_sector };
        let size = sectors
            .checked_mul(512)
            .ok_or_else(|| Error::new("dmg: virtual disk size overflows"))?;
        Ok(Dmg {
            dev,
            size,
            chunks: n,
            data_fork_offset,
            xml_offset,
            xml_length,
            list: chunks,
            cache: Default::default(),
        })
    }

    fn chunk_data(&self, idx: usize) -> Result<Option<Arc<Vec<u8>>>> {
        if let Some(c) = self.cache.lock().unwrap().get(&(idx as u64)) {
            return Ok(Some(c.clone()));
        }
        let c = &self.list[idx];
        // UDIF chunks are normally 1-2 MiB; a crafted descriptor can claim
        // terabytes. A compressed chunk is allowed to be larger than the file
        // itself, so cap at 64 MiB instead of comparing with the image size.
        let want = match c.count.checked_mul(512) {
            Some(v) if v <= 64 << 20 => v as usize,
            _ => return Err(Error::new("dmg: chunk exceeds 64 MiB limit")),
        };
        let mut out = match c.kind {
            0x0000_0000 | 0x0000_0002 => return Ok(None),
            0x0000_0001 => {
                let off = self
                    .data_fork_offset
                    .checked_add(c.comp_offset)
                    .ok_or_else(|| Error::new("dmg: raw chunk offset overflow"))?;
                read_vec(&*self.dev, off, want)?
            }
            0x8000_0005 => {
                if c.comp_len == 0 || c.comp_len > 1 << 31 {
                    return Err(Error::new("dmg: bad zlib chunk length"));
                }
                let off = self
                    .data_fork_offset
                    .checked_add(c.comp_offset)
                    .ok_or_else(|| Error::new("dmg: zlib chunk offset overflow"))?;
                let src = read_vec(&*self.dev, off, c.comp_len as usize)?;
                zlib_decompress(&src, want)?
            }
            other => {
                return Err(Error::new(format!(
                    "dmg: chunk type {other:#x} not supported (raw/zlib/zero only)"
                )))
            }
        };
        if out.len() < want {
            out.resize(want, 0);
        }
        let a = Arc::new(out);
        let mut cache = self.cache.lock().unwrap();
        if cache.len() > 64 {
            cache.clear();
        }
        cache.insert(idx as u64, a.clone());
        Ok(Some(a))
    }
}

impl BlockDevice for Dmg {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        if offset >= self.size || self.list.is_empty() {
            // a corrupted data fork can describe a size but no chunks at all
            buf.fill(0);
            return Ok(());
        }
        let avail = (self.size - offset).min(buf.len() as u64) as usize;
        let mut done = 0usize;
        while done < avail {
            let pos = offset + done as u64;
            let sector = pos / 512;
            // last chunk whose sector <= sector
            let idx = match self.list.binary_search_by(|c| c.sector.cmp(&sector)) {
                Ok(i) => i,
                Err(0) => 0,
                Err(i) => i - 1,
            };
            let c = &self.list[idx];
            if sector < c.sector {
                // before the first described chunk: hole, not an offset into it
                let n = 512u64.min((avail - done) as u64) as usize;
                buf[done..done + n].fill(0);
                done += n;
                continue;
            }
            if sector >= c.sector + c.count {
                // hole
                let n = 512u64.min((avail - done) as u64) as usize;
                buf[done..done + n].fill(0);
                done += n;
                continue;
            }
            let in_chunk = (pos - c.sector * 512) as usize;
            let chunk_bytes = (c.count * 512) as usize;
            if in_chunk >= chunk_bytes {
                let n = 512u64.min((avail - done) as u64) as usize;
                buf[done..done + n].fill(0);
                done += n;
                continue;
            }
            let n = (chunk_bytes - in_chunk).min(avail - done);
            match self.chunk_data(idx)? {
                Some(d) => {
                    let take = n.min(d.len().saturating_sub(in_chunk));
                    buf[done..done + take].copy_from_slice(&d[in_chunk..in_chunk + take]);
                    if take < n {
                        buf[done + take..done + n].fill(0);
                    }
                }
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
        "dmg"
    }

    fn describe(&self) -> Vec<(String, String)> {
        vec![
            ("virtual_size".into(), self.size.to_string()),
            ("chunks".into(), self.chunks.to_string()),
            ("data_fork_offset".into(), self.data_fork_offset.to_string()),
            (
                "plist".into(),
                format!("offset {} length {}", self.xml_offset, self.xml_length),
            ),
        ]
    }
}
