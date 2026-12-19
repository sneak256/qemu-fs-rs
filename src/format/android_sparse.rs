// SPDX-License-Identifier: GPL-2.0-or-later
//! Android sparse image (read-only).
//!
//! The format is a chunked, de-duplicating wrapper around a flat byte image:
//! a 28-byte little-endian header followed by RAW / FILL / DONT_CARE / CRC32
//! chunks. This reader expands chunks on demand, so opening a sparse image
//! does not materialise the virtual image in memory.

use crate::io::*;
use std::sync::Arc;

pub const SPARSE_MAGIC: u32 = 0xed26_ff3a;

const CHUNK_TYPE_RAW: u16 = 0xcac1;
const CHUNK_TYPE_FILL: u16 = 0xcac2;
const CHUNK_TYPE_DONT_CARE: u16 = 0xcac3;
const CHUNK_TYPE_CRC32: u16 = 0xcac4;
const FILE_HEADER_SIZE: u16 = 28;
const CHUNK_HEADER_SIZE: u16 = 12;
const MAX_CHUNKS: u32 = 4_000_000;

#[derive(Clone, Copy, Debug)]
enum ChunkKind {
    Raw { file_off: u64 },
    Fill { pattern: [u8; 4] },
    Zero,
}

#[derive(Clone, Copy, Debug)]
struct Chunk {
    out_start: u64,
    len: u64,
    kind: ChunkKind,
}

struct HeaderInfo {
    blk_sz: u32,
    total_blks: u32,
    total_chunks: u32,
    image_checksum: u32,
    raw_chunks: u32,
    fill_chunks: u32,
    dont_care_chunks: u32,
    crc32_chunks: u32,
}

pub struct AndroidSparse {
    inner: Arc<dyn BlockDevice>,
    chunks: Vec<Chunk>,
    virtual_size: u64,
    info: HeaderInfo,
}

impl AndroidSparse {
    pub fn open(dev: Arc<dyn BlockDevice>) -> Result<Self> {
        let mut hdr = [0u8; FILE_HEADER_SIZE as usize];
        if dev.size() < FILE_HEADER_SIZE as u64 {
            return Err(Error::new("android_sparse: truncated file header"));
        }
        dev.read_at(&mut hdr, 0)?;
        let magic = rd_le32(&hdr, 0);
        if magic != SPARSE_MAGIC {
            return Err(Error::new(format!(
                "android_sparse: bad magic 0x{magic:08x}"
            )));
        }
        let major = rd_le16(&hdr, 4);
        let minor = rd_le16(&hdr, 6);
        let file_hdr_sz = rd_le16(&hdr, 8);
        let chunk_hdr_sz = rd_le16(&hdr, 10);
        let blk_sz = rd_le32(&hdr, 12);
        let total_blks = rd_le32(&hdr, 16);
        let total_chunks = rd_le32(&hdr, 20);
        let image_checksum = rd_le32(&hdr, 24);
        if major != 1 || minor != 0 {
            return Err(Error::new(format!(
                "android_sparse: unsupported version {major}.{minor}"
            )));
        }
        if file_hdr_sz < FILE_HEADER_SIZE || chunk_hdr_sz < CHUNK_HEADER_SIZE {
            return Err(Error::new(format!(
                "android_sparse: invalid header sizes file={file_hdr_sz} chunk={chunk_hdr_sz}"
            )));
        }
        if blk_sz == 0 || blk_sz % 4 != 0 {
            return Err(Error::new(format!(
                "android_sparse: invalid block size {blk_sz}"
            )));
        }
        if total_chunks > MAX_CHUNKS {
            return Err(Error::new(format!(
                "android_sparse: too many chunks {total_chunks}"
            )));
        }
        let virtual_size = u64::from(blk_sz)
            .checked_mul(u64::from(total_blks))
            .ok_or_else(|| Error::new("android_sparse: virtual size overflow"))?;

        let file_size = dev.size();
        let mut file_pos = u64::from(file_hdr_sz);
        let mut out_pos = 0u64;
        let mut chunks = Vec::with_capacity((total_chunks as usize).min(65536));
        let (mut raw_chunks, mut fill_chunks, mut dont_care_chunks, mut crc32_chunks) =
            (0u32, 0u32, 0u32, 0u32);
        let mut chunk_hdr = [0u8; CHUNK_HEADER_SIZE as usize];

        for _ in 0..total_chunks {
            if file_pos
                .checked_add(u64::from(chunk_hdr_sz))
                .map_or(true, |end| end > file_size)
            {
                return Err(Error::new("android_sparse: truncated chunk header"));
            }
            dev.read_at(&mut chunk_hdr, file_pos)?;
            let chunk_type = rd_le16(&chunk_hdr, 0);
            let chunk_sz = rd_le32(&chunk_hdr, 4);
            let total_sz = rd_le32(&chunk_hdr, 8);
            if total_sz < u32::from(chunk_hdr_sz) {
                return Err(Error::new(format!(
                    "android_sparse: chunk total size {total_sz} smaller than header"
                )));
            }
            let chunk_end = file_pos
                .checked_add(u64::from(total_sz))
                .ok_or_else(|| Error::new("android_sparse: chunk offset overflow"))?;
            if chunk_end > file_size {
                return Err(Error::new("android_sparse: truncated chunk data"));
            }
            let data_off = file_pos + u64::from(chunk_hdr_sz);
            let data_len = u64::from(total_sz - u32::from(chunk_hdr_sz));

            let out_len = u64::from(chunk_sz)
                .checked_mul(u64::from(blk_sz))
                .ok_or_else(|| Error::new("android_sparse: chunk size overflow"))?;
            match chunk_type {
                CHUNK_TYPE_RAW => {
                    if data_len < out_len {
                        return Err(Error::new(format!(
                            "android_sparse: raw chunk data {data_len} < output {out_len}"
                        )));
                    }
                    if data_len != out_len {
                        return Err(Error::new(format!(
                            "android_sparse: raw chunk data {data_len} != output {out_len} (extra payload)"
                        )));
                    }
                    let end = out_pos
                        .checked_add(out_len)
                        .ok_or_else(|| Error::new("android_sparse: output offset overflow"))?;
                    if end > virtual_size {
                        return Err(Error::new("android_sparse: raw chunk exceeds total_blks"));
                    }
                    chunks.push(Chunk {
                        out_start: out_pos,
                        len: out_len,
                        kind: ChunkKind::Raw { file_off: data_off },
                    });
                    out_pos = end;
                    raw_chunks += 1;
                }
                CHUNK_TYPE_FILL => {
                    if data_len < 4 {
                        return Err(Error::new("android_sparse: fill chunk missing pattern"));
                    }
                    if data_len != 4 {
                        return Err(Error::new(format!(
                            "android_sparse: fill chunk payload must be 4 bytes, got {data_len}"
                        )));
                    }
                    let mut pattern = [0u8; 4];
                    dev.read_at(&mut pattern, data_off)?;
                    let end = out_pos
                        .checked_add(out_len)
                        .ok_or_else(|| Error::new("android_sparse: output offset overflow"))?;
                    if end > virtual_size {
                        return Err(Error::new("android_sparse: fill chunk exceeds total_blks"));
                    }
                    chunks.push(Chunk {
                        out_start: out_pos,
                        len: out_len,
                        kind: ChunkKind::Fill { pattern },
                    });
                    out_pos = end;
                    fill_chunks += 1;
                }
                CHUNK_TYPE_DONT_CARE => {
                    if data_len != 0 {
                        return Err(Error::new(format!(
                            "android_sparse: dont-care chunk has unexpected payload {data_len}"
                        )));
                    }
                    let end = out_pos
                        .checked_add(out_len)
                        .ok_or_else(|| Error::new("android_sparse: output offset overflow"))?;
                    if end > virtual_size {
                        return Err(Error::new(
                            "android_sparse: dont-care chunk exceeds total_blks",
                        ));
                    }
                    chunks.push(Chunk {
                        out_start: out_pos,
                        len: out_len,
                        kind: ChunkKind::Zero,
                    });
                    out_pos = end;
                    dont_care_chunks += 1;
                }
                CHUNK_TYPE_CRC32 => {
                    if data_len < 4 {
                        return Err(Error::new("android_sparse: crc32 chunk missing checksum"));
                    }
                    if data_len != 4 {
                        return Err(Error::new(format!(
                            "android_sparse: crc32 chunk payload must be 4 bytes, got {data_len}"
                        )));
                    }
                    crc32_chunks += 1;
                }
                other => {
                    return Err(Error::new(format!(
                        "android_sparse: unknown chunk type 0x{other:04x}"
                    )));
                }
            }
            file_pos = chunk_end;
        }
        if out_pos != virtual_size {
            return Err(Error::new(format!(
                "android_sparse: chunks expand to {out_pos} bytes, expected {virtual_size}"
            )));
        }
        Ok(Self {
            inner: dev,
            chunks,
            virtual_size,
            info: HeaderInfo {
                blk_sz,
                total_blks,
                total_chunks,
                image_checksum,
                raw_chunks,
                fill_chunks,
                dont_care_chunks,
                crc32_chunks,
            },
        })
    }
}

impl BlockDevice for AndroidSparse {
    fn size(&self) -> u64 {
        self.virtual_size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        if offset >= self.virtual_size {
            buf.fill(0);
            return Ok(());
        }
        let end = offset.saturating_add(buf.len() as u64).min(self.virtual_size);
        let mut pos = offset;
        let mut dst = 0usize;
        // A chunk can be zero-length only if chunk_sz == 0; skip those while
        // locating the first chunk that intersects the read window.
        let mut idx = self
            .chunks
            .partition_point(|c| c.out_start + c.len <= offset);
        while pos < end && idx < self.chunks.len() {
            let c = &self.chunks[idx];
            let c_end = c.out_start + c.len;
            if c.len == 0 {
                idx += 1;
                continue;
            }
            if pos < c.out_start {
                let gap = (c.out_start - pos) as usize;
                let n = gap.min((end - pos) as usize);
                buf[dst..dst + n].fill(0);
                pos += n as u64;
                dst += n;
                continue;
            }
            let in_chunk = pos - c.out_start;
            let n = (c_end - pos).min(end - pos) as usize;
            match c.kind {
                ChunkKind::Raw { file_off } => {
                    self.inner.read_at(&mut buf[dst..dst + n], file_off + in_chunk)?;
                }
                ChunkKind::Fill { pattern } => {
                    for (i, b) in buf[dst..dst + n].iter_mut().enumerate() {
                        *b = pattern[(in_chunk as usize + i) & 3];
                    }
                }
                ChunkKind::Zero => buf[dst..dst + n].fill(0),
            }
            pos += n as u64;
            dst += n;
            idx += 1;
        }
        if dst < buf.len() {
            buf[dst..].fill(0);
        }
        Ok(())
    }

    fn format_name(&self) -> &'static str {
        "android_sparse"
    }

    fn describe(&self) -> Vec<(String, String)> {
        vec![
            ("block_size".into(), self.info.blk_sz.to_string()),
            ("total_blocks".into(), self.info.total_blks.to_string()),
            ("total_chunks".into(), self.info.total_chunks.to_string()),
            ("raw_chunks".into(), self.info.raw_chunks.to_string()),
            ("fill_chunks".into(), self.info.fill_chunks.to_string()),
            (
                "dont_care_chunks".into(),
                self.info.dont_care_chunks.to_string(),
            ),
            ("crc32_chunks".into(), self.info.crc32_chunks.to_string()),
            (
                "image_checksum".into(),
                format!("0x{:08x}", self.info.image_checksum),
            ),
        ]
    }
}