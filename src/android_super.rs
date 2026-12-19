// SPDX-License-Identifier: GPL-2.0-or-later
//! Android dynamic-partition `super` image reader (LP metadata, read-only).
//!
//! Supports the geometry/backup geometry, primary/backup metadata slots, the
//! metadata header versions 10.0-10.2, partition/extent/group/block-device
//! tables, slot suffixes, linear and zero extents, and the single-block-device
//! case used by standalone `super.img` files.

use crate::io::*;
use std::sync::Arc;

const LP_PARTITION_RESERVED_BYTES: u64 = 4096;
const LP_METADATA_GEOMETRY_SIZE: u64 = 4096;
const LP_METADATA_HEADER_SIZE_V0: usize = 128;
const LP_METADATA_HEADER_SIZE_V2: usize = 256;
const LP_SECTOR_SIZE: u64 = 512;
const LP_METADATA_GEOMETRY_MAGIC: u32 = 0x616c_4467;
const LP_METADATA_HEADER_MAGIC: u32 = 0x414c_5030;
const LP_METADATA_MAJOR_VERSION: u16 = 10;
const LP_METADATA_MINOR_VERSION_MAX: u16 = 2;
const LP_METADATA_VERSION_FOR_UPDATED_ATTR: u16 = 1;
const LP_METADATA_VERSION_FOR_EXPANDED_HEADER: u16 = 2;
const LP_PARTITION_ATTR_READONLY: u32 = 1 << 0;
const LP_PARTITION_ATTR_SLOT_SUFFIXED: u32 = 1 << 1;
const LP_PARTITION_ATTR_UPDATED: u32 = 1 << 2;
const LP_PARTITION_ATTR_DISABLED: u32 = 1 << 3;
const LP_GROUP_SLOT_SUFFIXED: u32 = 1 << 0;
const LP_BLOCK_DEVICE_SLOT_SUFFIXED: u32 = 1 << 0;
const LP_TARGET_TYPE_LINEAR: u32 = 0;
const LP_TARGET_TYPE_ZERO: u32 = 1;
const LP_MAX_METADATA_SIZE: u32 = 16 << 20;
const LP_MAX_SLOTS: u32 = 64;

fn rd_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}
fn rd_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}
fn rd_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

/// Minimal FIPS 180-4 SHA-256 implementation, used to verify LP geometry,
/// metadata header and table checksums without pulling in a new crate.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity((data.len() + 72) & !63);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = rd_be32(block, i * 4);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn rd_be32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[derive(Clone, Debug)]
struct Geometry {
    metadata_max_size: u32,
    metadata_slot_count: u32,
    logical_block_size: u32,
}

fn parse_geometry(bytes: &[u8]) -> std::result::Result<Geometry, String> {
    if bytes.len() < 52 {
        return Err("truncated geometry".into());
    }
    if rd_u32(bytes, 0) != LP_METADATA_GEOMETRY_MAGIC {
        return Err("invalid geometry magic".into());
    }
    let struct_size = rd_u32(bytes, 4);
    if struct_size > 52 {
        return Err(format!("unrecognized geometry struct size {struct_size}"));
    }
    if struct_size != 52 {
        return Err(format!("invalid geometry struct size {struct_size}"));
    }
    let stored = &bytes[8..40];
    let mut temp = bytes[..52].to_vec();
    temp[8..40].fill(0);
    if sha256(&temp).as_slice() != stored {
        return Err("geometry checksum mismatch".into());
    }
    // magic(4) + struct_size(4) + checksum(32) + max_size(4) at 40,
    // slot_count(4) at 44, logical_block_size(4) at 48.
    let metadata_max_size = rd_u32(bytes, 40);
    let metadata_slot_count = rd_u32(bytes, 44);
    let logical_block_size = rd_u32(bytes, 48);
    if metadata_max_size == 0
        || metadata_max_size % LP_SECTOR_SIZE as u32 != 0
        || metadata_max_size > LP_MAX_METADATA_SIZE
    {
        return Err(format!("invalid metadata_max_size {metadata_max_size}"));
    }
    if metadata_slot_count == 0 || metadata_slot_count > LP_MAX_SLOTS {
        return Err(format!("invalid metadata_slot_count {metadata_slot_count}"));
    }
    if logical_block_size == 0 || logical_block_size % LP_SECTOR_SIZE as u32 != 0 {
        return Err(format!("invalid logical_block_size {logical_block_size}"));
    }
    Ok(Geometry {
        metadata_max_size,
        metadata_slot_count,
        logical_block_size,
    })
}

#[derive(Clone, Debug)]
struct PartMeta {
    name: String,
    attributes: u32,
    first_extent_index: u32,
    num_extents: u32,
    group_index: u32,
}

#[derive(Clone, Debug)]
struct ExtentMeta {
    num_sectors: u64,
    target_type: u32,
    target_data: u64,
    target_source: u32,
}

#[derive(Clone, Debug)]
struct GroupMeta {
    name: String,
    flags: u32,
}

#[derive(Clone, Debug)]
struct BlockDeviceMeta {
    first_logical_sector: u64,
    partition_name: String,
    flags: u32,
}

#[derive(Clone, Debug)]
struct Metadata {
    partitions: Vec<PartMeta>,
    extents: Vec<ExtentMeta>,
    groups: Vec<GroupMeta>,
    block_devices: Vec<BlockDeviceMeta>,
}

fn fixed_name(bytes: &[u8], what: &str, required: bool) -> std::result::Result<String, String> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let raw = &bytes[..end];
    if required && raw.is_empty() {
        return Err(format!("empty {what} name"));
    }
    if raw.iter().any(|&b| b < 0x20 || b == 0x7f || b == b'/') {
        return Err(format!("invalid {what} name"));
    }
    std::str::from_utf8(raw)
        .map(|s| s.to_string())
        .map_err(|_| format!("invalid UTF-8 {what} name"))
}

fn table_range(
    tables_size: u32,
    offset: u32,
    num: u32,
    entry_size: u32,
) -> std::result::Result<(usize, usize), String> {
    let off = u64::from(offset);
    let size = u64::from(num)
        .checked_mul(u64::from(entry_size))
        .ok_or_else(|| "table size overflow".to_string())?;
    let end = off
        .checked_add(size)
        .ok_or_else(|| "table range overflow".to_string())?;
    if end > u64::from(tables_size) {
        return Err("table extends past metadata tables".into());
    }
    Ok((off as usize, end as usize))
}

fn parse_metadata_blob(geometry: &Geometry, blob: &[u8]) -> std::result::Result<Metadata, String> {
    if blob.len() < LP_METADATA_HEADER_SIZE_V0 {
        return Err("truncated metadata header".into());
    }
    if rd_u32(blob, 0) != LP_METADATA_HEADER_MAGIC {
        return Err("invalid metadata header magic".into());
    }
    let major = rd_u16(blob, 4);
    let minor = rd_u16(blob, 6);
    if major != LP_METADATA_MAJOR_VERSION || minor > LP_METADATA_MINOR_VERSION_MAX {
        return Err(format!("unsupported metadata version {major}.{minor}"));
    }
    let header_size = rd_u32(blob, 8) as usize;
    let expected = if minor < LP_METADATA_VERSION_FOR_EXPANDED_HEADER {
        LP_METADATA_HEADER_SIZE_V0
    } else {
        LP_METADATA_HEADER_SIZE_V2
    };
    if header_size != expected || header_size > blob.len() {
        return Err(format!("invalid metadata header size {header_size}"));
    }
    let mut header = blob[..header_size].to_vec();
    let stored = header[12..44].to_vec();
    header[12..44].fill(0);
    if sha256(&header).as_slice() != stored.as_slice() {
        return Err("metadata header checksum mismatch".into());
    }
    let tables_size = rd_u32(blob, 44);
    if u64::from(tables_size) + header_size as u64 > u64::from(geometry.metadata_max_size) {
        return Err("metadata header + tables exceed metadata_max_size".into());
    }
    if header_size + tables_size as usize > blob.len() {
        return Err("truncated metadata tables".into());
    }
    let tables = &blob[header_size..header_size + tables_size as usize];
    if sha256(tables).as_slice() != &blob[48..80] {
        return Err("metadata tables checksum mismatch".into());
    }
    let part_desc = (rd_u32(blob, 80), rd_u32(blob, 84), rd_u32(blob, 88));
    let ext_desc = (rd_u32(blob, 92), rd_u32(blob, 96), rd_u32(blob, 100));
    let grp_desc = (rd_u32(blob, 104), rd_u32(blob, 108), rd_u32(blob, 112));
    let bdev_desc = (rd_u32(blob, 116), rd_u32(blob, 120), rd_u32(blob, 124));
    for (desc, expected_size) in [
        (part_desc, 52u32),
        (ext_desc, 24u32),
        (grp_desc, 48u32),
        (bdev_desc, 64u32),
    ] {
        if desc.2 != expected_size {
            return Err(format!("invalid table entry size {}", desc.2));
        }
    }
    let (po, _pe) = table_range(tables_size, part_desc.0, part_desc.1, part_desc.2)?;
    let (eo, _ee) = table_range(tables_size, ext_desc.0, ext_desc.1, ext_desc.2)?;
    let (go, _ge) = table_range(tables_size, grp_desc.0, grp_desc.1, grp_desc.2)?;
    let (bo, _be) = table_range(tables_size, bdev_desc.0, bdev_desc.1, bdev_desc.2)?;

    let mut extents = Vec::with_capacity(ext_desc.1 as usize);
    for i in 0..ext_desc.1 as usize {
        let e = &tables[eo + i * 24..eo + i * 24 + 24];
        extents.push(ExtentMeta {
            num_sectors: rd_u64(e, 0),
            target_type: rd_u32(e, 8),
            target_data: rd_u64(e, 12),
            target_source: rd_u32(e, 20),
        });
    }
    let mut groups = Vec::with_capacity(grp_desc.1 as usize);
    for i in 0..grp_desc.1 as usize {
        let g = &tables[go + i * 48..go + i * 48 + 48];
        groups.push(GroupMeta {
            name: fixed_name(&g[0..36], "group", false)?,
            flags: rd_u32(g, 36),
        });
    }
    let mut block_devices = Vec::with_capacity(bdev_desc.1 as usize);
    for i in 0..bdev_desc.1 as usize {
        let d = &tables[bo + i * 64..bo + i * 64 + 64];
        block_devices.push(BlockDeviceMeta {
            first_logical_sector: rd_u64(d, 0),
            partition_name: fixed_name(&d[24..60], "block device partition", false)?,
            flags: rd_u32(d, 60),
        });
    }
    if block_devices.is_empty() {
        return Err("metadata does not specify a super block device".into());
    }
    let valid_attrs: u32 = LP_PARTITION_ATTR_READONLY | LP_PARTITION_ATTR_SLOT_SUFFIXED
        | if minor >= LP_METADATA_VERSION_FOR_UPDATED_ATTR {
            LP_PARTITION_ATTR_UPDATED | LP_PARTITION_ATTR_DISABLED
        } else {
            0
        };
    let mut partitions = Vec::with_capacity(part_desc.1 as usize);
    for i in 0..part_desc.1 as usize {
        let p = &tables[po + i * 52..po + i * 52 + 52];
        let part = PartMeta {
            name: fixed_name(&p[0..36], "partition", true)?,
            attributes: rd_u32(p, 36),
            first_extent_index: rd_u32(p, 40),
            num_extents: rd_u32(p, 44),
            group_index: rd_u32(p, 48),
        };
        if part.attributes & !valid_attrs != 0 {
            return Err(format!("partition '{}' has invalid attributes", part.name));
        }
        let end = part
            .first_extent_index
            .checked_add(part.num_extents)
            .ok_or_else(|| "partition extent range overflow".to_string())?;
        if end as usize > extents.len() {
            return Err(format!("partition '{}' has invalid extent list", part.name));
        }
        if part.group_index as usize >= groups.len() {
            return Err(format!("partition '{}' has invalid group index", part.name));
        }
        partitions.push(part);
    }
    for (i, e) in extents.iter().enumerate() {
        if e.target_type == LP_TARGET_TYPE_LINEAR
            && e.target_source as usize >= block_devices.len()
        {
            return Err(format!("extent {i} references missing block device"));
        }
    }
    // AOSP computes this in ParseMetadata after reading all tables.
    let metadata_region = total_metadata_size(geometry)?;
    let boundary = block_devices[0]
        .first_logical_sector
        .checked_mul(LP_SECTOR_SIZE)
        .ok_or_else(|| "first_logical_sector overflow".to_string())?;
    if metadata_region > boundary {
        return Err("metadata region overlaps logical partition contents".into());
    }
    Ok(Metadata {
        partitions,
        extents,
        groups,
        block_devices,
    })
}

fn total_metadata_size(geometry: &Geometry) -> std::result::Result<u64, String> {
    let per_slot = u64::from(geometry.metadata_max_size)
        .checked_mul(u64::from(geometry.metadata_slot_count))
        .ok_or_else(|| "metadata size overflow".to_string())?;
    let metadata_area = per_slot
        .checked_mul(2)
        .and_then(|x| x.checked_add(LP_METADATA_GEOMETRY_SIZE * 2))
        .and_then(|x| x.checked_add(LP_PARTITION_RESERVED_BYTES))
        .ok_or_else(|| "metadata region overflow".to_string())?;
    Ok(metadata_area)
}

fn load_geometry(dev: &dyn BlockDevice) -> std::result::Result<Option<Geometry>, String> {
    let mut primary_err: Option<String> = None;
    let mut backup_err: Option<String> = None;
    let mut saw_magic = false;
    let mut primary_ok: Option<Geometry> = None;
    let mut backup_ok: Option<Geometry> = None;
    for (idx, off) in [
        LP_PARTITION_RESERVED_BYTES,
        LP_PARTITION_RESERVED_BYTES + LP_METADATA_GEOMETRY_SIZE,
    ]
    .into_iter()
    .enumerate()
    {
        if dev.size() < off + 52 {
            continue;
        }
        let mut magic = [0u8; 4];
        if dev.read_at(&mut magic, off).is_err() || rd_u32(&magic, 0) != LP_METADATA_GEOMETRY_MAGIC {
            continue;
        }
        saw_magic = true;
        let mut buf = [0u8; 52];
        if let Err(e) = dev.read_at(&mut buf, off) {
            if idx == 0 {
                primary_err = Some(format!("geometry read failed: {e}"));
            } else {
                backup_err = Some(format!("backup geometry read failed: {e}"));
            }
            continue;
        }
        match parse_geometry(&buf) {
            Ok(g) => {
                if idx == 0 {
                    primary_ok = Some(g);
                } else {
                    backup_ok = Some(g);
                }
            }
            Err(e) => {
                if idx == 0 {
                    primary_err = Some(e);
                } else {
                    backup_err = Some(e);
                }
            }
        }
    }
    if let Some(g) = primary_ok {
        return Ok(Some(g));
    }
    if let Some(g) = backup_ok {
        return Ok(Some(g));
    }
    if saw_magic {
        let detail = primary_err
            .or(backup_err)
            .unwrap_or_else(|| "invalid geometry".into());
        Err(format!("android super: invalid geometry: {detail}"))
    } else {
        Ok(None)
    }
}

fn parse_metadata_at(
    dev: &dyn BlockDevice,
    geometry: &Geometry,
    slot: u32,
    backup: bool,
) -> std::result::Result<Metadata, String> {
    let slot_off = u64::from(slot)
        .checked_mul(u64::from(geometry.metadata_max_size))
        .ok_or_else(|| "metadata slot offset overflow".to_string())?;
    let base = LP_PARTITION_RESERVED_BYTES
        + LP_METADATA_GEOMETRY_SIZE * 2
        + if backup {
            u64::from(geometry.metadata_max_size) * u64::from(geometry.metadata_slot_count)
        } else {
            0
        };
    let off = base
        .checked_add(slot_off)
        .ok_or_else(|| "metadata slot offset overflow".to_string())?;
    let end = off
        .checked_add(u64::from(geometry.metadata_max_size))
        .ok_or_else(|| "metadata slot range overflow".to_string())?;
    if end > dev.size() {
        return Err("metadata slot lies beyond end of image".into());
    }
    let mut blob = vec![0u8; geometry.metadata_max_size as usize];
    dev.read_at(&mut blob, off)
        .map_err(|e| format!("metadata read failed: {e}"))?;
    parse_metadata_blob(geometry, &blob)
}

fn load_metadata(
    dev: &dyn BlockDevice,
    slot: Option<u32>,
) -> std::result::Result<Option<(Geometry, Metadata, u32)>, String> {
    let Some(geometry) = load_geometry(dev)? else {
        return Ok(None);
    };
    let slots: Vec<u32> = match slot {
        Some(s) => {
            if s >= geometry.metadata_slot_count {
                return Err(format!(
                    "android super: slot {s} out of range (slot count {})",
                    geometry.metadata_slot_count
                ));
            }
            vec![s]
        }
        None => (0..geometry.metadata_slot_count).collect(),
    };
    let mut first_err: Option<String> = None;
    for &s in &slots {
        for backup in [false, true] {
            match parse_metadata_at(dev, &geometry, s, backup) {
                Ok(m) => return Ok(Some((geometry, m, s))),
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(format!(
                            "android super: invalid metadata (slot {s}, {}): {e}",
                            if backup { "backup" } else { "primary" }
                        ));
                    }
                }
            }
        }
    }
    Err(first_err.unwrap_or_else(|| "android super: no valid metadata".into()))
}

fn slot_suffix(slot: u32) -> std::result::Result<&'static str, String> {
    match slot {
        0 => Ok("_a"),
        1 => Ok("_b"),
        other => Err(format!("slot suffix is only defined for slot 0/1, got {other}")),
    }
}

fn adjust_for_slot(metadata: &mut Metadata, slot: u32) -> std::result::Result<(), String> {
    let suffix = slot_suffix(slot)?;
    let mut adjusted = false;
    if metadata
        .partitions
        .iter()
        .any(|p| p.attributes & LP_PARTITION_ATTR_SLOT_SUFFIXED != 0)
        || metadata.groups.iter().any(|g| g.flags & LP_GROUP_SLOT_SUFFIXED != 0)
        || metadata
            .block_devices
            .iter()
            .any(|d| d.flags & LP_BLOCK_DEVICE_SLOT_SUFFIXED != 0)
    {
        adjusted = true;
    }
    if adjusted && slot > 1 {
        return Err("slot suffix requires slot 0 or 1".into());
    }
    for p in &mut metadata.partitions {
        if p.attributes & LP_PARTITION_ATTR_SLOT_SUFFIXED == 0 {
            continue;
        }
        if p.name.len() + suffix.len() > 36 {
            return Err(format!("partition name '{}' too long for slot suffix", p.name));
        }
        p.name.push_str(suffix);
        p.attributes &= !LP_PARTITION_ATTR_SLOT_SUFFIXED;
    }
    for g in &mut metadata.groups {
        if g.flags & LP_GROUP_SLOT_SUFFIXED == 0 {
            continue;
        }
        if g.name.len() + suffix.len() > 36 {
            return Err(format!("group name '{}' too long for slot suffix", g.name));
        }
        g.name.push_str(suffix);
        g.flags &= !LP_GROUP_SLOT_SUFFIXED;
    }
    for d in &mut metadata.block_devices {
        if d.flags & LP_BLOCK_DEVICE_SLOT_SUFFIXED == 0 {
            continue;
        }
        if d.partition_name.len() + suffix.len() > 36 {
            return Err(format!(
                "block device partition name '{}' too long for slot suffix",
                d.partition_name
            ));
        }
        d.partition_name.push_str(suffix);
        d.flags &= !LP_BLOCK_DEVICE_SLOT_SUFFIXED;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct Segment {
    logical_start: u64,
    len: u64,
    /// `Some(phys)` maps to the super block device; `None` is a ZERO extent.
    phys: Option<u64>,
}

struct PartitionDevice {
    inner: Arc<dyn BlockDevice>,
    segments: Vec<Segment>,
    size: u64,
    name: String,
    group: String,
    slot: u32,
    attributes: u32,
    logical_block_size: u32,
    extents_desc: Vec<String>,
}

impl PartitionDevice {
    fn read_at_zeroed(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        buf.fill(0);
        if offset >= self.size {
            return Ok(());
        }
        let end = offset.saturating_add(buf.len() as u64).min(self.size);
        for seg in &self.segments {
            let seg_end = seg.logical_start + seg.len;
            let lo = offset.max(seg.logical_start);
            let hi = end.min(seg_end);
            if lo >= hi {
                continue;
            }
            let dst = (lo - offset) as usize;
            let n = (hi - lo) as usize;
            if let Some(phys) = seg.phys {
                let src = phys + (lo - seg.logical_start);
                self.inner.read_at(&mut buf[dst..dst + n], src)?;
            }
        }
        Ok(())
    }
}

impl BlockDevice for PartitionDevice {
    fn size(&self) -> u64 {
        self.size
    }

    fn read_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        self.read_at_zeroed(buf, offset)
    }

    fn format_name(&self) -> &'static str {
        "android_super"
    }

    fn describe(&self) -> Vec<(String, String)> {
        vec![
            ("partition".into(), self.name.clone()),
            ("group".into(), self.group.clone()),
            ("slot".into(), self.slot.to_string()),
            ("attributes".into(), format!("0x{:x}", self.attributes)),
            ("logical_block_size".into(), self.logical_block_size.to_string()),
            (
                "extents".into(),
                format!("{} ({})", self.segments.len(), self.extents_desc.join(", ")),
            ),
        ]
    }
}

/// One logical partition exposed by an Android super image.
pub struct SuperPartition {
    pub name: String,
    pub group: String,
    pub attributes: u32,
    pub size: u64,
    pub slot: u32,
    pub readonly: bool,
    pub disabled: bool,
    pub available: bool,
    pub reason: Option<String>,
    device: Option<Arc<dyn BlockDevice>>,
}

impl SuperPartition {
    pub fn device(&self) -> Result<Arc<dyn BlockDevice>> {
        if let Some(dev) = &self.device {
            Ok(dev.clone())
        } else {
            Err(Error::new(format!(
                "android super: logical partition '{}' is not readable: {}",
                self.name,
                self.reason.as_deref().unwrap_or("unavailable")
            )))
        }
    }

    pub fn describe(&self) -> Vec<(String, String)> {
        let mut out = vec![
            ("name".into(), self.name.clone()),
            ("group".into(), self.group.clone()),
            ("slot".into(), self.slot.to_string()),
            ("attributes".into(), format!("0x{:x}", self.attributes)),
            ("size".into(), self.size.to_string()),
            ("readonly".into(), self.readonly.to_string()),
            ("disabled".into(), self.disabled.to_string()),
            ("available".into(), self.available.to_string()),
        ];
        if let Some(reason) = &self.reason {
            out.push(("reason".into(), reason.clone()));
        }
        out
    }
}

fn build_partitions(
    dev: &Arc<dyn BlockDevice>,
    geometry: &Geometry,
    mut metadata: Metadata,
    slot: u32,
) -> Result<Vec<SuperPartition>> {
    adjust_for_slot(&mut metadata, slot).map_err(Error::new)?;
    let mut out = Vec::with_capacity(metadata.partitions.len());
    for p in &metadata.partitions {
        let group = metadata.groups[p.group_index as usize].name.clone();
        let readonly = p.attributes & LP_PARTITION_ATTR_READONLY != 0;
        let disabled = p.attributes & LP_PARTITION_ATTR_DISABLED != 0;
        let start = p.first_extent_index as usize;
        let end = start + p.num_extents as usize;
        let mut segments = Vec::new();
        let mut extents_desc = Vec::new();
        let mut total_size = 0u64;
        let mut reason: Option<String> = None;
        for (idx, ext) in metadata.extents[start..end].iter().enumerate() {
            let bytes = match ext.num_sectors.checked_mul(LP_SECTOR_SIZE) {
                Some(v) => v,
                None => {
                    reason.get_or_insert_with(|| "extent size overflow".into());
                    0
                }
            };
            let logical_start = total_size;
            total_size = total_size.saturating_add(bytes);
            match ext.target_type {
                LP_TARGET_TYPE_LINEAR => {
                    if ext.target_source != 0 {
                        reason.get_or_insert_with(|| {
                            format!(
                                "extent {idx} references block device #{}, only device 0 is embedded",
                                ext.target_source
                            )
                        });
                        extents_desc.push(format!("linear:{}+{}@dev{}", logical_start, ext.num_sectors, ext.target_source));
                        continue;
                    }
                    let phys = match ext.target_data.checked_mul(LP_SECTOR_SIZE) {
                        Some(v) => v,
                        None => {
                            reason.get_or_insert_with(|| "extent offset overflow".into());
                            continue;
                        }
                    };
                    let phys_end = match phys.checked_add(bytes) {
                        Some(v) => v,
                        None => {
                            reason.get_or_insert_with(|| "extent range overflow".into());
                            continue;
                        }
                    };
                    if phys_end > dev.size() {
                        reason.get_or_insert_with(|| {
                            format!(
                                "extent {idx} range {phys}+{bytes} exceeds image size {}",
                                dev.size()
                            )
                        });
                    }
                    segments.push(Segment {
                        logical_start,
                        len: bytes,
                        phys: Some(phys),
                    });
                    extents_desc.push(format!(
                        "linear:{}+{}@{}",
                        logical_start, ext.num_sectors, ext.target_data
                    ));
                }
                LP_TARGET_TYPE_ZERO => {
                    segments.push(Segment {
                        logical_start,
                        len: bytes,
                        phys: None,
                    });
                    extents_desc.push(format!("zero:{}+{}", logical_start, ext.num_sectors));
                }
                other => {
                    reason.get_or_insert_with(|| format!("extent {idx} has unknown target type {other}"));
                    extents_desc.push(format!("type{other}:{logical_start}+{}", ext.num_sectors));
                }
            }
        }
        if disabled {
            reason.get_or_insert_with(|| "partition is disabled".into());
        } else if total_size == 0 {
            reason.get_or_insert_with(|| "partition has no data".into());
        }
        let available = reason.is_none();
        let device = if available {
            Some(Arc::new(PartitionDevice {
                inner: dev.clone(),
                segments,
                size: total_size,
                name: p.name.clone(),
                group: group.clone(),
                slot,
                attributes: p.attributes,
                logical_block_size: geometry.logical_block_size,
                extents_desc,
            }) as Arc<dyn BlockDevice>)
        } else {
            None
        };
        out.push(SuperPartition {
            name: p.name.clone(),
            group,
            attributes: p.attributes,
            size: total_size,
            slot,
            readonly,
            disabled,
            available,
            reason,
            device,
        });
    }
    Ok(out)
}

/// Scan `dev` for Android super LP metadata and return its logical partitions.
///
/// Returns an empty vec when `dev` has no LP geometry. `slot` selects a
/// metadata slot; `None` picks the first slot (0, then its backup, then later
/// slots) whose metadata is valid.
pub fn scan(dev: &Arc<dyn BlockDevice>, slot: Option<u32>) -> Result<Vec<SuperPartition>> {
    let Some((geometry, metadata, chosen_slot)) =
        load_metadata(&**dev, slot).map_err(Error::new)?
    else {
        return Ok(Vec::new());
    };
    build_partitions(dev, &geometry, metadata, chosen_slot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha256_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn geometry_layout_parse() {
        let mut g = vec![0u8; 52];
        g[0..4].copy_from_slice(&LP_METADATA_GEOMETRY_MAGIC.to_le_bytes());
        g[4..8].copy_from_slice(&52u32.to_le_bytes());
        g[40..44].copy_from_slice(&4096u32.to_le_bytes());
        g[44..48].copy_from_slice(&2u32.to_le_bytes());
        g[48..52].copy_from_slice(&4096u32.to_le_bytes());
        let sum = sha256(&g);
        g[8..40].copy_from_slice(&sum);
        let parsed = parse_geometry(&g).unwrap();
        assert_eq!(parsed.metadata_max_size, 4096);
        assert_eq!(parsed.metadata_slot_count, 2);
        assert_eq!(parsed.logical_block_size, 4096);
    }
}